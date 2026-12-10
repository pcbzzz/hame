//! The terminal UI (docs/architecture/clients.md#the-tui): one session or draft on screen,
//! over a connection that carries on across daemon restarts.

mod action;
mod burst;
mod commands;
mod frame;
mod keymap;
mod model;
mod render;
mod screen;
mod select;
mod transcript;
mod views;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use futures_util::StreamExt;
use hame_client::{ConnectOptions, Connection, FeedItem, SessionFeed};
use hame_proto::control::Status;
use hame_proto::control::config::{ConfigSubscribe, Resolution};
use hame_proto::control::device::{DeviceKind, Devices};
use hame_proto::control::directory::Directory;
use hame_proto::control::files::{FileMatches, FilesSearch};
use hame_proto::control::provider::{ProviderModelList, ProviderModels};
use hame_proto::control::session::{
    EventRecord, PromptId, SessionHistory, SessionId, SessionInfo, SessionList, SessionTasks, Task,
};
use hame_proto::conversation::Attachment;
use ratatui::DefaultTerminal;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{
    DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event,
    EventStream, KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::crossterm::execute;
use ratatui::layout::Position;
use ratatui::text::{Line, Span};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use action::Action;
use burst::Burst;
use commands::{COMMANDS, Command};
use frame::Frames;
use hame_proto::control::provider::Secret;
use keymap::Keymap;
use model::{Model, Prompt};
use render::{Column, Inset, Lines, Renderable, theme};
use select::Selection;
use transcript::Transcript;
use views::composer::Composer;
use views::form::Form;
use views::menu::{Item, Menu};
use views::pager::Pager;
use views::popup::{Popup, PopupItem};
use views::{Outcome, View};

/// How long to wait before following a folder's config again after the subscription ends.
const CONFIG_RETRY: Duration = Duration::from_secs(1);

/// Most files the `@` list asks for.
const FILE_MATCHES: u32 = 20;
/// How long to wait before asking again while the project's first scan is still going.
const RESCAN: Duration = Duration::from_millis(250);

/// Rows one wheel step scrolls the transcript.
const WHEEL_ROWS: isize = 3;

/// How often the retry countdown redraws.
const COUNTDOWN: Duration = Duration::from_secs(1);

/// What `hame` opens with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// The latest session started in this folder, or a draft if there's none.
    Latest,
    /// A draft.
    New,
    /// A draft, with the session picker open.
    Resume,
}

/// What background calls and the feed report back to the loop.
enum Msg {
    Feed(SessionId, FeedItem),
    Tasks(SessionId, Vec<Task>),
    History(SessionId, Vec<EventRecord>),
    HistoryFailed(SessionId, String),
    /// Every node's sessions, from the session directory.
    Sessions(Directory),
    /// A draft became this session, its first message sent.
    Created(Box<SessionInfo>),
    /// The draft's folder isn't a project; the message waits on trusting it.
    Untrusted(action::Input),
    /// The settings in force in a folder, again whenever its config changes.
    Config(String, Box<Resolution>),
    /// Each provider's models; with `pick`, for `/model` and what was typed after it.
    Models {
        models: Vec<ProviderModelList>,
        pick: Option<String>,
    },
    /// A provider was added or removed: the models now, and what happened.
    ProvidersChanged {
        models: Vec<ProviderModelList>,
        info: String,
    },
    Archived(SessionId),
    Status(Status),
    Devices(Devices),
    /// Connected to a node (`None`: this machine): its sessions and projects.
    Opened {
        connection: Arc<Connection>,
        /// The node's key and name.
        node: Option<(String, String)>,
        sessions: Vec<SessionInfo>,
        projects: Vec<String>,
        /// A session to open there in place of the node's menu.
        then: Option<Box<SessionInfo>>,
    },
    /// Text to show in a pager, such as a pairing link.
    Show {
        title: String,
        lines: Vec<String>,
    },
    /// A device used this machine's pairing link and waits for approval.
    PairRequest {
        id: String,
        code: String,
        device: hame_identity::Device,
        parents: BTreeSet<hame_identity::OpId>,
    },
    /// What a command did, when it worked.
    Info(String),
    /// A pasted image, stored.
    Image(Attachment),
    /// Files matching what follows an `@`.
    Files {
        query: String,
        matches: FileMatches,
    },
    Failed(String),
    /// The connection can't be made again (e.g. a refused handshake).
    Fatal(String),
}

