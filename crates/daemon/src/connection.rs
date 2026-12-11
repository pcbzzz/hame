//! One client connection: check who it is, then serve the control service over it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use hame_identity::DeviceKey;
use hame_identity::{Link, from_text};
use hame_platform::socket::PeerCheck;
use hame_proto::control::blob::{Blob, BlobGet, BlobPut};
use hame_proto::control::config::{
    ConfigResolve, ConfigSubscribe, ProjectAdd, ProjectList, ProjectRemove, Projects, Resolution,
    WorkspaceAdd, WorkspaceList, WorkspaceRemove, Workspaces,
};
use hame_proto::control::device::{
    DeviceRevoke, DeviceStatus, NetworkCreate, NetworkJoin, PairApprove, PairInvite,
};
use hame_proto::control::directory::DirectoryList;
use hame_proto::control::files::{FileMatches, FilesPicked, FilesSearch};
use hame_proto::control::provider::{
    Models, ProviderAdd, ProviderList, ProviderModels, ProviderRemove, Providers,
};
use hame_proto::control::session::{
    History, InputCancel, InputEdit, InputSend, InputSent, InputSetMode, PermissionAnswer,
    QuestionAnswer, SessionArchive, SessionCompact, SessionCreate, SessionEvent, SessionHistory,
    SessionId, SessionInfo, SessionInterrupt, SessionList, SessionRename, SessionSetDir,
    SessionSetMode, SessionSetModel, SessionSubscribe, SessionTasks, SessionUnarchive, Sessions,
    ShellRun, ShellRunning, SubscriptionItem, Tasks,
};
use hame_proto::control::sync::{ProjectReceive, ProjectSend};
use hame_proto::control::{Control, DaemonRestart, DaemonShutdown, DaemonStatus, Status};
use hame_proto::conversation::Attachment;
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_proto::rpc::server::{Handler, Incoming, Items};
use hame_proto::rpc::{Done, Method};
use hame_store::{Item, StoreError};
use interprocess::local_socket::tokio::Stream;
use tracing::warn;

use crate::Shared;
use crate::agent::Sent;
use crate::files::Hold;
use crate::images::{self, ImageError};

/// How long the shutdown answer gets to reach the client before the daemon starts exiting.
const SHUTDOWN_ANSWER_TIMEOUT: Duration = Duration::from_secs(2);

/// Serves one client, once the socket says it's this daemon's own user.
pub(crate) async fn serve(stream: Stream, shared: Arc<Shared>) {
    if !stream.peer_is_own_user() {
        return;
    }

    Arc::new(ControlHandler {
        shared,
        local: true,
        peer: None,
    })
    .serve(stream)
    .await;
}

/// Serves one of the user's other devices, already checked against the device list.
pub(crate) async fn serve_remote<T>(stream: T, shared: Arc<Shared>, peer: DeviceKey)
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    Arc::new(ControlHandler {
        shared,
        local: false,
        peer: Some(peer),
    })
    .serve(stream)
    .await;
}

/// Answers one client's control calls.
struct ControlHandler {
    shared: Arc<Shared>,
    /// Whether the client connected through the local socket. Secrets may only be
    /// handled for local clients.
    local: bool,
    /// The device on the other end of a remote connection.
    peer: Option<DeviceKey>,
}

impl Handler for ControlHandler {
    type Service = Control;

