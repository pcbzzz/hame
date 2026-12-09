//! Everything the user can make happen. Keys, commands and menu picks all produce an
//! [`Action`]; the handler here runs it, calling the daemon where needed, and results come
//! back as model updates.

use std::path::Path;
use std::time::{Duration, Instant};

use hame_proto::control::DaemonStatus;
use hame_proto::control::config::{PermissionMode, ProjectAdd};
use hame_proto::control::provider::{
    ProviderAdd, ProviderModels, ProviderRemove, ProviderType, Secret,
};
use hame_proto::control::session::{
    Answer, InputCancel, InputSend, PermissionAnswer, PromptId, QuestionAnswer, QuestionReply,
    SendMode, SessionArchive, SessionCreate, SessionId, SessionInfo, SessionInterrupt, SessionList,
    SessionRename, SessionSetDir, SessionSetMode, SessionSetModel,
};
use hame_proto::rpc::client;
use hame_proto::rpc::message::ErrorCode;
use ratatui::crossterm::event::{DisableMouseCapture, EnableMouseCapture};
use ratatui::crossterm::execute;

use super::commands::Command;
use super::model::Model;
use super::render::theme;
use super::transcript::Transcript;
use super::views::form::Form;
use super::views::menu::{Item, Menu};
use super::views::pager::Pager;
use super::{App, Msg};

/// The modes Shift+Tab cycles through. The looser ones are picked with `/mode` only.
const CYCLE: [PermissionMode; 3] = [
    PermissionMode::Ask,
    PermissionMode::AcceptEdits,
    PermissionMode::ReadOnly,
];

/// The modes `/mode` offers. Auto isn't offered until its reviewer exists.
const MODES: [PermissionMode; 4] = [
    PermissionMode::ReadOnly,
    PermissionMode::Ask,
    PermissionMode::AcceptEdits,
    PermissionMode::AllowAll,
];

/// How long after a Ctrl+C on an empty composer a second one quits.
const QUIT_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Sends the composer's text, or runs it if it names a command.
    Submit(SendMode),
    Interrupt,
    /// Takes the last waiting message back into the composer.
    TakeBack,
    /// Clears the composer; on an empty one, a second press quits.
    Clear,
    Answer {
        id: PromptId,
        answer: Answer,
    },
    /// Answers the open question prompt's current question.
    AnswerQuestion {
        id: PromptId,
        answer: String,
    },
    DeclineQuestion {
        id: PromptId,
    },
    /// Trusts the draft's folder as a project, then sends the message that needed it.
    TrustAndSend {
        text: String,
        mode: SendMode,
    },
    /// Puts text back in the composer, e.g. a message whose send was given up.
    Restore(String),
    NewDraft,
    ListSessions,
    Open(Box<SessionInfo>),
    Help,
    /// Opens the whole transcript, expanded, in the pager.
    Expand,
    /// Shows every task, or collapses the list to the current one.
    ExpandTasks,
    /// Moves to the next mode of [`CYCLE`].
    CycleMode,
    /// Opens the mode picker, or sets the named mode.
    PickMode(String),
    SetMode(PermissionMode),
    /// Opens the model picker, or picks the named model.
    PickModel(String),
    /// Picks a model, asking for its reasoning level if it has levels.
    ChooseModel(String),
    SetModel {
        model: String,
        reasoning: Option<String>,
    },
    /// Opens provider setup: pick a type, then paste its key.
    Login,
    LoginForm(ProviderType),
    AddProvider {
        provider_type: ProviderType,
        url: Option<String>,
        secret: Secret,
    },
    /// Opens the picker of providers to remove.
    Logout,
    RemoveProvider(String),
    /// Sets the session's title, or opens a form for it.
    Rename(String),
    Archive,
    /// Trusts the folder on screen as a project.
    Trust,
    Status,
    /// Moves the session's current folder.
    Cd(String),
    /// Writes the transcript to a file.
    Export(String),
    /// Hands the mouse to the terminal for its own selection, or takes it back.
    Raw,
    Scroll(isize),
    Quit,
}