/// The open prompt's menu, and which prompt and question it was built for.
struct PromptMenu {
    id: PromptId,
    question: usize,
    menu: Menu,
}

struct App {
    /// The node on screen: this machine's daemon, or another node through it.
    connection: Arc<Connection>,
    /// This machine's daemon, which manages your devices.
    local: Arc<Connection>,
    /// The key of the node on screen when it isn't this machine.
    on: Option<String>,
    options: ConnectOptions,
    tx: mpsc::UnboundedSender<Msg>,
    frames: Frames,
    /// Forwards the open session's feed into the loop.
    feed: Option<JoinHandle<()>>,
    /// Forwards the settings of the folder on screen into the loop.
    config: Option<(String, JoinHandle<()>)>,
    /// The folder `hame` was started in.
    here: String,
    /// This device's admin key file.
    admin_key: PathBuf,

    model: Model,
    transcript: Transcript,
    keymap: Keymap,
    composer: Composer,
    /// Views opened over the composer, top last.
    views: Vec<Box<dyn View>>,
    prompt: Option<PromptMenu>,
    /// A prompt answered here whose answer hasn't come back yet, so its menu stays shut.
    answered: Option<PromptId>,
    tasks_expanded: bool,
    /// The mouse is left to the terminal, for its own selection.
    raw: bool,
    selection: Option<Selection>,
    /// The `/` or `@` list, and the word it's for.
    popup: Option<(String, Popup)>,
    /// The word whose list Esc closed, so it stays shut until the word changes.
    dismissed: Option<String>,
    /// Windows' pastes and escape sequences arriving as keys.
    burst: Burst,
    /// The terminal was used by another program (the editor), so every cell is redrawn.
    repaint: bool,
    /// The last frame drawn, which a selection copies from.
    frame: Buffer,

    quit_armed: Option<Instant>,
    quit: Option<anyhow::Result<()>>,
}

/// Runs the TUI until the user quits.
pub async fn run(options: ConnectOptions, start: Start) -> anyhow::Result<ExitCode> {
    let admin_key = options.paths.admin_key();
    let connection = Arc::new(Connection::open(options.clone()).await?);
    let here = std::env::current_dir()
        .context("reading the current folder")?
        .display()
        .to_string();
    let sessions = match start {
        Start::Latest => {
            let client = connection.client().await?;
            let list = SessionList {
                include_archived: false,
            };
            client.call(list).await?.sessions
        }
        Start::New | Start::Resume => Vec::new(),
    };
    let model = match latest_in(sessions, &here) {
        Some(session) => Model::open(session),
        None => Model::draft(here.clone()),
    };

    let (tx, mut rx) = mpsc::unbounded_channel();
    let (frames, mut draws) = Frames::new();
    let mut app = App {
        local: Arc::clone(&connection),
        on: None,
        connection,
        options,
        tx,
        frames,
        feed: None,
        config: None,
        here,
        admin_key,
        model: Model::default(),
        transcript: Transcript::default(),
        keymap: Keymap,
        composer: Composer::default(),
        views: Vec::new(),
        prompt: None,
        answered: None,
        tasks_expanded: false,
        raw: false,
        selection: None,
        popup: None,
        dismissed: None,
        burst: Burst::default(),
        repaint: false,
        frame: Buffer::default(),
        quit_armed: None,
        quit: None,
    };
    app.show(model);
    app.spawn(|client| async move {
        let models = client.call(ProviderModels {}).await?;
        Ok(Some(Msg::Models {
            models: models.providers,
            pick: None,
        }))
    });
    if start == Start::Resume {
        app.act(Action::ListSessions);
    }

    let mut terminal = ratatui::init();
    execute!(std::io::stdout(), EnableBracketedPaste, EnableMouseCapture)?;
    let result = app.run(&mut terminal, &mut rx, &mut draws).await;
    execute!(
        std::io::stdout(),
        DisableBracketedPaste,
        DisableMouseCapture
    )?;
    ratatui::restore();
    result?;

    Ok(ExitCode::SUCCESS)
}

