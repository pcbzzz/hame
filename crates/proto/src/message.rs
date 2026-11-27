//! Messages exchanged after the handshake.
//!
//! On the wire, requests carry a method name and JSON params, so a daemon can answer
//! "unknown method" for calls it doesn't know without failing to decode the frame. In
//! code, calls are the typed [`Call`] enum.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::config::{ProjectInfo, Resolution, WorkspaceInfo};
use crate::credential::{CredentialId, CredentialInfo, Secret};
use crate::session::{InputId, InputMode, PermissionAnswer, PromptId, Seq, SessionId, SessionInfo};

/// A message from client to daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientMessage {
    Request(Request),
    /// Stop a request that's still running (typically a stream). The daemon ends it with a
    /// `cancelled` error response.
    Cancel {
        id: RequestId,
    },
}

/// A message from daemon to client.
///
/// Every request ends with exactly one [`Response`]. A request that opens a stream sends
/// any number of [`StreamItem`]s with the same id before that response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerMessage {
    Response(Response),
    StreamItem(StreamItem),
    /// A message kind from a newer daemon that this client doesn't know.
    #[serde(other)]
    Unknown,
}

pub type RequestId = u64;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamItem {
    pub id: RequestId,
    pub item: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: RequestId,
    pub method: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: RequestId,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Result(Value),
    Error(ErrorBody),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    UnknownMethod,
    InvalidParams,
    NotFound,
    Cancelled,
    /// Not allowed from this connection (e.g. credential calls from a remote client).
    Forbidden,
    /// A provider rejected a credential.
    CredentialRejected,
    /// The folder isn't in a trusted project; add the project first.
    NotTrusted,
    /// Something the daemon needed (e.g. a provider's API) couldn't be reached.
    Unavailable,
    ShuttingDown,
    Internal,
    /// An error code from a newer daemon that this client doesn't know.
    #[serde(other)]
    Unknown,
}