    async fn handle(&self, call: Incoming) {
        if *self.shared.shutdown.borrow() {
            let error = ErrorBody::new(ErrorCode::ShuttingDown, "daemon is shutting down");
            return call.fail(error).await;
        }
        let shared = &self.shared;
        let store = &shared.store;
        let protocol_version = call.protocol_version();

        match call.method() {
            DaemonStatus::NAME => {
                call.run(async |_: DaemonStatus| {
                    Ok(Status {
                        daemon_version: hame_proto::VERSION.to_string(),
                        protocol_version,
                        pid: std::process::id(),
                        uptime_secs: shared.started.elapsed().as_secs(),
                    })
                })
                .await;
            }
            DaemonShutdown::NAME => {
                let answered = call.run(async |_: DaemonShutdown| Ok(Done {}));
                let _ = tokio::time::timeout(SHUTDOWN_ANSWER_TIMEOUT, answered).await;
                let _ = shared.shutdown.send(true);
            }
            DaemonRestart::NAME => {
                // A failed list still stops the daemon: the next one then interrupts the
                // paused turns, as after a shutdown.
                let paused = shared.agents.pause().await;
                let answered = call.run(async |_: DaemonRestart| {
                    paused.map(|()| Done {}).map_err(|e| {
                        ErrorBody::new(
                            ErrorCode::Internal,
                            format!("listing the paused sessions: {e}"),
                        )
                    })
                });
                let _ = tokio::time::timeout(SHUTDOWN_ANSWER_TIMEOUT, answered).await;
                let _ = shared.shutdown.send(true);
            }
            SessionCreate::NAME => call.run(async |p| self.create_session(p).await).await,
            BlobGet::NAME => call.run(async |p| self.blob(p).await).await,
            BlobPut::NAME => call.run(async |p| self.put_blob(p).await).await,
            DeviceStatus::NAME => {
                call.run(async |_: DeviceStatus| Ok(shared.devices.status().await))
                    .await;
            }
            NetworkCreate::NAME => {
                call.run(async |p: NetworkCreate| {
                    self.local_only()?;
                    let created = shared
                        .devices
                        .create(decode(&p.genesis, "operation")?)
                        .await?;
                    shared.mesh.join(shared).await;
                    Ok(created)
                })
                .await;
            }
            PairInvite::NAME => {
                call.run_stream(async |_: PairInvite, mut items| {
                    self.local_only()?;
                    shared.pairing.invite(&mut items).await
                })
                .await;
            }
            ProjectSend::NAME => {
                call.run(async |p: ProjectSend| {
                    self.local_only()?;
                    shared.project_sync.send(&p.project, &p.to).await
                })
                .await;
            }
            ProjectReceive::NAME => {
                call.run(async |p: ProjectReceive| {
                    let Some(from) = self.peer else {
                        return Err(ErrorBody::new(
                            ErrorCode::Forbidden,
                            "only another of your nodes offers a sync",
                        ));
                    };
                    shared.project_sync.receive(from, p).await
                })
                .await;
            }
            DirectoryList::NAME => {
                call.run(async |_: DirectoryList| shared.directory.list().await)
                    .await;
            }
            DeviceRevoke::NAME => {
                call.run(async |p: DeviceRevoke| {
                    self.local_only()?;
                    let op: hame_identity::Signed = decode(&p.operation, "operation")?;
                    shared.devices.revoke(op.clone()).await?;
                    shared.mesh.broadcast(&op).await;
                    Ok(Done {})
                })
                .await;
            }
            PairApprove::NAME => {
                call.run(async |p: PairApprove| {
                    self.local_only()?;
                    let op: hame_identity::Signed = decode(&p.operation, "operation")?;
                    shared.pairing.approve(&p.id, op.clone()).await?;
                    shared.mesh.broadcast(&op).await;
                    Ok(Done {})
                })
                .await;
            }
            NetworkJoin::NAME => {
                call.run_stream(async |p: NetworkJoin, mut items| {
                    self.local_only()?;
                    let link: Link = p.link.parse().map_err(|e: hame_identity::BadLink| {
                        ErrorBody::new(ErrorCode::InvalidParams, e.to_string())
                    })?;
                    let admin = p.admin.map(|a| decode(&a, "admin key")).transpose()?;
                    let joined = shared.pairing.join(link, p.name, admin, &mut items).await?;
                    shared.mesh.join(shared).await;
                    Ok(joined)
                })
                .await;
            }
            FilesSearch::NAME => call.run(async |p| self.search_files(p).await).await,
            FilesPicked::NAME => {
                call.run(async |p: FilesPicked| {
                    let path = std::path::Path::new(&p.dir).join(&p.path);
                    let files = Arc::clone(&shared.files);
                    tokio::task::spawn_blocking(move || files.used(&path))
                        .await
                        .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?;
                    Ok(Done {})
                })
                .await;
            }
            SessionList::NAME => {
                call.run(async |p: SessionList| {
                    let sessions = store
                        .read(move |r| r.sessions().list(p.include_archived))
                        .await?;
                    Ok(Sessions { sessions })
                })
                .await;
            }
            SessionSetModel::NAME => {
                call.run(async |p: SessionSetModel| self.set_model(p).await)
                    .await;
            }
            SessionSetMode::NAME => {
                call.run(async |p: SessionSetMode| {
                    let id = p.session;
                    Ok(store
                        .write(move |w| {
                            let session = w.sessions().get(id)?.ok_or(StoreError::NotFound(id))?;
                            let event = SessionEvent::SettingsChanged {
                                model: session.model,
                                reasoning: session.reasoning,
                                mode: p.mode,
                            };
                            w.sessions().append(id, event)
                        })
                        .await?
                        .session)
                })
                .await;
            }
            SessionSetDir::NAME => {
                call.run(async |p: SessionSetDir| self.set_dir(p).await)
                    .await;
            }
            SessionRename::NAME => {
                call.run(async |p: SessionRename| {
                    let event = SessionEvent::Renamed { title: p.title };
                    Ok(store
                        .write(move |w| w.sessions().append(p.session, event))
                        .await?
                        .session)
                })
                .await;
            }
            SessionArchive::NAME => {
                call.run(async |p: SessionArchive| {
                    Ok(store
                        .write(move |w| w.sessions().append(p.session, SessionEvent::Archived))
                        .await?
                        .session)
                })
                .await;
            }
            SessionUnarchive::NAME => {
                call.run(async |p: SessionUnarchive| {
                    Ok(store
                        .write(move |w| w.sessions().append(p.session, SessionEvent::Unarchived))
                        .await?
                        .session)
                })
                .await;
            }
            SessionSubscribe::NAME => {
                call.run_stream(async |p, items| self.subscribe(p, items).await)
                    .await;
            }
            SessionHistory::NAME => {
                call.run(async |p: SessionHistory| {
                    let events = store.history(p.session, p.before_seq, p.until_seq).await?;
                    Ok(History { events })
                })
                .await;
            }
            SessionTasks::NAME => {
                call.run(async |p: SessionTasks| {
                    let tasks = store
                        .read(move |r| {
                            r.sessions()
                                .get(p.session)?
                                .ok_or(StoreError::NotFound(p.session))?;
                            r.tasks().list(p.session)
                        })
                        .await?;
                    Ok(Tasks { tasks })
                })
                .await;
            }
            ShellRun::NAME => {
                call.run(async |p: ShellRun| {
                    let id = shared.commands.run_for_user(p.session, p.command).await?;
                    Ok(ShellRunning { id })
                })
                .await;
            }
            SessionCompact::NAME => {
                call.run(async |p: SessionCompact| {
                    let id = shared.agents.compact(p.session).await?;
                    Ok(InputSent { id })
                })
                .await;
            }
            SessionInterrupt::NAME => {
                call.run(async |p: SessionInterrupt| {
                    store
                        .read(move |r| r.sessions().get(p.session))
                        .await?
                        .ok_or(StoreError::NotFound(p.session))?;
                    shared.agents.interrupt(p.session);
                    shared.commands.interrupt_user(p.session);
                    Ok(Done {})
                })
                .await;
            }
            InputSend::NAME => {
                call.run(async |p: InputSend| {
                    // An attachment stored but not yet sent is swept when the daemon restarts.
                    if let Some(gone) = p
                        .attachments
                        .iter()
                        .find(|a| !shared.blobs.contains(&a.hash))
                    {
                        return Err(ErrorBody::new(
                            ErrorCode::InvalidParams,
                            format!("attachment {} is no longer stored; add it again", gone.hash),
                        ));
                    }
                    let id = shared
                        .agents
                        .send(p.session, p.text, p.attachments, p.mode)
                        .await?;
                    Ok(InputSent { id })
                })
                .await;
            }
            InputEdit::NAME => {
                call.run(async |p: InputEdit| {
                    let event = SessionEvent::InputEdited {
                        id: p.id,
                        text: p.text,
                    };
                    store
                        .write(move |w| w.sessions().append(p.session, event))
                        .await?;
                    Ok(Done {})
                })
                .await;
            }
            InputSetMode::NAME => {
                call.run(async |p: InputSetMode| {
                    let event = SessionEvent::InputModeChanged {
                        id: p.id,
                        mode: p.mode,
                    };
                    store
                        .write(move |w| w.sessions().append(p.session, event))
                        .await?;
                    Ok(Done {})
                })
                .await;
            }
            InputCancel::NAME => {
                call.run(async |p: InputCancel| {
                    let event = SessionEvent::InputCancelled { id: p.id };
                    store
                        .write(move |w| w.sessions().append(p.session, event))
                        .await?;
                    Ok(Done {})
                })
                .await;
            }
            PermissionAnswer::NAME => {
                call.run(async |p: PermissionAnswer| {
                    shared.agents.answer(p.session, p.id, p.answer)?;
                    Ok(Done {})
                })
                .await;
            }
            QuestionAnswer::NAME => {
                call.run(async |p: QuestionAnswer| {
                    shared.agents.reply(p.session, p.id, p.reply)?;
                    Ok(Done {})
                })
                .await;
            }
            ConfigResolve::NAME => {
                call.run(async |p: ConfigResolve| Ok(shared.config.resolve(&p.path).await?.0))
                    .await;
            }
            ConfigSubscribe::NAME => {
                call.run_stream(async |p, items| self.subscribe_config(p, items).await)
                    .await;
            }
            ProjectAdd::NAME => {
                call.run(async |p: ProjectAdd| shared.config.add_project(&p.path).await)
                    .await;
            }
            ProjectRemove::NAME => {
                call.run(async |p: ProjectRemove| shared.config.remove_project(&p.path).await)
                    .await;
            }
            ProjectList::NAME => {
                call.run(async |_: ProjectList| {
                    let projects = shared.config.list_projects().await?;
                    Ok(Projects { projects })
                })
                .await;
            }
            WorkspaceAdd::NAME => {
                call.run(async |p: WorkspaceAdd| {
                    let workspaces = shared.config.add_workspace(&p.path).await?;
                    Ok(Workspaces { workspaces })
                })
                .await;
            }
            WorkspaceRemove::NAME => {
                call.run(async |p: WorkspaceRemove| {
                    let workspaces = shared.config.remove_workspace(&p.path).await?;
                    Ok(Workspaces { workspaces })
                })
                .await;
            }
            WorkspaceList::NAME => {
                call.run(async |_: WorkspaceList| {
                    let workspaces = shared.config.list_workspaces();
                    Ok(Workspaces { workspaces })
                })
                .await;
            }
            ProviderAdd::NAME => {
                call.run(async |p: ProviderAdd| {
                    self.local_only()?;
                    shared.providers.add(p).await
                })
                .await;
            }
            ProviderModels::NAME => {
                call.run(async |_: ProviderModels| {
                    let providers = shared.providers.all_models().await?;
                    Ok(Models { providers })
                })
                .await;
            }
            ProviderList::NAME => {
                call.run(async |_: ProviderList| {
                    let providers = shared.providers.list().await?;
                    Ok(Providers { providers })
                })
                .await;
            }
            ProviderRemove::NAME => {
                call.run(async |p: ProviderRemove| {
                    self.local_only()?;
                    shared.providers.remove(p.name).await
                })
                .await;
            }
            _ => call.unknown().await,
        }
    }
}