/// The newest session started in `dir`.
fn latest_in(sessions: Vec<SessionInfo>, dir: &str) -> Option<SessionInfo> {
    sessions
        .into_iter()
        .filter(|s| s.working_dir == dir)
        .max_by_key(|s| s.created_at)
}

impl App {
    async fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        rx: &mut mpsc::UnboundedReceiver<Msg>,
        draws: &mut mpsc::Receiver<()>,
    ) -> anyhow::Result<()> {
        let mut events = EventStream::new();
        self.frames.request();
        loop {
            if let Some(result) = self.quit.take() {
                return result;
            }

            tokio::select! {
                event = events.next() => match event {
                    Some(Ok(Event::Key(key))) if cfg!(windows) && key.kind != KeyEventKind::Release => {
                        for input in self.burst.push(key, Instant::now()) {
                            self.input(input);
                        }
                        if self.burst.holding() {
                            self.frames.request_in(burst::GAP);
                        }
                    }
                    Some(Ok(event)) => self.event(event),
                    Some(Err(e)) => return Err(e).context("reading the terminal"),
                    None => return Ok(()),
                },
                Some(msg) = rx.recv() => self.message(msg),
                Some(()) = draws.recv() => {
                    for input in self.burst.flush(Instant::now()) {
                        self.input(input);
                    }
                    self.draw(terminal)?;
                    continue;
                }
            }
            self.frames.request();
        }
    }

    fn draw(&mut self, terminal: &mut DefaultTerminal) -> anyhow::Result<()> {
        let now = now_ms();
        self.sync_prompt();
        self.composer.border = theme::mode(self.model.mode()).1;
        if std::mem::take(&mut self.repaint) {
            terminal.clear()?;
        }
        let mut drawn = Buffer::default();
        terminal.draw(|frame| {
            let area = frame.area();
            let screen = self.screen(now);
            screen.render(area, frame.buffer_mut());
            if let Some(cursor) = screen.cursor(area) {
                frame.set_cursor_position(cursor);
            }
            drawn = frame.buffer_mut().clone();
            if let Some(selection) = &self.selection {
                selection.highlight(frame.buffer_mut());
            }
        })?;
        self.frame = drawn;

        if let Some(before) = self.model.wants_history(self.transcript.at_top())
            && let Some(session) = self.model.session.as_ref().map(|s| s.id)
        {
            self.fetch_history(session, before);
        }
        if self.model.retrying.is_some() {
            self.frames.request_in(COUNTDOWN);
        } else if self.model.animating() {
            self.frames.request_in(screen::SPIN);
        }

        Ok(())
    }

    /// The whole screen: a full-screen view, or the transcript over the bottom pane.
    fn screen(&self, now_ms: i64) -> Box<dyn Renderable + '_> {
        if let Some(view) = self.views.last().filter(|v| v.fullscreen()) {
            return Box::new(&**view);
        }
        let composing = !self.composer.is_empty();
        let column = Column::default()
            .fill(Inset {
                child: self.transcript.view(&self.model),
                left: 1,
                right: 1,
            })
            .push(Lines(self.model.activity(now_ms)))
            .push(Lines(self.model.task_lines(self.tasks_expanded)))
            .push(Lines(self.model.waiting_lines()));
        let column = match (self.views.last(), &self.prompt) {
            (Some(view), _) => column.push(&**view).push(&self.composer),
            (None, Some(prompt)) => column.push(&prompt.menu),
            (None, None) => match &self.popup {
                Some((_, popup)) => column.push(popup).push(&self.composer),
                None => column.push(&self.composer),
            },
        };

        Box::new(column.push(Lines(vec![self.model.footer(&self.keymap, composing)])))
    }

    /// Builds the open prompt's menu when the prompt or its current question changes, and
    /// drops it once the prompt is answered.
    fn sync_prompt(&mut self) {
        let open = self
            .model
            .prompt
            .as_ref()
            .filter(|p| Some(p.id()) != self.answered);
        let Some(prompt) = open else {
            self.prompt = None;
            return;
        };
        let question = match prompt {
            Prompt::Question { answers, .. } => answers.len(),
            Prompt::Permission { .. } => 0,
        };
        let built = self
            .prompt
            .as_ref()
            .is_some_and(|p| p.id == prompt.id() && p.question == question);
        if built {
            return;
        }

        self.prompt = Some(PromptMenu {
            id: prompt.id(),
            question,
            menu: prompt.menu(),
        });
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => self.key(key),
            Event::Mouse(mouse) => self.mouse(mouse),
            Event::Paste(text) => self.paste(&text),
            _ => {}
        }
    }

    /// A key or paste after [`Burst`] has sorted Windows' keys.
    fn input(&mut self, input: burst::Input) {
        match input {
            burst::Input::Key(key) => self.key(key),
            burst::Input::Paste(text) => self.paste(&text),
            burst::Input::NewLine => self.paste("\n"),
        }
    }

    fn paste(&mut self, text: &str) {
        let (outcome, prompt) = match (self.views.last_mut(), &mut self.prompt) {
            (Some(view), _) => (view.paste(text), false),
            (None, Some(prompt)) => (prompt.menu.paste(text), true),
            (None, None) => (self.composer.paste(text), false),
        };
        self.outcome(outcome, prompt);
        self.sync_popup();
    }

    /// Builds the `/` or `@` list from the word being typed, asking the daemon for files when
    /// the `@` word changes.
    fn sync_popup(&mut self) {
        let word = self.composer.word().to_string();
        let open = self.views.is_empty() && self.prompt.is_none();
        if !open || self.dismissed.as_ref() == Some(&word) {
            self.popup = None;
            return;
        }
        self.dismissed = None;

        if self.composer.is_command() {
            let items = command_items(&word[1..]);
            match &mut self.popup {
                Some((built, popup)) => {
                    *built = word;
                    popup.update(items);
                }
                None => self.popup = Some((word, Popup::new(items))),
            }
            return;
        }
        let Some(query) = word.strip_prefix('@') else {
            self.popup = None;
            return;
        };
        if self.popup.as_ref().is_some_and(|(built, _)| *built == word) {
            return;
        }

        let popup = match self.popup.take() {
            Some((_, popup)) => popup,
            None => Popup::new(Vec::new()),
        };
        self.popup = Some((word.clone(), popup));
        self.search_files(query.to_string(), Duration::ZERO);
    }

    /// Asks for files matching `query` after `delay`.
    fn search_files(&self, query: String, delay: Duration) {
        let dir = self.model.dir().to_string();
        self.spawn(move |client| async move {
            tokio::time::sleep(delay).await;
            let search = FilesSearch {
                dir,
                query: query.clone(),
                limit: FILE_MATCHES,
            };
            let matches = client.call(search).await?;
            Ok(Some(Msg::Files { query, matches }))
        });
    }

    /// Wheel scrolling, and drag to select: letting go copies.
    fn mouse(&mut self, mouse: MouseEvent) {
        let at = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::ScrollUp => self.transcript.scroll_rows(-WHEEL_ROWS),
            MouseEventKind::ScrollDown => self.transcript.scroll_rows(WHEEL_ROWS),
            MouseEventKind::Down(MouseButton::Left) => self.selection = Some(Selection::at(at)),
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(selection) = &mut self.selection {
                    selection.end = at;
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let Some(selection) = self.selection.take() else {
                    return;
                };
                if selection.start == selection.end {
                    return;
                }
                match select::copy(&selection.text(&self.frame)) {
                    Ok(()) => self.model.info = Some("Copied".into()),
                    Err(e) => self.model.error = Some(format!("Copying: {e:#}")),
                }
            }
            _ => {}
        }
    }

    /// Offers the key to the top view, then the open prompt, then the composer, until one
    /// takes it.
    fn key(&mut self, key: KeyEvent) {
        self.model.error = None;
        self.model.info = None;
        self.sync_prompt();

        if let Some(view) = self.views.last_mut() {
            let outcome = view.key(key, &self.keymap);
            if outcome != Outcome::Ignored {
                return self.outcome(outcome, false);
            }
        }
        if let Some(prompt) = &mut self.prompt {
            let outcome = prompt.menu.key(key, &self.keymap);
            if outcome != Outcome::Ignored {
                return self.outcome(outcome, true);
            }
        }
        if let Some((word, popup)) = &mut self.popup {
            match popup.key(key, &self.keymap) {
                Outcome::Ignored => {}
                Outcome::Handled(_) => return,
                Outcome::Done(action) => {
                    if action.is_none() {
                        self.dismissed = Some(word.clone());
                    }
                    self.popup = None;
                    if let Some(action) = action {
                        self.act(action);
                    }
                    return self.sync_popup();
                }
            }
        }
        let outcome = self.composer.key(key, &self.keymap);
        self.outcome(outcome, false);
        self.sync_popup();
    }

    /// Acts on what a view did with a key; `prompt` says it was the prompt's menu.
    fn outcome(&mut self, outcome: Outcome, prompt: bool) {
        let action = match outcome {
            Outcome::Ignored => None,
            Outcome::Handled(action) => action,
            Outcome::Done(action) => {
                match prompt {
                    true => self.close_prompt(action.as_ref()),
                    false => {
                        self.views.pop();
                    }
                }
                action
            }
        };

        if let Some(action) = action {
            self.act(action);
        }
    }

    /// The prompt's menu finished. Unless it only answered one question of several, the
    /// prompt counts as answered until its answer comes back.
    fn close_prompt(&mut self, action: Option<&Action>) {
        let Some(prompt) = self.prompt.take() else {
            return;
        };
        // Runs before the action, so `answers` doesn't count this one yet.
        let partial = match (&self.model.prompt, action) {
            (
                Some(Prompt::Question {
                    questions, answers, ..
                }),
                Some(Action::AnswerQuestion { .. }),
            ) => answers.len() + 1 < questions.len(),
            _ => false,
        };

        if !partial {
            self.answered = Some(prompt.id);
        }
    }

    fn message(&mut self, msg: Msg) {
        let open = self.model.session.as_ref().map(|s| s.id);
        match msg {
            Msg::Fatal(error) => self.quit = Some(Err(anyhow::anyhow!(error))),
            Msg::Feed(id, item) if Some(id) == open => {
                self.model.feed(item);
                self.follow_config();
            }
            Msg::Tasks(id, tasks) if Some(id) == open => self.model.tasks = tasks,
            Msg::History(id, events) if Some(id) == open => self.model.history(events),
            Msg::HistoryFailed(id, error) if Some(id) == open => {
                self.model.history_failed();
                self.model.error = Some(error);
            }
            Msg::Sessions(directory) => {
                let menu = self.sessions_menu(directory);
                self.views.push(Box::new(menu));
            }
            Msg::Created(session) => self.show(Model::open(*session)),
            Msg::Untrusted(input) => {
                let menu = self.trust_menu(input);
                self.views.push(Box::new(menu));
            }
            Msg::Config(dir, resolution) if dir == self.model.dir() => {
                self.model.settings = Some(resolution.settings);
            }
            Msg::Config(..) => {}
            Msg::Models { models, pick } => {
                self.model.models = models;
                match pick.as_deref() {
                    // First run: nothing works without a provider.
                    None if self.model.models.is_empty() => self.act(Action::Login),
                    None => {}
                    Some("") => {
                        let menu = self.models_menu();
                        self.views.push(Box::new(menu));
                    }
                    Some(name) => self.act(Action::ChooseModel(name.to_string())),
                }
            }
            Msg::ProvidersChanged { models, info } => {
                self.model.models = models;
                self.model.info = Some(info);
            }
            Msg::Archived(id) if Some(id) == open => self.act(Action::NewDraft),
            Msg::Archived(_) => {}
            Msg::Status(status) => {
                let pager = Pager::new("Status", self.status_lines(&status), &self.keymap);
                self.views.push(Box::new(pager));
            }
            Msg::Devices(devices) if devices.user.is_none() => {
                let items = vec![
                    Item::new(
                        "Start a network from this machine",
                        Action::NetworkForm {
                            key: devices.key,
                            name: devices.name.clone(),
                        },
                    ),
                    Item::new(
                        "Join a network with a link",
                        Action::JoinForm { name: devices.name },
                    ),
                ];
                let menu = Menu::new(items)
                    .title("Devices")
                    .body("This machine isn't in a network of your devices yet.");
                self.views.push(Box::new(menu));
            }
            Msg::Devices(devices) => {
                let mut items = vec![Item::new("Add a device", Action::Invite)];
                if self.model.node.is_some() {
                    items.push(Item::new(
                        "Back to this machine",
                        Action::OpenNode {
                            target: None,
                            session: None,
                        },
                    ));
                }
                for device in &devices.devices {
                    let other = device.key != devices.key && device.kind == DeviceKind::Node;
                    if other && self.model.node.as_ref() != Some(&device.name) {
                        let target = Some((device.key.clone(), device.name.clone()));
                        items.push(Item::new(
                            format!("Open {}", device.name),
                            Action::OpenNode {
                                target,
                                session: None,
                            },
                        ));
                    }
                }
                for device in devices.devices.iter().filter(|d| d.key != devices.key) {
                    items.push(Item::new(
                        format!("Remove {}", device.name),
                        Action::RemoveForm {
                            key: device.key.clone(),
                            name: device.name.clone(),
                            heads: devices.heads.clone(),
                        },
                    ));
                }
                let menu = Menu::new(items)
                    .title("Devices")
                    .body(&device_text(&devices));
                self.views.push(Box::new(menu));
            }
            Msg::Opened {
                connection,
                node,
                mut sessions,
                projects,
                then,
            } => {
                self.connection = connection;
                let (key, node) = node.unzip();
                self.on = key;
                if let Some((_, task)) = self.config.take() {
                    task.abort();
                }
                if node.is_none()
                    && let Ok(dir) = std::env::current_dir()
                {
                    self.here = dir.display().to_string();
                }
                if let Some(project) = node.as_ref().and(projects.first()) {
                    self.here = project.clone();
                }
                self.model.node = node.clone();
                if let Some(session) = then {
                    return self.show(Model::open(*session));
                }
                self.show(Model::draft(self.here.clone()));

                sessions.sort_by_key(|s| std::cmp::Reverse(s.created_at));
                let mut items: Vec<Item> = projects
                    .into_iter()
                    .map(|path| {
                        Item::new(format!("New session in {path}"), Action::NewDraftIn(path))
                    })
                    .collect();
                items.extend(sessions.into_iter().map(|s| {
                    let title = s.title.clone().unwrap_or_else(|| "untitled".into());
                    Item::new(title, Action::Open(Box::new(s.clone()))).detail(s.working_dir)
                }));
                let title = match &node {
                    Some(node) => format!("On {node}"),
                    None => "On this machine".into(),
                };
                let body = match items.is_empty() {
                    true => {
                        "No projects here yet: run hame in a folder on that machine to trust \
                             one."
                    }
                    false => "Start a session in a project, or resume one.",
                };
                let menu = Menu::new(items).title(title).body(body).filterable();
                self.views.push(Box::new(menu));
            }
            Msg::Show { title, lines } => {
                let lines = lines.into_iter().map(Line::from).collect();
                self.views
                    .push(Box::new(Pager::new(title, lines, &self.keymap)));
            }
            Msg::PairRequest {
                id,
                code,
                device,
                parents,
            } => {
                let body = format!(
                    "Code {code}: approve only if the other machine shows the same.\n\
                     Key {}{}",
                    device.key.fmt_short(),
                    if device.admin.is_some() {
                        ", as an admin"
                    } else {
                        ""
                    },
                );
                let form = Form::new(format!("Add {}?", device.name), move |values| {
                    Action::ApproveDevice {
                        id: id.clone(),
                        device: device.clone(),
                        parents: parents.clone(),
                        passphrase: Secret::new(values.into_iter().next().unwrap_or_default()),
                    }
                })
                .body(&body)
                .secret("Passphrase");
                self.views.push(Box::new(form));
            }
            Msg::Info(info) => self.model.info = Some(info),
            Msg::Image(image) => self.composer.add_image(image),
            Msg::Files { query, matches } => {
                let word = format!("@{query}");
                let Some((built, popup)) = &mut self.popup else {
                    return;
                };
                if *built != word {
                    return;
                }
                let items = matches
                    .files
                    .into_iter()
                    .map(|file| PopupItem {
                        label: file.path.clone(),
                        detail: String::new(),
                        complete: Action::PickFile(file.path.clone()),
                        accept: Action::PickFile(file.path),
                    })
                    .collect();
                popup.update(items);
                popup.empty = matches.scanning.then(|| "Scanning files…".to_string());
                if matches.scanning {
                    self.search_files(query, RESCAN);
                }
            }
            Msg::Failed(error) => {
                self.answered = None;
                self.model.error = Some(error);
            }
            Msg::Feed(..) | Msg::Tasks(..) | Msg::History(..) | Msg::HistoryFailed(..) => {}
        }
    }

    /// Puts a session or draft on screen, following the session's feed.
    fn show(&mut self, model: Model) {
        if let Some(feed) = self.feed.take() {
            feed.abort();
        }
        self.transcript = Transcript::default();
        self.prompt = None;
        self.answered = None;
        let session = model.session.as_ref().map(|s| s.id);
        let previous = std::mem::replace(&mut self.model, model);
        if previous.dir() == self.model.dir() {
            self.model.settings = previous.settings;
        }
        self.model.models = previous.models;
        self.model.node = previous.node;
        self.follow_config();
        let Some(id) = session else {
            return;
        };

        let (connection, tx) = (Arc::clone(&self.connection), self.tx.clone());
        let mut feed = SessionFeed::new(connection, id, 0);
        self.feed = Some(tokio::spawn(async move {
            loop {
                let msg = match feed.next().await {
                    Ok(item) => Msg::Feed(id, item),
                    Err(e) => Msg::Fatal(e.to_string()),
                };
                let fatal = matches!(msg, Msg::Fatal(_));
                if tx.send(msg).is_err() || fatal {
                    return;
                }
            }
        }));
        self.spawn(move |client| async move {
            let tasks = client.call(SessionTasks { session: id }).await?;
            Ok(Some(Msg::Tasks(id, tasks.tasks)))
        });
    }

    /// `/status`: the daemon, the session and what it runs with.
    fn status_lines(&self, status: &Status) -> Vec<Line<'static>> {
        let model = &self.model;
        let (mode, _) = theme::mode(model.mode());
        let mut rows = vec![(
            "Daemon",
            format!(
                "{} (protocol {}), pid {}, up {}s",
                status.daemon_version, status.protocol_version, status.pid, status.uptime_secs
            ),
        )];
        match &model.session {
            Some(session) => {
                rows.push(("Session", session.id.to_string()));
                rows.push((
                    "Title",
                    session.title.clone().unwrap_or_else(|| "untitled".into()),
                ));
                rows.push(("Started in", session.working_dir.clone()));
            }
            None => rows.push(("Session", "draft".into())),
        }
        rows.push(("Folder", model.dir().to_string()));
        rows.push(("Model", model.model_name().unwrap_or_else(|| "none".into())));
        if let Some(reasoning) = model.reasoning() {
            rows.push(("Reasoning", reasoning.to_string()));
        }
        rows.push(("Mode", mode.to_string()));
        if let Some(usage) = &model.usage {
            let input = usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
            let context = match model.context_used() {
                Some(used) => format!("{input} tokens ({used}%)"),
                None => format!("{input} tokens"),
            };
            rows.push(("Context", context));
        }

        rows.into_iter()
            .map(|(name, value)| {
                Line::from(vec![
                    Span::styled(format!("{name:<12}"), theme::BOLD),
                    Span::raw(value),
                ])
            })
            .collect()
    }

    /// Follows the settings of the folder on screen, if it isn't followed already. The
    /// subscription is made again after the connection drops.
    pub(super) fn follow_config(&mut self) {
        let dir = self.model.dir().to_string();
        if self
            .config
            .as_ref()
            .is_some_and(|(followed, _)| *followed == dir)
        {
            return;
        }
        if let Some((_, task)) = self.config.take() {
            task.abort();
        }

        let (connection, tx) = (Arc::clone(&self.connection), self.tx.clone());
        let path = dir.clone();
        let task = tokio::spawn(async move {
            loop {
                if let Ok(client) = connection.client().await
                    && let Ok(mut sub) = client.stream(ConfigSubscribe { path: path.clone() }).await
                {
                    while let Some(Ok(resolution)) = sub.next().await {
                        let msg = Msg::Config(path.clone(), Box::new(resolution));
                        if tx.send(msg).is_err() {
                            return;
                        }
                    }
                }
                tokio::time::sleep(CONFIG_RETRY).await;
            }
        });
        self.config = Some((dir, task));
    }

    fn fetch_history(&self, session: SessionId, before_seq: u64) {
        let tx = self.tx.clone();
        let connection = Arc::clone(&self.connection);
        tokio::spawn(async move {
            let page = async {
                let client = connection.client().await?;
                let history = client
                    .call(SessionHistory {
                        session,
                        before_seq,
                        until_seq: 0,
                    })
                    .await?;
                anyhow::Ok(history.events)
            };
            let _ = tx.send(match page.await {
                Ok(events) => Msg::History(session, events),
                Err(e) => Msg::HistoryFailed(session, format!("{e:#}")),
            });
        });
    }

    /// Makes a call whose only answer that matters is a failure.
    fn call<M>(&self, method: M)
    where
        M: hame_proto::rpc::Method<Service = hame_proto::control::Control> + Send + Sync + 'static,
        M::Output: Send,
    {
        self.spawn(move |client| async move {
            client.call(method).await?;
            Ok(None)
        });
    }

    /// Runs `work` with the node on screen's client and reports its message, or its
    /// failure.
    fn spawn<F, Fut>(&self, work: F)
    where
        F: FnOnce(Arc<hame_client::Client>) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<Option<Msg>>> + Send,
    {
        self.spawn_on(Arc::clone(&self.connection), work);
    }

    /// Like [`App::spawn`], on this machine's daemon.
    fn spawn_local<F, Fut>(&self, work: F)
    where
        F: FnOnce(Arc<hame_client::Client>) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<Option<Msg>>> + Send,
    {
        self.spawn_on(Arc::clone(&self.local), work);
    }

    fn spawn_on<F, Fut>(&self, connection: Arc<Connection>, work: F)
    where
        F: FnOnce(Arc<hame_client::Client>) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<Option<Msg>>> + Send,
    {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let result = match connection.client().await {
                Ok(client) => work(client).await,
                Err(e) => Err(e.into()),
            };
            let msg = match result {
                Ok(Some(msg)) => msg,
                Ok(None) => return,
                Err(e) => Msg::Failed(format!("{e:#}")),
            };
            let _ = tx.send(msg);
        });
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The device list, this machine first.
fn device_text(devices: &Devices) -> String {
    let mut lines = vec![format!(
        "Network {}",
        &devices.user.as_deref().unwrap_or_default()[..12]
    )];
    let mut sorted: Vec<_> = devices.devices.iter().collect();
    sorted.sort_by_key(|device| (device.key != devices.key, device.name.clone()));
    for device in sorted {
        let kind = match device.kind {
            DeviceKind::Node => "node",
            DeviceKind::Client => "client",
        };
        let mut notes = vec![kind];
        if device.admin {
            notes.push("admin");
        }
        if device.key == devices.key {
            notes.push("this machine");
        }
        lines.push(format!(
            "{}  {}  {}",
            device.name,
            notes.join(", "),
            &device.key[..12]
        ));
    }

    lines.join("\n")
}