impl ErrorBody {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Every call the daemon understands, with typed params.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    /// `daemon.status`: version, pid and uptime.
    DaemonStatus,
    /// `daemon.shutdown`: stop the daemon after replying.
    DaemonShutdown,
    /// `session.create`
    SessionCreate(SessionCreateParams),
    /// `session.list`
    SessionList(SessionListParams),
    /// `session.rename`
    SessionRename(SessionRenameParams),
    /// `session.archive`
    SessionArchive(SessionRef),
    /// `session.unarchive`
    SessionUnarchive(SessionRef),
    /// `credential.add` (local clients only)
    CredentialAdd(CredentialAddParams),
    /// `credential.list`
    CredentialList,
    /// `credential.remove`
    CredentialRemove(CredentialRef),
    /// `credential.set_default`
    CredentialSetDefault(CredentialRef),
    /// `config.resolve`: the settings that apply in a folder.
    ConfigResolve(FolderRef),
    /// `config.subscribe`: a stream of [`Resolution`]s, a fresh one whenever config changes.
    ConfigSubscribe(FolderRef),
    /// `project.add`: add (and so trust) a project folder.
    ProjectAdd(FolderRef),
    /// `project.remove`: stop trusting a project.
    ProjectRemove(FolderRef),
    /// `project.list`
    ProjectList,
    /// `workspace.add`: register a workspace in the global config.
    WorkspaceAdd(FolderRef),
    /// `workspace.remove`
    WorkspaceRemove(FolderRef),
    /// `workspace.list`
    WorkspaceList,
    /// `session.subscribe`: a stream of [`SubscriptionItem`](crate::session::SubscriptionItem)s.
    SessionSubscribe(SessionSubscribeParams),
    /// `session.interrupt`: stop the running turn (stream and tools); the inbox is kept.
    SessionInterrupt(SessionRef),
    /// `input.send`: add a message to a session's inbox (or deliver it now).
    InputSend(InputSendParams),
    /// `input.edit`: change a waiting message's text.
    InputEdit(InputEditParams),
    /// `input.set_mode`: switch a waiting message between queue and steer.
    InputSetMode(InputSetModeParams),
    /// `input.cancel`: remove a waiting message.
    InputCancel(InputRef),
    /// `permission.answer`: allow or decline a tool call waiting for approval.
    PermissionAnswer(PermissionAnswerParams),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionAnswerParams {
    pub session: SessionId,
    pub id: PromptId,
    pub answer: PermissionAnswer,
}

/// How a sent message is delivered (docs/architecture/agent-loop.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendMode {
    /// After the agent fully stops, as a new turn.
    Queue,
    /// At the next safe point inside the current turn.
    Steer,
    /// Interrupt the running turn and deliver it immediately.
    Now,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSendParams {
    pub session: SessionId,
    pub text: String,
    pub mode: SendMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputEditParams {
    pub session: SessionId,
    pub id: InputId,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSetModeParams {
    pub session: SessionId,
    pub id: InputId,
    pub mode: InputMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputRef {
    pub session: SessionId,
    pub id: InputId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreateParams {
    #[serde(default)]
    pub title: Option<String>,
    /// The folder the session works in. It must be in a project you've added.
    pub working_dir: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionListParams {
    #[serde(default)]
    pub include_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRenameParams {
    pub session: SessionId,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub session: SessionId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSubscribeParams {
    pub session: SessionId,
    /// Send events after this `seq`; 0 means from the start.
    #[serde(default)]
    pub after_seq: Seq,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialAddParams {
    /// e.g. `anthropic`.
    pub provider: String,
    #[serde(default)]
    pub label: Option<String>,
    pub secret: Secret,
    /// Check the credential with the provider before storing it.
    #[serde(default = "default_true")]
    pub verify: bool,
}

fn default_true() -> bool {
    true
}

/// A folder, for config, project and workspace calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderRef {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRef {
    pub id: CredentialId,
}

impl Call {
    pub const DAEMON_STATUS: &str = "daemon.status";
    pub const DAEMON_SHUTDOWN: &str = "daemon.shutdown";
    pub const SESSION_CREATE: &str = "session.create";
    pub const SESSION_LIST: &str = "session.list";
    pub const SESSION_RENAME: &str = "session.rename";
    pub const SESSION_ARCHIVE: &str = "session.archive";
    pub const SESSION_UNARCHIVE: &str = "session.unarchive";
    pub const SESSION_SUBSCRIBE: &str = "session.subscribe";
    pub const CONFIG_RESOLVE: &str = "config.resolve";
    pub const CONFIG_SUBSCRIBE: &str = "config.subscribe";
    pub const PROJECT_ADD: &str = "project.add";
    pub const PROJECT_REMOVE: &str = "project.remove";
    pub const PROJECT_LIST: &str = "project.list";
    pub const WORKSPACE_ADD: &str = "workspace.add";
    pub const WORKSPACE_REMOVE: &str = "workspace.remove";
    pub const WORKSPACE_LIST: &str = "workspace.list";
    pub const CREDENTIAL_ADD: &str = "credential.add";
    pub const CREDENTIAL_LIST: &str = "credential.list";
    pub const CREDENTIAL_REMOVE: &str = "credential.remove";
    pub const CREDENTIAL_SET_DEFAULT: &str = "credential.set_default";
    pub const SESSION_INTERRUPT: &str = "session.interrupt";
    pub const INPUT_SEND: &str = "input.send";
    pub const INPUT_EDIT: &str = "input.edit";
    pub const INPUT_SET_MODE: &str = "input.set_mode";
    pub const INPUT_CANCEL: &str = "input.cancel";
    pub const PERMISSION_ANSWER: &str = "permission.answer";

    pub fn method(&self) -> &'static str {
        match self {
            Call::DaemonStatus => Self::DAEMON_STATUS,
            Call::DaemonShutdown => Self::DAEMON_SHUTDOWN,
            Call::SessionCreate(_) => Self::SESSION_CREATE,
            Call::SessionList(_) => Self::SESSION_LIST,
            Call::SessionRename(_) => Self::SESSION_RENAME,
            Call::SessionArchive(_) => Self::SESSION_ARCHIVE,
            Call::SessionUnarchive(_) => Self::SESSION_UNARCHIVE,
            Call::SessionSubscribe(_) => Self::SESSION_SUBSCRIBE,
            Call::ConfigResolve(_) => Self::CONFIG_RESOLVE,
            Call::ConfigSubscribe(_) => Self::CONFIG_SUBSCRIBE,
            Call::ProjectAdd(_) => Self::PROJECT_ADD,
            Call::ProjectRemove(_) => Self::PROJECT_REMOVE,
            Call::ProjectList => Self::PROJECT_LIST,
            Call::WorkspaceAdd(_) => Self::WORKSPACE_ADD,
            Call::WorkspaceRemove(_) => Self::WORKSPACE_REMOVE,
            Call::WorkspaceList => Self::WORKSPACE_LIST,
            Call::CredentialAdd(_) => Self::CREDENTIAL_ADD,
            Call::CredentialList => Self::CREDENTIAL_LIST,
            Call::CredentialRemove(_) => Self::CREDENTIAL_REMOVE,
            Call::CredentialSetDefault(_) => Self::CREDENTIAL_SET_DEFAULT,
            Call::SessionInterrupt(_) => Self::SESSION_INTERRUPT,
            Call::InputSend(_) => Self::INPUT_SEND,
            Call::InputEdit(_) => Self::INPUT_EDIT,
            Call::InputSetMode(_) => Self::INPUT_SET_MODE,
            Call::InputCancel(_) => Self::INPUT_CANCEL,
            Call::PermissionAnswer(_) => Self::PERMISSION_ANSWER,
        }
    }

    pub fn params(&self) -> Value {
        let value = match self {
            Call::DaemonStatus
            | Call::DaemonShutdown
            | Call::CredentialList
            | Call::ProjectList
            | Call::WorkspaceList => return Value::Null,
            Call::ConfigResolve(p)
            | Call::ConfigSubscribe(p)
            | Call::ProjectAdd(p)
            | Call::ProjectRemove(p)
            | Call::WorkspaceAdd(p)
            | Call::WorkspaceRemove(p) => serde_json::to_value(p),
            Call::SessionCreate(p) => serde_json::to_value(p),
            Call::SessionList(p) => serde_json::to_value(p),
            Call::SessionRename(p) => serde_json::to_value(p),
            Call::SessionArchive(p) | Call::SessionUnarchive(p) | Call::SessionInterrupt(p) => {
                serde_json::to_value(p)
            }
            Call::InputSend(p) => serde_json::to_value(p),
            Call::InputEdit(p) => serde_json::to_value(p),
            Call::InputSetMode(p) => serde_json::to_value(p),
            Call::InputCancel(p) => serde_json::to_value(p),
            Call::PermissionAnswer(p) => serde_json::to_value(p),
            Call::SessionSubscribe(p) => serde_json::to_value(p),
            Call::CredentialAdd(p) => serde_json::to_value(p),
            Call::CredentialRemove(p) | Call::CredentialSetDefault(p) => serde_json::to_value(p),
        };
        value.expect("params serialize to JSON")
    }

    pub fn into_request(self, id: RequestId) -> Request {
        Request {
            id,
            method: self.method().to_string(),
            params: self.params(),
        }
    }

    /// Parses a wire request into a typed call.
    pub fn from_request(request: &Request) -> Result<Call, ErrorBody> {
        fn params<T: DeserializeOwned>(request: &Request) -> Result<T, ErrorBody> {
            let value = match &request.params {
                Value::Null => Value::Object(serde_json::Map::new()),
                other => other.clone(),
            };
            serde_json::from_value(value).map_err(|e| {
                ErrorBody::new(
                    ErrorCode::InvalidParams,
                    format!("invalid params for `{}`: {e}", request.method),
                )
            })
        }
        Ok(match request.method.as_str() {
            Self::DAEMON_STATUS => Call::DaemonStatus,
            Self::DAEMON_SHUTDOWN => Call::DaemonShutdown,
            Self::SESSION_CREATE => Call::SessionCreate(params(request)?),
            Self::SESSION_LIST => Call::SessionList(params(request)?),
            Self::SESSION_RENAME => Call::SessionRename(params(request)?),
            Self::SESSION_ARCHIVE => Call::SessionArchive(params(request)?),
            Self::SESSION_UNARCHIVE => Call::SessionUnarchive(params(request)?),
            Self::SESSION_SUBSCRIBE => Call::SessionSubscribe(params(request)?),
            Self::CONFIG_RESOLVE => Call::ConfigResolve(params(request)?),
            Self::CONFIG_SUBSCRIBE => Call::ConfigSubscribe(params(request)?),
            Self::PROJECT_ADD => Call::ProjectAdd(params(request)?),
            Self::PROJECT_REMOVE => Call::ProjectRemove(params(request)?),
            Self::PROJECT_LIST => Call::ProjectList,
            Self::WORKSPACE_ADD => Call::WorkspaceAdd(params(request)?),
            Self::WORKSPACE_REMOVE => Call::WorkspaceRemove(params(request)?),
            Self::WORKSPACE_LIST => Call::WorkspaceList,
            Self::CREDENTIAL_ADD => Call::CredentialAdd(params(request)?),
            Self::CREDENTIAL_LIST => Call::CredentialList,
            Self::CREDENTIAL_REMOVE => Call::CredentialRemove(params(request)?),
            Self::CREDENTIAL_SET_DEFAULT => Call::CredentialSetDefault(params(request)?),
            Self::SESSION_INTERRUPT => Call::SessionInterrupt(params(request)?),
            Self::INPUT_SEND => Call::InputSend(params(request)?),
            Self::INPUT_EDIT => Call::InputEdit(params(request)?),
            Self::INPUT_SET_MODE => Call::InputSetMode(params(request)?),
            Self::INPUT_CANCEL => Call::InputCancel(params(request)?),
            Self::PERMISSION_ANSWER => Call::PermissionAnswer(params(request)?),
            other => {
                return Err(ErrorBody::new(
                    ErrorCode::UnknownMethod,
                    format!("unknown method `{other}`"),
                ));
            }
        })
    }
}

/// Result of `input.send`: the new item's id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSendResult {
    pub id: InputId,
}

/// Result of calls that return nothing but success.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Done {}

/// Result of `daemon.status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusResult {
    pub daemon_version: String,
    pub protocol_version: u32,
    pub pid: u32,
    pub uptime_secs: u64,
}

/// Result of `daemon.shutdown`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ShutdownResult {}

/// Result of `session.create`, `session.rename`, `session.archive` and `session.unarchive`:
/// the session as it is after the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionResult {
    pub session: SessionInfo,
}

/// Result of `session.list`, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionListResult {
    pub sessions: Vec<SessionInfo>,
}

/// Result of `config.resolve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigResult {
    pub resolution: Resolution,
}

/// Result of `project.add` and `project.remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectResult {
    pub project: ProjectInfo,
}

/// Result of `project.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectListResult {
    pub projects: Vec<ProjectInfo>,
}