impl ControlHandler {
    /// Creates a session, which only runs in a project you've added (D57).
    async fn create_session(&self, params: SessionCreate) -> Result<SessionInfo, ErrorBody> {
        let (location, canonical) = self.shared.config.locate(&params.working_dir).await?;
        if location.project.is_none() {
            let candidate = location
                .untrusted
                .map(|p| p.display().to_string())
                .unwrap_or(params.working_dir);
            return Err(ErrorBody::new(
                ErrorCode::NotTrusted,
                format!("{candidate} isn't a project you've added; add it to trust it"),
            ));
        }
        let created = self
            .shared
            .store
            .write(move |w| {
                w.sessions()
                    .create(params.title, canonical.display().to_string())
            })
            .await?;

        Ok(created.session)
    }

    /// Sets the session's own model, after checking its provider has been added.
    async fn set_model(&self, params: SessionSetModel) -> Result<SessionInfo, ErrorBody> {
        if let Some(model) = &params.model {
            let invalid = |message: String| ErrorBody::new(ErrorCode::InvalidParams, message);
            let (provider, _) = model.split_once('/').ok_or_else(|| {
                invalid(format!(
                    "model `{model}` should be written as provider/model"
                ))
            })?;
            let providers = self.shared.providers.list().await?;
            if !providers.iter().any(|p| p.name == provider) {
                return Err(invalid(format!("there's no provider named `{provider}`")));
            }
        }
        let id = params.session;
        let written = self
            .shared
            .store
            .write(move |w| {
                let session = w.sessions().get(id)?.ok_or(StoreError::NotFound(id))?;
                let event = SessionEvent::SettingsChanged {
                    model: params.model,
                    reasoning: params.reasoning,
                    mode: session.mode,
                };
                w.sessions().append(id, event)
            })
            .await?;

        Ok(written.session)
    }