impl App {
    /// Runs an action.
    pub(super) fn act(&mut self, action: Action) {
        match action {
            Action::Submit(mode) => self.submit(mode),
            Action::Interrupt => {
                if let Some(session) = self.session_id() {
                    self.call(SessionInterrupt { session });
                }
            }
            Action::TakeBack => {
                let Some(item) = self.model.waiting_items().last() else {
                    return;
                };
                let (id, text) = (item.id, item.text.clone());
                self.composer.set(&text);
                if let Some(session) = self.session_id() {
                    self.call(InputCancel { session, id });
                }
            }
            Action::Clear => {
                if !self.composer.is_empty() {
                    self.composer.set("");
                    return;
                }
                match self.quit_armed {
                    Some(at) if at.elapsed() < QUIT_WINDOW => self.quit = Some(Ok(())),
                    _ => {
                        self.quit_armed = Some(Instant::now());
                        self.model.error = Some("Press Ctrl+C again to quit".into());
                    }
                }
            }
            Action::Answer { id, answer } => {
                if let Some(session) = self.session_id() {
                    self.call(PermissionAnswer {
                        session,
                        id,
                        answer,
                    });
                }
            }
            Action::AnswerQuestion { id, answer } => {
                if let Some(answers) = self.model.answer_question(id, answer) {
                    self.reply(id, QuestionReply::Answered { answers });
                }
            }
            Action::DeclineQuestion { id } => self.reply(id, QuestionReply::Declined),
            Action::TrustAndSend { text, mode } => self.create(text, mode, true),
            Action::Restore(text) => self.composer.set(&text),
            Action::NewDraft => self.show(Model::draft(self.here.clone())),
            Action::ListSessions => self.spawn(|client| async move {
                let list = client
                    .call(SessionList {
                        include_archived: false,
                    })
                    .await?;
                Ok(Some(Msg::Sessions(list.sessions)))
            }),
            Action::Open(session) => self.show(Model::open(*session)),
            Action::Help => self.views.push(Box::new(Pager::help(&self.keymap))),
            Action::Expand => {
                let lines = Transcript::expanded(&self.model);
                let pager = Pager::new("Transcript", lines, &self.keymap).at_bottom();
                self.views.push(Box::new(pager));
            }
            Action::ExpandTasks => self.tasks_expanded = !self.tasks_expanded,
            Action::CycleMode => {
                let at = CYCLE.iter().position(|m| *m == self.model.mode());
                let next = at.map_or(CYCLE[0], |at| CYCLE[(at + 1) % CYCLE.len()]);
                self.act(Action::SetMode(next));
            }
            Action::PickMode(name) => match name.as_str() {
                "" => self.views.push(Box::new(self.modes_menu())),
                name => match MODES.iter().find(|m| theme::mode(**m).0 == name) {
                    Some(mode) => self.act(Action::SetMode(*mode)),
                    None => self.model.error = Some(format!("No mode called {name}")),
                },
            },
            Action::SetMode(mode) => match self.session_id() {
                Some(session) => self.call(SessionSetMode {
                    session,
                    mode: Some(mode),
                }),
                None => self.model.chosen.mode = Some(mode),
            },
            Action::PickModel(name) => self.spawn(move |client| async move {
                let models = client.call(ProviderModels {}).await?;
                Ok(Some(Msg::Models {
                    models: models.providers,
                    pick: Some(name),
                }))
            }),
            Action::ChooseModel(name) => {
                let levels = self
                    .model
                    .model_info(&name)
                    .map(|m| m.reasoning_levels.clone())
                    .unwrap_or_default();
                match levels.is_empty() {
                    true => self.act(Action::SetModel {
                        model: name,
                        reasoning: None,
                    }),
                    false => self.views.push(Box::new(reasoning_menu(name, levels))),
                }
            }
            Action::SetModel { model, reasoning } => match self.session_id() {
                Some(session) => self.call(SessionSetModel {
                    session,
                    model: Some(model),
                    reasoning,
                }),
                None => {
                    self.model.chosen.model = Some(model);
                    self.model.chosen.reasoning = reasoning;
                }
            },
            Action::Login => self.views.push(Box::new(login_menu())),
            Action::LoginForm(provider_type) => {
                let form = Form::new(format!("Add {}", provider_type.as_str()), move |values| {
                    let mut values = values.into_iter();
                    let secret = Secret::new(values.next().unwrap_or_default());
                    let url = values.next().filter(|url| !url.is_empty());
                    Action::AddProvider {
                        provider_type,
                        url,
                        secret,
                    }
                })
                .body("The key is checked with the provider, then kept in the system keychain.")
                .secret("API key")
                .field("Endpoint (optional)", "");
                self.views.push(Box::new(form));
            }
            Action::AddProvider {
                provider_type,
                url,
                secret,
            } => self.spawn(move |client| async move {
                let add = ProviderAdd {
                    provider_type,
                    name: None,
                    url,
                    secret: Some(secret),
                    verify: true,
                };
                let added = client.call(add).await?;
                let models = client.call(ProviderModels {}).await?;
                Ok(Some(Msg::ProvidersChanged {
                    models: models.providers,
                    info: format!("Added {}", added.name),
                }))
            }),
            Action::Logout => {
                let items = self
                    .model
                    .models
                    .iter()
                    .map(|p| Item::new(&p.provider, Action::RemoveProvider(p.provider.clone())))
                    .collect();
                let menu = Menu::new(items).title("Remove a provider and its key");
                self.views.push(Box::new(menu));
            }
            Action::RemoveProvider(name) => self.spawn(move |client| async move {
                client.call(ProviderRemove { name: name.clone() }).await?;
                let models = client.call(ProviderModels {}).await?;
                Ok(Some(Msg::ProvidersChanged {
                    models: models.providers,
                    info: format!("Removed {name}"),
                }))
            }),
            Action::Rename(title) => {
                let Some(session) = self.model.session.as_ref() else {
                    self.model.error = Some("A draft is named once it's a session".into());
                    return;
                };
                if title.is_empty() {
                    let current = session.title.clone().unwrap_or_default();
                    let form = Form::new("Rename the session", |values| {
                        Action::Rename(values.into_iter().next().unwrap_or_default())
                    })
                    .field("Title", &current);
                    self.views.push(Box::new(form));
                    return;
                }
                let session = session.id;
                self.call(SessionRename {
                    session,
                    title: Some(title),
                });
            }
            Action::Archive => {
                let Some(session) = self.session_id() else {
                    return;
                };
                self.spawn(move |client| async move {
                    client.call(SessionArchive { session }).await?;
                    Ok(Some(Msg::Archived(session)))
                });
            }
            Action::Trust => {
                let path = self.model.dir().to_string();
                self.spawn(move |client| async move {
                    let project = client.call(ProjectAdd { path }).await?;
                    Ok(Some(Msg::Info(format!("Trusted {}", project.path))))
                });
            }
            Action::Status => self.spawn(|client| async move {
                let status = client.call(DaemonStatus {}).await?;
                Ok(Some(Msg::Status(status)))
            }),
            Action::Cd(dir) => self.cd(&dir),
            Action::Export(path) => self.export(&path),
            Action::Raw => {
                self.raw = !self.raw;
                let set = match self.raw {
                    true => execute!(std::io::stdout(), DisableMouseCapture),
                    false => execute!(std::io::stdout(), EnableMouseCapture),
                };
                match (set, self.raw) {
                    (Err(e), _) => self.model.error = Some(format!("Setting the mouse: {e}")),
                    (Ok(()), true) => {
                        self.model.info =
                            Some("The terminal selects now; /raw again to scroll".into())
                    }
                    (Ok(()), false) => self.model.info = Some("Mouse back".into()),
                }
            }
            Action::Scroll(rows) => self.transcript.scroll(rows),
            Action::Quit => self.quit = Some(Ok(())),
        }
    }

