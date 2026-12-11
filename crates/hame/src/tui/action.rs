//! Everything the user can make happen. Keys, commands and menu picks all produce an
//! [`Action`]; the handler here runs it, calling the daemon where needed, and results come
//! back as model updates.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use base64::Engine;
use hame_client::{Client, Connection};
use hame_identity::{
    AdminSigner, Change, Device, DeviceKind, OpId, Operation, SoftwareKey, from_text, to_text,
};
use hame_proto::control::DaemonStatus;
use hame_proto::control::blob::BlobPut;
use hame_proto::control::config::{PermissionMode, ProjectAdd, ProjectList};
use hame_proto::control::device::{
    DeviceRevoke, DeviceStatus, Invitation, NetworkCreate, NetworkJoin, PairApprove, PairInvite,
};
use hame_proto::control::directory::{Directory, DirectoryList, DirectoryNode};
use hame_proto::control::files::FilesPicked;
use hame_proto::control::provider::{
    ProviderAdd, ProviderModels, ProviderRemove, ProviderType, Secret,
};
use hame_proto::control::session::{
    Answer, InputCancel, InputSend, PermissionAnswer, PromptId, QuestionAnswer, QuestionReply,
    SendMode, SessionArchive, SessionCompact, SessionCreate, SessionId, SessionInfo,
    SessionInterrupt, SessionList, SessionRename, SessionSetDir, SessionSetMode, SessionSetModel,
    ShellRun,
};
use hame_proto::conversation::Attachment;
use hame_proto::rpc::client;
use hame_proto::rpc::message::ErrorCode;
use ratatui::crossterm::event::{DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture};
use ratatui::crossterm::execute;

use super::commands::{COMMANDS, Command};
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

/// The modes `/mode` offers.
const MODES: [PermissionMode; 5] = [
    PermissionMode::ReadOnly,
    PermissionMode::Ask,
    PermissionMode::AcceptEdits,
    PermissionMode::Auto,
    PermissionMode::AllowAll,
];

/// How long after a Ctrl+C on an empty composer a second one quits.
const QUIT_WINDOW: Duration = Duration::from_secs(2);

/// What a draft's first submit sends once its session exists.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Message {
        text: String,
        attachments: Vec<Attachment>,
        mode: SendMode,
    },
    /// A `!` command.
    Shell(String),
}