    /// Moves the session's current folder: `dir` is taken from the current folder and must
    /// stay inside the session's project.
    async fn set_dir(&self, params: SessionSetDir) -> Result<SessionInfo, ErrorBody> {
        let id = params.session;
        let session = self
            .shared
            .store
            .read(move |r| r.sessions().get(id))
            .await?
            .ok_or(StoreError::NotFound(id))?;
        let target = std::path::Path::new(&session.current_dir).join(&params.dir);
        let (target, dir) = self
            .shared
            .config
            .locate(&target.display().to_string())
            .await?;
        let (home, _) = self.shared.config.locate(&session.working_dir).await?;
        if target.project.is_none() || target.project != home.project {
            return Err(ErrorBody::new(
                ErrorCode::InvalidParams,
                format!("{} is outside the session's project", dir.display()),
            ));
        }
        let event = SessionEvent::CurrentDirChanged {
            dir: dir.display().to_string(),
        };

        Ok(self
            .shared
            .store
            .write(move |w| w.sessions().append(id, event))
            .await?
            .session)
    }

    /// Refuses secrets and device list changes from remote clients.
    fn local_only(&self) -> Result<(), ErrorBody> {
        if self.local {
            return Ok(());
        }

        Err(ErrorBody::new(
            ErrorCode::Forbidden,
            "only a client on this machine can do this",
        ))
    }

