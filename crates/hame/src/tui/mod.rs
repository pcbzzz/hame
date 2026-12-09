//! The terminal UI (docs/architecture/clients.md#the-tui): one session or draft on screen,
//! over a connection that carries on across daemon restarts.

mod action;
mod commands;
mod frame;
mod keymap;
mod model;
mod render;
mod screen;
mod transcript;
mod views;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use futures_util::StreamExt;
use hame_client::{ConnectOptions, Connection, FeedItem, SessionFeed};
use hame_proto::control::session::{
    EventRecord, PromptId, SendMode, SessionHistory, SessionId, SessionInfo, SessionList,
    SessionTasks, Task,
};
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event, EventStream, KeyEvent, KeyEventKind,
};
use ratatui::crossterm::execute;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use action::Action;
use frame::Frames;
use keymap::Keymap;
use model::{Model, Prompt};
use render::{Column, Inset, Lines, Renderable};
use transcript::Transcript;
use views::composer::Composer;
use views::menu::Menu;
use views::{Outcome, View};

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
    Sessions(Vec<SessionInfo>),
    /// A draft became this session, its first message sent.
    Created(Box<SessionInfo>),
    /// The draft's folder isn't a project; the message waits on trusting it.
    Untrusted {
        text: String,
        mode: SendMode,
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
    connection: Arc<Connection>,
    tx: mpsc::UnboundedSender<Msg>,
    frames: Frames,
    /// Forwards the open session's feed into the loop.
    feed: Option<JoinHandle<()>>,
    /// The folder `hame` was started in.
    here: String,

    model: Model,
    transcript: Transcript,
    keymap: Keymap,
    composer: Composer,
    /// Views opened over the composer, top last.
    views: Vec<Box<dyn View>>,
    prompt: Option<PromptMenu>,
    /// A prompt answered here whose answer hasn't come back yet, so its menu stays shut.
    answered: Option<PromptId>,

    quit_armed: Option<Instant>,
    quit: Option<anyhow::Result<()>>,
}

/// Runs the TUI until the user quits.
pub async fn run(options: ConnectOptions, start: Start) -> anyhow::Result<ExitCode> {
    let connection = Arc::new(Connection::open(options).await?);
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
        connection,
        tx,
        frames,
        feed: None,
        here,
        model: Model::default(),
        transcript: Transcript::default(),
        keymap: Keymap,
        composer: Composer::default(),
        views: Vec::new(),
        prompt: None,
        answered: None,
        quit_armed: None,
        quit: None,
    };
    app.show(model);
    if start == Start::Resume {
        app.act(Action::ListSessions);
    }

    let mut terminal = ratatui::init();
    execute!(std::io::stdout(), EnableBracketedPaste)?;
    let result = app.run(&mut terminal, &mut rx, &mut draws).await;
    execute!(std::io::stdout(), DisableBracketedPaste)?;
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
                    Some(Ok(event)) => self.event(event),
                    Some(Err(e)) => return Err(e).context("reading the terminal"),
                    None => return Ok(()),
                },
                Some(msg) = rx.recv() => self.message(msg),
                Some(()) = draws.recv() => {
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
        terminal.draw(|frame| {
            let area = frame.area();
            let screen = self.screen(now);
            screen.render(area, frame.buffer_mut());
            if let Some(cursor) = screen.cursor(area) {
                frame.set_cursor_position(cursor);
            }
        })?;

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
            .push(Lines(self.model.task_lines()))
            .push(Lines(self.model.waiting_lines()));
        let column = match (self.views.last(), &self.prompt) {
            (Some(view), _) => column.push(&**view).push(&self.composer),
            (None, Some(prompt)) => column.push(&prompt.menu),
            (None, None) => column.push(&self.composer),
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
            Event::Paste(text) => {
                let (outcome, prompt) = match (self.views.last_mut(), &mut self.prompt) {
                    (Some(view), _) => (view.paste(&text), false),
                    (None, Some(prompt)) => (prompt.menu.paste(&text), true),
                    (None, None) => (self.composer.paste(&text), false),
                };
                self.outcome(outcome, prompt);
            }
            _ => {}
        }
    }

    /// Offers the key to the top view, then the open prompt, then the composer, until one
    /// takes it.
    fn key(&mut self, key: KeyEvent) {
        self.model.error = None;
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
        let outcome = self.composer.key(key, &self.keymap);
        self.outcome(outcome, false);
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
            Msg::Feed(id, item) if Some(id) == open => self.model.feed(item),
            Msg::Tasks(id, tasks) if Some(id) == open => self.model.tasks = tasks,
            Msg::History(id, events) if Some(id) == open => self.model.history(events),
            Msg::HistoryFailed(id, error) if Some(id) == open => {
                self.model.history_failed();
                self.model.error = Some(error);
            }
            Msg::Sessions(sessions) => {
                let menu = self.sessions_menu(sessions);
                self.views.push(Box::new(menu));
            }
            Msg::Created(session) => self.show(Model::open(*session)),
            Msg::Untrusted { text, mode } => {
                let menu = self.trust_menu(text, mode);
                self.views.push(Box::new(menu));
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
        self.model = model;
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

    /// Runs `work` with the connected client and reports its message, or its failure.
    fn spawn<F, Fut>(&self, work: F)
    where
        F: FnOnce(Arc<hame_client::Client>) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<Option<Msg>>> + Send,
    {
        let tx = self.tx.clone();
        let connection = Arc::clone(&self.connection);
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