    /// Moves the session's current folder, or a draft's, relative to where it is now.
    fn cd(&mut self, dir: &str) {
        if dir.is_empty() {
            self.model.error = Some("Usage: /cd <folder>".into());
            return;
        }
        let path = Path::new(self.model.dir()).join(dir);
        let Ok(path) = path.canonicalize() else {
            self.model.error = Some(format!("No folder {}", path.display()));
            return;
        };
        let dir = path.display().to_string();

        match self.session_id() {
            Some(session) => self.call(SessionSetDir { session, dir }),
            None => {
                self.model.here = dir;
                self.follow_config();
            }
        }
    }

    /// Writes the expanded transcript as plain text to `path`, or to a file named after the
    /// session in the current folder.
    fn export(&mut self, path: &str) {
        let path = match path {
            "" => {
                let name = match &self.model.session {
                    Some(session) => session.id.to_string(),
                    None => "draft".into(),
                };
                format!("hame-{name}.txt")
            }
            path => path.to_string(),
        };
        let path = Path::new(self.model.dir()).join(path);
        let text = Transcript::expanded(&self.model)
            .iter()
            .map(|line| line.to_string().trim_end().to_string())
            .collect::<Vec<_>>()
            .join("\n");

        match std::fs::write(&path, text + "\n") {
            Ok(()) => self.model.info = Some(format!("Wrote {}", path.display())),
            Err(e) => self.model.error = Some(format!("Writing {}: {e}", path.display())),
        }
    }

    fn session_id(&self) -> Option<SessionId> {
        self.model.session.as_ref().map(|s| s.id)
    }

    fn submit(&mut self, mode: SendMode) {
        let text = self.composer.text();
        if text.trim().is_empty() {
            return;
        }
        self.composer.set("");
        if let Some(action) = Command::parse(&text) {
            self.act(action);
            return;
        }
        self.transcript.scroll_to_bottom();

        match self.session_id() {
            Some(session) => self.call(InputSend {
                session,
                text,
                attachments: Vec::new(),
                mode,
            }),
            None => self.create(text, mode, false),
        }
    }