    /// Streams the settings for a folder: the current resolution, then a fresh one whenever
    /// the config that applies there changes, until cancelled.
    async fn subscribe_config(
        &self,
        params: ConfigSubscribe,
        mut items: Items<Resolution>,
    ) -> Result<Done, ErrorBody> {
        let mut subscription = self.shared.config.subscribe(&params.path).await?;
        let mut next = Some(subscription.initial.clone());
        loop {
            let resolution = match next.take() {
                Some(resolution) => resolution,
                None => tokio::select! {
                    error = items.cancelled() => return Err(error),
                    update = subscription.updates.recv() => match update {
                        Some(resolution) => resolution,
                        None => return Ok(Done {}),
                    },
                },
            };
            if !items.send(&resolution).await {
                return Ok(Done {});
            }
        }
    }

    /// Keeps the picker of the session's project. A project fff won't index (a home
    /// folder) has none, and its searches fail with the reason.
    async fn hold_picker(&self, session: SessionId) -> Option<Hold> {
        let info = self
            .shared
            .store
            .read(move |r| r.sessions().get(session))
            .await
            .ok()??;
        let root = self
            .shared
            .config
            .search_root(&info.working_dir)
            .await
            .ok()?;

        self.shared
            .files
            .hold(root)
            .inspect_err(
                |e| warn!(%session, error = %e, "no file picker for the session's project"),
            )
            .ok()
    }