/// The `/` list for what's typed after the slash: prefix matches, then other substrings.
fn command_items(typed: &str) -> Vec<PopupItem> {
    let mut ranked: Vec<(bool, &Command)> = COMMANDS
        .iter()
        .filter(|c| c.name.contains(typed))
        .map(|c| (!c.name.starts_with(typed), c))
        .collect();
    ranked.sort_by_key(|(later, _)| *later);

    ranked
        .into_iter()
        .map(|(_, command)| {
            let label = match command.args {
                Some(args) => format!("/{} {args}", command.name),
                None => format!("/{}", command.name),
            };
            PopupItem {
                label,
                detail: command.description.to_string(),
                complete: Action::Complete(format!("/{} ", command.name)),
                accept: Action::AcceptCommand(command.name),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use hame_proto::control::session::SessionState;

    use super::*;

    fn session(dir: &str, created_at: i64) -> SessionInfo {
        SessionInfo {
            id: SessionId::now_v7(),
            title: None,
            working_dir: dir.into(),
            current_dir: dir.into(),
            created_at,
            archived: false,
            last_seq: 0,
            state: SessionState::Idle,
            model: None,
            reasoning: None,
            mode: None,
        }
    }

    #[test]
    fn startup_opens_this_folders_latest_session_not_a_newer_one_elsewhere() {
        let sessions = vec![session("/a", 1), session("/b", 3), session("/a", 2)];

        let opened = latest_in(sessions, "/a").unwrap();

        assert_eq!((opened.working_dir.as_str(), opened.created_at), ("/a", 2));
    }
}