/// Result of `workspace.add`, `workspace.remove` and `workspace.list`: the registered
/// workspaces afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceListResult {
    pub workspaces: Vec<WorkspaceInfo>,
}

/// Result of `credential.add`, `credential.remove` and `credential.set_default`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialResult {
    pub credential: CredentialInfo,
}

/// Result of `credential.list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialListResult {
    pub credentials: Vec<CredentialInfo>,
}

/// Final result of a `session.subscribe` stream that ended without an error.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StreamEnded {}

/// Builds a successful response from a typed result.
pub fn ok_response<T: Serialize>(id: RequestId, result: &T) -> Response {
    match serde_json::to_value(result) {
        Ok(value) => Response {
            id,
            outcome: Outcome::Result(value),
        },
        Err(e) => error_response(id, ErrorBody::new(ErrorCode::Internal, e.to_string())),
    }
}

pub fn error_response(id: RequestId, error: ErrorBody) -> Response {
    Response {
        id,
        outcome: Outcome::Error(error),
    }
}

/// Decodes a response's result into a typed value.
pub fn decode_result<T: DeserializeOwned>(outcome: Outcome) -> Result<T, ErrorBody> {
    match outcome {
        Outcome::Result(value) => serde_json::from_value(value).map_err(|e| {
            ErrorBody::new(ErrorCode::Internal, format!("could not decode result: {e}"))
        }),
        Outcome::Error(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_wire_shape() {
        let msg = ClientMessage::Request(Call::DaemonStatus.into_request(7));
        assert_eq!(
            serde_json::to_value(&msg).unwrap(),
            json!({"kind": "request", "id": 7, "method": "daemon.status"})
        );
    }

    #[test]
    fn response_wire_shapes() {
        let ok = ServerMessage::Response(ok_response(1, &ShutdownResult {}));
        assert_eq!(
            serde_json::to_value(&ok).unwrap(),
            json!({"kind": "response", "id": 1, "result": {}})
        );

        let err = ServerMessage::Response(error_response(
            2,
            ErrorBody::new(ErrorCode::UnknownMethod, "nope"),
        ));
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            json!({"kind": "response", "id": 2, "error": {"code": "unknown_method", "message": "nope"}})
        );
    }

    #[test]
    fn responses_round_trip() {
        for msg in [
            ServerMessage::Response(ok_response(
                1,
                &StatusResult {
                    daemon_version: "1".into(),
                    protocol_version: 1,
                    pid: 42,
                    uptime_secs: 3,
                },
            )),
            ServerMessage::Response(error_response(2, ErrorBody::new(ErrorCode::Internal, "x"))),
        ] {
            let text = serde_json::to_string(&msg).unwrap();
            assert_eq!(serde_json::from_str::<ServerMessage>(&text).unwrap(), msg);
        }
    }

    #[test]
    fn unknown_fields_and_kinds_are_tolerated() {
        let newer = r#"{"kind":"response","id":1,"result":{"daemon_version":"9","protocol_version":1,"pid":1,"uptime_secs":0,"new_field":true},"trace":"abc"}"#;
        let ServerMessage::Response(resp) = serde_json::from_str(newer).unwrap() else {
            panic!()
        };
        let status: StatusResult = decode_result(resp.outcome).unwrap();
        assert_eq!(status.daemon_version, "9");

        let unknown_kind = r#"{"kind":"notification","topic":"x"}"#;
        assert_eq!(
            serde_json::from_str::<ServerMessage>(unknown_kind).unwrap(),
            ServerMessage::Unknown
        );

        let unknown_code =
            r#"{"kind":"response","id":1,"error":{"code":"brand_new","message":"m"}}"#;
        let ServerMessage::Response(resp) = serde_json::from_str(unknown_code).unwrap() else {
            panic!()
        };
        assert_eq!(
            decode_result::<ShutdownResult>(resp.outcome)
                .unwrap_err()
                .code,
            ErrorCode::Unknown
        );
    }

    #[test]
    fn unknown_method_is_a_typed_error() {
        let req = Request {
            id: 3,
            method: "session.teleport".into(),
            params: Value::Null,
        };
        assert_eq!(
            Call::from_request(&req).unwrap_err().code,
            ErrorCode::UnknownMethod
        );
    }

    #[test]
    fn cancel_and_stream_item_wire_shapes() {
        assert_eq!(
            serde_json::to_value(ClientMessage::Cancel { id: 9 }).unwrap(),
            json!({"kind": "cancel", "id": 9})
        );
        let item = ServerMessage::StreamItem(StreamItem {
            id: 3,
            item: json!({"item": "caught_up", "seq": 0}),
        });
        let text = serde_json::to_string(&item).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&text).unwrap(),
            json!({"kind": "stream_item", "id": 3, "item": {"item": "caught_up", "seq": 0}})
        );
        assert_eq!(serde_json::from_str::<ServerMessage>(&text).unwrap(), item);
    }

    #[test]
    fn session_calls_round_trip_through_requests() {
        let session = uuid::Uuid::now_v7();
        for call in [
            Call::SessionCreate(SessionCreateParams {
                title: Some("t".into()),
                working_dir: "/work".into(),
            }),
            Call::SessionList(SessionListParams {
                include_archived: true,
            }),
            Call::SessionRename(SessionRenameParams {
                session,
                title: None,
            }),
            Call::SessionArchive(SessionRef { session }),
            Call::SessionUnarchive(SessionRef { session }),
            Call::SessionSubscribe(SessionSubscribeParams {
                session,
                after_seq: 5,
            }),
            Call::SessionInterrupt(SessionRef { session }),
            Call::InputSend(InputSendParams {
                session,
                text: "hi".into(),
                mode: SendMode::Now,
            }),
            Call::InputEdit(InputEditParams {
                session,
                id: session,
                text: "hello".into(),
            }),
            Call::InputSetMode(InputSetModeParams {
                session,
                id: session,
                mode: InputMode::Steer,
            }),
            Call::InputCancel(InputRef {
                session,
                id: session,
            }),
        ] {
            let request = call.clone().into_request(1);
            let wire: Request =
                serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
            assert_eq!(Call::from_request(&wire).unwrap(), call);
        }
    }

    #[test]
    fn missing_params_use_defaults_and_bad_params_are_rejected() {
        let list = Request {
            id: 1,
            method: "session.list".into(),
            params: Value::Null,
        };
        assert_eq!(
            Call::from_request(&list).unwrap(),
            Call::SessionList(SessionListParams::default())
        );
        let bad = Request {
            id: 2,
            method: "session.rename".into(),
            params: json!({"session": "not-a-uuid"}),
        };
        assert_eq!(
            Call::from_request(&bad).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }

    #[test]
    fn credential_calls_round_trip_and_verify_by_default() {
        for call in [
            Call::CredentialAdd(CredentialAddParams {
                provider: "anthropic".into(),
                label: Some("personal".into()),
                secret: Secret::new("sk-x"),
                verify: false,
            }),
            Call::CredentialList,
            Call::ConfigResolve(FolderRef { path: "/p".into() }),
            Call::ConfigSubscribe(FolderRef { path: "/p".into() }),
            Call::ProjectAdd(FolderRef { path: "/p".into() }),
            Call::ProjectRemove(FolderRef { path: "/p".into() }),
            Call::ProjectList,
            Call::WorkspaceAdd(FolderRef { path: "/w".into() }),
            Call::WorkspaceRemove(FolderRef { path: "/w".into() }),
            Call::WorkspaceList,
            Call::CredentialRemove(CredentialRef {
                id: "anthropic-1a2b3c".into(),
            }),
            Call::CredentialSetDefault(CredentialRef {
                id: "anthropic-1a2b3c".into(),
            }),
        ] {
            let request = call.clone().into_request(1);
            let wire: Request =
                serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
            assert_eq!(Call::from_request(&wire).unwrap(), call);
        }
        let without_verify = Request {
            id: 1,
            method: "credential.add".into(),
            params: json!({"provider": "anthropic", "secret": "sk-x"}),
        };
        match Call::from_request(&without_verify).unwrap() {
            Call::CredentialAdd(p) => {
                assert!(p.verify, "keys are checked unless a client opts out")
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}