    async fn search_files(&self, params: FilesSearch) -> Result<FileMatches, ErrorBody> {
        let root = self.shared.config.search_root(&params.dir).await?;
        let (files, dir) = (Arc::clone(&self.shared.files), PathBuf::from(&params.dir));

        tokio::task::spawn_blocking(move || {
            files.search(&root, &dir, &params.query, params.limit as usize)
        })
        .await
        .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?
        .map_err(|e| ErrorBody::new(ErrorCode::InvalidParams, e))
    }

    async fn put_blob(&self, params: BlobPut) -> Result<Attachment, ErrorBody> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&params.data)
            .map_err(|e| ErrorBody::new(ErrorCode::InvalidParams, format!("not base64: {e}")))?;
        let blobs = self.shared.blobs.clone();

        tokio::task::spawn_blocking(move || images::store(&blobs, bytes))
            .await
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?
            .map_err(|e| match e {
                ImageError::Store(_) => ErrorBody::new(ErrorCode::Internal, e.to_string()),
                _ => ErrorBody::new(ErrorCode::InvalidParams, e.to_string()),
            })
    }

    /// An attachment's content, for a client showing it.
    async fn blob(&self, params: BlobGet) -> Result<Blob, ErrorBody> {
        let blobs = self.shared.blobs.clone();
        let hash = params.hash.clone();
        let bytes = tokio::task::spawn_blocking(move || blobs.get(&hash))
            .await
            .map_err(|e| ErrorBody::new(ErrorCode::Internal, e.to_string()))?
            .map_err(|e| {
                ErrorBody::new(ErrorCode::Internal, format!("reading the attachment: {e}"))
            })?
            .ok_or_else(|| {
                ErrorBody::new(
                    ErrorCode::NotFound,
                    format!("no attachment {}", params.hash),
                )
            })?;

        Ok(Blob {
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        })
    }

    /// Streams a session: the newest page of stored events, `CaughtUp`, a snapshot of any
    /// response still streaming, then stored events and live output as they happen.
    async fn subscribe(
        &self,
        params: SessionSubscribe,
        mut items: Items<SubscriptionItem>,
    ) -> Result<Done, ErrorBody> {
        // Live output first, so nothing streamed while history is read is missed.
        let live = self.shared.agents.live(params.session);
        let mut live_rx = live.subscribe();
        let mut subscription = self
            .shared
            .store
            .subscribe(params.session, params.after_seq)
            .await?;
        // The project's picker stays, and keeps watching, while a client follows a session.
        let _picker = self.hold_picker(params.session).await;
        let (mut caught_up, mut sent) = (false, Sent::default());
        loop {
            let item = tokio::select! {
                error = items.cancelled() => return Err(error),
                item = subscription.next() => match item? {
                    Some(Item::Head { from, gap }) => SubscriptionItem::Head { from_seq: from, gap },
                    Some(Item::Event(record)) => SubscriptionItem::Event {
                        record: Box::new((*record).clone()),
                    },
                    Some(Item::CaughtUp(seq)) => {
                        caught_up = true;
                        if !items.send(&SubscriptionItem::CaughtUp { seq }).await {
                            return Ok(Done {});
                        }
                        match live.snapshot() {
                            Some(snapshot) => snapshot,
                            None => continue,
                        }
                    }
                    None => return Ok(Done {}),
                },
                live_item = live_rx.recv(), if caught_up => match live_item {
                    Ok(item) => item,
                    // Fell behind: a fresh snapshot replaces the missed deltas.
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => match live.snapshot() {
                        Some(snapshot) => snapshot,
                        None => continue,
                    },
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => continue,
                },
            };
            if !sent.admit(&item) {
                continue;
            }
            // False when the connection is closing; nobody is left to answer.
            if !items.send(&item).await {
                return Ok(Done {});
            }
        }
    }
}

/// An identity value a client sent as text.
fn decode<T: serde::de::DeserializeOwned>(text: &str, what: &'static str) -> Result<T, ErrorBody> {
    from_text(text, what).map_err(|e| ErrorBody::new(ErrorCode::InvalidParams, e.to_string()))
}