impl Input {
    /// The text as it was typed, to put back in the composer.
    fn typed(&self) -> String {
        match self {
            Input::Message { text, .. } => text.clone(),
            Input::Shell(command) => format!("!{command}"),
        }
    }
}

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
    TrustAndSend(Input),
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
    /// Shows the device list, or offers to start a network.
    Devices,
    /// Asks for this machine's name and the admin key's passphrase.
    NetworkForm {
        key: String,
        name: String,
    },
    CreateNetwork {
        key: String,
        name: String,
        passphrase: Secret,
        again: Secret,
    },
    /// Asks for the link, this machine's name and, to make it an admin, a passphrase.
    JoinForm {
        name: String,
    },
    JoinNetwork {
        link: String,
        name: String,
        passphrase: Secret,
        again: Secret,
    },
    /// Makes a pairing link and waits for a device to use it.
    Invite,
    /// Asks for the passphrase to remove a device for good.
    RemoveForm {
        key: String,
        name: String,
        heads: String,
    },
    Revoke {
        key: String,
        name: String,
        heads: String,
        passphrase: Secret,
    },
    /// Puts another of your nodes on screen (`None`: this machine) with its sessions.
    OpenNode {
        /// Its key and name; `None` is this machine.
        target: Option<(String, String)>,
        /// A session to open there in place of the node's menu.
        session: Option<Box<SessionInfo>>,
    },
    /// A draft in one of the node on screen's projects.
    NewDraftIn(String),
    /// Signs the add of a device that used the link.
    ApproveDevice {
        id: String,
        device: Device,
        parents: BTreeSet<OpId>,
        passphrase: Secret,
    },
    /// Opens the picker of providers to remove.
    Logout,
    RemoveProvider(String),
    /// Approves the latest call auto mode's reviewer blocked, as the person's message.
    Approve,
    /// Sets the session's title, or opens a form for it.
    Rename(String),
    /// Summarizes the session's conversation once the turn running ends.
    Compact,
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
    /// Shows an earlier message, counting back from the newest.
    Recall(usize),
    SearchHistory,
    Editor,
    PasteImage,
    /// Replaces the word being completed.
    Complete(String),
    /// Runs a command picked from the `/` list, or completes it if it takes arguments.
    AcceptCommand(&'static str),
    /// Inserts a file picked from the `@` list.
    PickFile(String),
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
                    return self.act(Action::Recall(0));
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
            Action::TrustAndSend(input) => self.create(input, true),
            Action::Restore(text) => self.composer.set(&text),
            Action::NewDraft => self.show(Model::draft(self.here.clone())),
            Action::ListSessions => self.spawn_local(|client| async move {
                let directory = client.call(DirectoryList {}).await?;
                Ok(Some(Msg::Sessions(directory)))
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
            Action::Approve => self.approve(),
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
            Action::Compact => {
                let Some(session) = self.session_id() else {
                    return;
                };
                self.spawn(move |client| async move {
                    client.call(SessionCompact { session }).await?;
                    Ok(None)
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
            Action::Devices => self.spawn_local(|client| async move {
                let devices = client.call(DeviceStatus {}).await?;
                Ok(Some(Msg::Devices(devices)))
            }),
            Action::NetworkForm { key, name } => {
                let form = Form::new("Start a network", move |values| {
                    let mut values = values.into_iter();
                    Action::CreateNetwork {
                        key: key.clone(),
                        name: values.next().unwrap_or_default(),
                        passphrase: Secret::new(values.next().unwrap_or_default()),
                        again: Secret::new(values.next().unwrap_or_default()),
                    }
                })
                .body(
                    "This device gets an admin key, which adds and removes your devices. It's \
                     kept in a file encrypted with the passphrase.",
                )
                .field("Name", &name)
                .secret("Passphrase")
                .secret("Again");
                self.views.push(Box::new(form));
            }
            Action::CreateNetwork {
                key,
                name,
                passphrase,
                again,
            } => {
                let path = self.admin_key.clone();
                self.spawn_local(move |client| async move {
                    anyhow::ensure!(!passphrase.expose().is_empty(), "Choose a passphrase");
                    anyhow::ensure!(passphrase == again, "The passphrases don't match");
                    let admin = tokio::task::spawn_blocking(move || admin_key(&path, &passphrase))
                        .await??;

                    let device = Device {
                        key: key.parse().context("reading this machine's device key")?,
                        name,
                        kind: DeviceKind::Node,
                        admin: Some(admin.key()),
                    };
                    let genesis = Operation {
                        parents: BTreeSet::new(),
                        change: Change::Genesis(device),
                        signer: admin.key(),
                    }
                    .sign(&admin)
                    .map_err(anyhow::Error::msg)?;
                    let create = NetworkCreate {
                        genesis: to_text(&genesis),
                    };
                    let devices = client.call(create).await?;

                    Ok(Some(Msg::Devices(devices)))
                })
            }
            Action::JoinForm { name } => {
                let form = Form::new("Join a network", |values| {
                    let mut values = values.into_iter();
                    Action::JoinNetwork {
                        link: values.next().unwrap_or_default(),
                        name: values.next().unwrap_or_default(),
                        passphrase: Secret::new(values.next().unwrap_or_default()),
                        again: Secret::new(values.next().unwrap_or_default()),
                    }
                })
                .body(
                    "Paste the link /devices showed on a machine in the network. With a \
                     passphrase, this device gets an admin key too; leave it empty for a \
                     server.",
                )
                .field("Link", "")
                .field("Name", &name)
                .secret("Passphrase")
                .secret("Again");
                self.views.push(Box::new(form));
            }
            Action::JoinNetwork {
                link,
                name,
                passphrase,
                again,
            } => {
                let (path, tx) = (self.admin_key.clone(), self.tx.clone());
                self.spawn_local(move |client| async move {
                    anyhow::ensure!(passphrase == again, "The passphrases don't match");
                    let admin = match passphrase.expose().is_empty() {
                        true => None,
                        false => {
                            let key =
                                tokio::task::spawn_blocking(move || admin_key(&path, &passphrase))
                                    .await??;
                            Some(to_text(&key.key()))
                        }
                    };

                    let join = NetworkJoin { link, name, admin };
                    let mut codes = client.stream(join).await?;
                    while let Some(code) = codes.next().await {
                        let code = code?.code;
                        let _ = tx.send(Msg::Show {
                            title: "Joining".into(),
                            lines: vec![
                                format!("Code {code}"),
                                String::new(),
                                "Approve on the other machine if it shows the same code.".into(),
                            ],
                        });
                    }
                    let devices = client.call(DeviceStatus {}).await?;

                    Ok(Some(Msg::Devices(devices)))
                })
            }
            Action::Invite => {
                let tx = self.tx.clone();
                self.spawn_local(move |client| async move {
                    let mut invitation = client.stream(PairInvite {}).await?;
                    while let Some(step) = invitation.next().await {
                        let msg = match step? {
                            Invitation::Link { link } => Msg::Show {
                                title: "Add a device".into(),
                                lines: vec![
                                    "On the other machine, open /devices, choose Join and paste:"
                                        .into(),
                                    String::new(),
                                    link,
                                    String::new(),
                                    "It works once, for ten minutes. /raw lets you select it."
                                        .into(),
                                ],
                            },
                            Invitation::Request {
                                id,
                                code,
                                device,
                                parents,
                            } => Msg::PairRequest {
                                id,
                                code,
                                device: from_text(&device, "device")?,
                                parents: from_text(&parents, "operation ids")?,
                            },
                        };
                        let _ = tx.send(msg);
                    }
                    let devices = client.call(DeviceStatus {}).await?;

                    Ok(Some(Msg::Devices(devices)))
                })
            }
            Action::ApproveDevice {
                id,
                device,
                parents,
                passphrase,
            } => {
                let path = self.admin_key.clone();
                self.spawn_local(move |client| async move {
                    anyhow::ensure!(path.exists(), "This device isn't an admin");
                    let admin = tokio::task::spawn_blocking(move || {
                        SoftwareKey::open(&path, passphrase.expose())
                    })
                    .await??;

                    let name = device.name.clone();
                    let add = Operation {
                        parents,
                        change: Change::Add(device),
                        signer: admin.key(),
                    }
                    .sign(&admin)
                    .map_err(anyhow::Error::msg)?;
                    let approve = PairApprove {
                        id,
                        operation: to_text(&add),
                    };
                    client.call(approve).await?;

                    Ok(Some(Msg::Info(format!("Added {name}"))))
                })
            }
            Action::RemoveForm { key, name, heads } => {
                let title = format!("Remove {name}?");
                let form = Form::new(title, move |values| Action::Revoke {
                    key: key.clone(),
                    name: name.clone(),
                    heads: heads.clone(),
                    passphrase: Secret::new(values.into_iter().next().unwrap_or_default()),
                })
                .body(
                    "It loses access to your other devices for good: a removed device can't be \
                     added back, only set up again as a new one.",
                )
                .secret("Passphrase");
                self.views.push(Box::new(form));
            }
            Action::Revoke {
                key,
                name,
                heads,
                passphrase,
            } => {
                let path = self.admin_key.clone();
                self.spawn_local(move |client| async move {
                    anyhow::ensure!(path.exists(), "This device isn't an admin");
                    let admin = tokio::task::spawn_blocking(move || {
                        SoftwareKey::open(&path, passphrase.expose())
                    })
                    .await??;

                    let revoke = Operation {
                        parents: from_text(&heads, "operation ids")?,
                        change: Change::Revoke(key.parse().context("reading the device key")?),
                        signer: admin.key(),
                    }
                    .sign(&admin)
                    .map_err(anyhow::Error::msg)?;
                    let operation = to_text(&revoke);
                    client.call(DeviceRevoke { operation }).await?;

                    Ok(Some(Msg::Info(format!("Removed {name}"))))
                })
            }
            Action::OpenNode { target, session } => {
                let (tx, options) = (self.tx.clone(), self.options.clone());
                let options = match &target {
                    Some((key, _)) => options.node(key),
                    None => options,
                };
                let node = target;
                tokio::spawn(async move {
                    let opened = async {
                        let connection = Arc::new(Connection::open(options).await?);
                        let client = connection.client().await?;
                        let list = SessionList {
                            include_archived: false,
                        };
                        let sessions = client.call(list).await?.sessions;
                        let projects = client.call(ProjectList {}).await?.projects;
                        anyhow::Ok(Msg::Opened {
                            connection,
                            node,
                            sessions,
                            projects: projects.into_iter().map(|p| p.path).collect(),
                            then: session,
                        })
                    };
                    let msg = opened
                        .await
                        .unwrap_or_else(|e| Msg::Failed(format!("{e:#}")));
                    let _ = tx.send(msg);
                });
            }
            Action::NewDraftIn(dir) => {
                self.here = dir;
                self.show(Model::draft(self.here.clone()));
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
            Action::Recall(index) => {
                if let Some(text) = self.model.sent().nth(index) {
                    let text = text.to_string();
                    self.composer.recall(&text, index);
                }
            }
            Action::SearchHistory => {
                let items = self
                    .model
                    .sent()
                    .map(|text| {
                        let first = text.lines().next().unwrap_or_default();
                        Item::new(first, Action::Restore(text.to_string()))
                    })
                    .collect();
                let menu = Menu::new(items).title("Earlier messages").filterable();
                self.views.push(Box::new(menu));
            }
            Action::Editor => match edit(&self.composer.text()) {
                Ok(text) => {
                    self.composer.set(text.trim_end());
                    self.repaint = true;
                }
                Err(e) => {
                    self.model.error = Some(format!("Editing: {e:#}"));
                    self.repaint = true;
                }
            },
            Action::PasteImage => {
                let png = match clipboard_png() {
                    Ok(png) => png,
                    Err(e) => {
                        self.model.error = Some(format!("{e:#}"));
                        return;
                    }
                };
                self.spawn(move |client| async move {
                    let data = base64::engine::general_purpose::STANDARD.encode(png);
                    let image = client.call(BlobPut { data }).await?;
                    Ok(Some(Msg::Image(image)))
                });
            }
            Action::Complete(text) => self.composer.replace_word(&text),
            Action::AcceptCommand(name) => {
                let Some(command) = COMMANDS.iter().find(|c| c.name == name) else {
                    return;
                };
                match command.args {
                    Some(_) => self.composer.set(&format!("/{name} ")),
                    None => {
                        self.composer.set("");
                        self.act((command.action)(""));
                    }
                }
            }
            Action::PickFile(path) => {
                self.composer.replace_word(&format!("@{path} "));
                let dir = self.model.dir().to_string();
                self.call(FilesPicked { dir, path });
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

    /// Sends the person's approval of the latest blocked call, so the reviewer sees it was
    /// asked for when the agent tries again.
    fn approve(&mut self) {
        let (Some(session), Some(block)) = (self.session_id(), self.model.last_block()) else {
            self.model.error = Some("Nothing has been blocked".into());
            return;
        };
        let input = Input::Message {
            text: format!(
                "I approve the blocked {} call `{}`. Run it.",
                block.tool, block.detail
            ),
            attachments: Vec::new(),
            mode: SendMode::Steer,
        };

        self.transcript.scroll_to_bottom();
        self.spawn(move |client| async move {
            send(&client, session, input).await?;
            Ok(None)
        });
    }

    fn session_id(&self) -> Option<SessionId> {
        self.model.session.as_ref().map(|s| s.id)
    }

    fn submit(&mut self, mode: SendMode) {
        let typed = self.composer.text();
        let (text, attachments) = self.composer.message();
        if text.trim().is_empty() && attachments.is_empty() {
            return;
        }
        self.composer.set("");
        if let Some(action) = Command::parse(&typed) {
            self.act(action);
            return;
        }
        self.transcript.scroll_to_bottom();
        let input = match text.strip_prefix('!') {
            Some(command) => Input::Shell(command.trim().to_string()),
            None => Input::Message {
                text,
                attachments,
                mode,
            },
        };

        match self.session_id() {
            Some(session) => self.spawn(move |client| async move {
                send(&client, session, input).await?;
                Ok(None)
            }),
            None => self.create(input, false),
        }
    }

    /// Turns the draft into a session, trusting its folder first if asked, and sends its
    /// first input.
    fn create(&self, input: Input, trust: bool) {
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
            let mut session = match created {
                Ok(session) => session,
                Err(client::Error::Remote(e)) if e.code == ErrorCode::NotTrusted => {
                    return Ok(Some(Msg::Untrusted(input)));
                }
                Err(e) => return Err(e.into()),
            };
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
            send(&client, session.id, input).await?;

            Ok(Some(Msg::Created(Box::new(session))))
        });
    }

    fn reply(&self, id: PromptId, reply: QuestionReply) {
        if let Some(session) = self.session_id() {
            self.call(QuestionAnswer { session, id, reply });
        }
    }

    /// The menu offering to trust the draft's folder so its message can be sent.
    pub(super) fn trust_menu(&self, input: Input) -> Menu {
        let dir = self.model.here.clone();
        let text = input.typed();
        Menu::new(vec![
            Item::new(format!("Yes, trust {dir}"), Action::TrustAndSend(input)).shortcut('y'),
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
                    PermissionMode::Auto => "A reviewer model runs or blocks edits and commands",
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
    /// This machine's sessions, the folder on screen's first, then each other node's.
    pub(super) fn sessions_menu(&self, directory: Directory) -> Menu {
        let mut items = Vec::new();
        for node in directory.nodes {
            let DirectoryNode {
                key,
                this,
                online,
                info,
                ..
            } = node;
            let mut sessions = info.sessions;
            let here = &self.here;
            sessions.sort_by_key(|s| (s.working_dir != *here, std::cmp::Reverse(s.created_at)));
            let target = (!this).then(|| (key.clone(), info.name.clone()));
            let on_screen = self.on.as_ref() == target.as_ref().map(|(key, _)| key);
            for s in sessions {
                let title = s.title.clone().unwrap_or_else(|| "untitled".into());
                let detail = match (this, online) {
                    (true, _) => s.working_dir.clone(),
                    (false, true) => format!("{}: {}", info.name, s.working_dir),
                    (false, false) => format!("{} (offline): {}", info.name, s.working_dir),
                };
                let session = Box::new(s);
                let action = match on_screen {
                    true => Action::Open(session),
                    false => Action::OpenNode {
                        target: target.clone(),
                        session: Some(session),
                    },
                };
                items.push(Item::new(title, action).detail(detail));
            }
        }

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

/// The admin key at `path`, made the first time. One already there is opened, never
/// replaced: a network may already rely on it if an earlier attempt's answer was lost.
fn admin_key(path: &Path, passphrase: &Secret) -> anyhow::Result<SoftwareKey> {
    if path.exists() {
        return SoftwareKey::open(path, passphrase.expose())
            .with_context(|| format!("opening the admin key already at {}", path.display()));
    }
    let key = SoftwareKey::generate();
    key.save(path, passphrase.expose())
        .with_context(|| format!("writing {}", path.display()))?;

    Ok(key)
}

/// Provider setup's first step: which kind of provider.
fn login_menu() -> Menu {
    let items = ProviderType::ALL
        .iter()
        .map(|t| Item::new(t.as_str(), Action::LoginForm(*t)))
        .collect();

    Menu::new(items).title("Add a provider")
}

/// Sends a message or runs a `!` command in a session.
async fn send(client: &Client, session: SessionId, input: Input) -> anyhow::Result<()> {
    match input {
        Input::Message {
            text,
            attachments,
            mode,
        } => {
            let send = InputSend {
                session,
                text,
                attachments,
                mode,
            };
            client.call(send).await?;
        }
        Input::Shell(command) => {
            client.call(ShellRun { session, command }).await?;
        }
    }

    Ok(())
}

/// Opens `text` in the person's editor (`$VISUAL`, `$EDITOR`, else Notepad or vi) with the
/// TUI suspended, and returns what they saved.
fn edit(text: &str) -> anyhow::Result<String> {
    let path = std::env::temp_dir().join(format!("hame-message-{}.md", std::process::id()));
    std::fs::write(&path, text)?;
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| if cfg!(windows) { "notepad" } else { "vi" }.into());
    let mut words = editor.split_whitespace();
    let program = words.next().context("the editor is empty")?;

    ratatui::restore();
    let status = std::process::Command::new(program)
        .args(words)
        .arg(&path)
        .status();
    ratatui::init();
    let _ = execute!(std::io::stdout(), EnableBracketedPaste, EnableMouseCapture);
    let status = status.with_context(|| format!("running {program}"))?;
    anyhow::ensure!(status.success(), "{program} exited with {status}");
    let edited = std::fs::read_to_string(&path)?;
    let _ = std::fs::remove_file(&path);

    Ok(edited)
}

/// The clipboard's image as PNG.
fn clipboard_png() -> anyhow::Result<Vec<u8>> {
    let image = arboard::Clipboard::new()?
        .get_image()
        .map_err(|_| anyhow::anyhow!("No image on the clipboard"))?;
    let (width, height) = (image.width as u32, image.height as u32);
    let rgba = image::RgbaImage::from_raw(width, height, image.bytes.into_owned())
        .context("the clipboard's image is malformed")?;
    let mut png = Vec::new();
    rgba.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;

    Ok(png)
}