    /// Turns the draft into a session, trusting its folder first if asked, and sends its
    /// first message.
    fn create(&self, text: String, mode: SendMode, trust: bool) {
        let here = self.model.here.clone();
        let chosen = self.model.chosen.clone();
        self.spawn(move |client| async move {
            if trust {
                client.call(ProjectAdd { path: here.clone() }).await?;
            }
            let created = client
                .call(SessionCreate {
                    title: None,
                    working_dir: here,
                })
                .await;
            let session = match created {
                Ok(session) => session,
                Err(client::Error::Remote(e)) if e.code == ErrorCode::NotTrusted => {
                    return Ok(Some(Msg::Untrusted { text, mode }));
                }
                Err(e) => return Err(e.into()),
            };
            let mut session = session;
            if chosen.model.is_some() {
                let set = SessionSetModel {
                    session: session.id,
                    model: chosen.model,
                    reasoning: chosen.reasoning,
                };
                session = client.call(set).await?;
            }
            if chosen.mode.is_some() {
                let set = SessionSetMode {
                    session: session.id,
                    mode: chosen.mode,
                };
                session = client.call(set).await?;
            }
            client
                .call(InputSend {
                    session: session.id,
                    text,
                    attachments: Vec::new(),
                    mode,
                })
                .await?;

            Ok(Some(Msg::Created(Box::new(session))))
        });
    }

    fn reply(&self, id: PromptId, reply: QuestionReply) {
        if let Some(session) = self.session_id() {
            self.call(QuestionAnswer { session, id, reply });
        }
    }

    /// The menu offering to trust the draft's folder so its message can be sent.
    pub(super) fn trust_menu(&self, text: String, mode: SendMode) -> Menu {
        let dir = self.model.here.clone();
        Menu::new(vec![
            Item::new(
                format!("Yes, trust {dir}"),
                Action::TrustAndSend {
                    text: text.clone(),
                    mode,
                },
            )
            .shortcut('y'),
            Item::new("No", Action::Restore(text.clone())).shortcut('n'),
        ])
        .title("Trust this folder as a project?")
        .body("Sessions can only start in a project. Its agent can read and run commands here.")
        .on_close(Action::Restore(text))
    }

    /// The `/mode` picker, the mode in force first.
    fn modes_menu(&self) -> Menu {
        let current = self.model.mode();
        let items = MODES
            .iter()
            .map(|mode| {
                let (name, _) = theme::mode(*mode);
                let detail = match mode {
                    PermissionMode::ReadOnly => "Reads and searches only",
                    PermissionMode::Ask => "Asks before edits and commands",
                    PermissionMode::AcceptEdits => "Edits files in the project without asking",
                    PermissionMode::Auto => "",
                    PermissionMode::AllowAll => "Runs everything without asking",
                };
                let label = match *mode == current {
                    true => format!("{name} (current)"),
                    false => name.to_string(),
                };
                Item::new(label, Action::SetMode(*mode)).detail(detail)
            })
            .collect();

        Menu::new(items).title("Permission mode")
    }

    /// The `/model` picker: every provider's models, filterable, with providers that
    /// couldn't list theirs explained.
    pub(super) fn models_menu(&self) -> Menu {
        let current = self.model.model_name();
        let mut items = Vec::new();
        let mut failed = Vec::new();
        for list in &self.model.models {
            if let Some(error) = &list.error {
                failed.push(format!("{}: {error}", list.provider));
            }
            for model in &list.models {
                let name = format!("{}/{}", list.provider, model.id);
                let label = match Some(&name) == current.as_ref() {
                    true => format!("{name} (current)"),
                    false => name.clone(),
                };
                items.push(Item::new(label, Action::ChooseModel(name)).detail(&model.display_name));
            }
        }

        Menu::new(items)
            .title("Model")
            .body(&failed.join("\n"))
            .filterable()
    }

    /// The `/resume` picker: this folder's sessions first, then the rest, newest first.
    pub(super) fn sessions_menu(&self, mut sessions: Vec<SessionInfo>) -> Menu {
        let here = &self.here;
        sessions.sort_by_key(|s| (s.working_dir != *here, std::cmp::Reverse(s.created_at)));
        let items = sessions
            .into_iter()
            .map(|s| {
                let title = s.title.clone().unwrap_or_else(|| "untitled".into());
                Item::new(title, Action::Open(Box::new(s.clone()))).detail(s.working_dir)
            })
            .collect();

        Menu::new(items).title("Resume a session").filterable()
    }
}

/// Picks a reasoning level for `model`.
fn reasoning_menu(model: String, levels: Vec<String>) -> Menu {
    let items = levels
        .into_iter()
        .map(|level| {
            let action = Action::SetModel {
                model: model.clone(),
                reasoning: Some(level.clone()),
            };
            Item::new(level, action)
        })
        .collect();

    Menu::new(items).title(format!("Reasoning level for {model}"))
}

/// Provider setup's first step: which kind of provider.
fn login_menu() -> Menu {
    let items = ProviderType::ALL
        .iter()
        .map(|t| Item::new(t.as_str(), Action::LoginForm(*t)))
        .collect();

    Menu::new(items).title("Add a provider")
}
