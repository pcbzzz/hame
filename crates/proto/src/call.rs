//! Every call the daemon offers: its typed params and results, and the wire request it
//! travels as.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::config::{ProjectInfo, Resolution, WorkspaceInfo};
use crate::credential::{CredentialId, CredentialInfo, Secret};
use crate::message::{ErrorBody, ErrorCode, Request, RequestId};
use crate::session::{InputId, InputMode, PermissionAnswer, PromptId, Seq, SessionId, SessionInfo};

/// Every call the daemon understands, with typed params. Serialized as its method name and
/// params.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "method", content = "params")]
pub enum Call {
    /// Version, pid and uptime.
    #[serde(rename = "daemon.status")]
    DaemonStatus,
    /// Stop the daemon after replying.
    #[serde(rename = "daemon.shutdown")]
    DaemonShutdown,
    #[serde(rename = "session.create")]
    SessionCreate(SessionCreateParams),
    #[serde(rename = "session.list")]
    SessionList(SessionListParams),
    #[serde(rename = "session.rename")]
    SessionRename(SessionRenameParams),
    #[serde(rename = "session.archive")]
    SessionArchive(SessionRef),
    #[serde(rename = "session.unarchive")]
    SessionUnarchive(SessionRef),
    /// Local clients only.
    #[serde(rename = "credential.add")]
    CredentialAdd(CredentialAddParams),
    #[serde(rename = "credential.list")]
    CredentialList,
    #[serde(rename = "credential.remove")]
    CredentialRemove(CredentialRef),
    #[serde(rename = "credential.set_default")]
    CredentialSetDefault(CredentialRef),
    /// The settings that apply in a folder.
    #[serde(rename = "config.resolve")]
    ConfigResolve(FolderRef),
    /// A stream of [`Resolution`]s, a fresh one whenever config changes.
    #[serde(rename = "config.subscribe")]
    ConfigSubscribe(FolderRef),
    /// Add (and so trust) a project folder.
    #[serde(rename = "project.add")]
    ProjectAdd(FolderRef),
    /// Stop trusting a project.
    #[serde(rename = "project.remove")]
    ProjectRemove(FolderRef),
    #[serde(rename = "project.list")]
    ProjectList,
    /// Register a workspace in the global config.
    #[serde(rename = "workspace.add")]
    WorkspaceAdd(FolderRef),
    #[serde(rename = "workspace.remove")]
    WorkspaceRemove(FolderRef),
    #[serde(rename = "workspace.list")]
    WorkspaceList,
    /// A stream of [`SubscriptionItem`](crate::session::SubscriptionItem)s.
    #[serde(rename = "session.subscribe")]
    SessionSubscribe(SessionSubscribeParams),
    /// Stop the running turn (stream and tools); the inbox is kept.
    #[serde(rename = "session.interrupt")]
    SessionInterrupt(SessionRef),
    /// Add a message to a session's inbox (or deliver it now).
    #[serde(rename = "input.send")]
    InputSend(InputSendParams),
    /// Change a waiting message's text.
    #[serde(rename = "input.edit")]
    InputEdit(InputEditParams),
    /// Switch a waiting message between queue and steer.
    #[serde(rename = "input.set_mode")]
    InputSetMode(InputSetModeParams),
    /// Remove a waiting message.
    #[serde(rename = "input.cancel")]
    InputCancel(InputRef),
    /// Allow or decline a tool call waiting for approval.
    #[serde(rename = "permission.answer")]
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
    #[serde(default = "CredentialAddParams::verify_by_default")]
    pub verify: bool,
}

impl CredentialAddParams {
    fn verify_by_default() -> bool {
        true
    }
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
    pub fn into_request(self, id: RequestId) -> Request {
        let mut call = serde_json::to_value(self).expect("calls serialize to JSON");
        let method = call["method"]
            .as_str()
            .expect("every call has a method")
            .to_string();

        Request {
            id,
            method,
            params: call["params"].take(),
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
            "daemon.status" => Call::DaemonStatus,
            "daemon.shutdown" => Call::DaemonShutdown,
            "session.create" => Call::SessionCreate(params(request)?),
            "session.list" => Call::SessionList(params(request)?),
            "session.rename" => Call::SessionRename(params(request)?),
            "session.archive" => Call::SessionArchive(params(request)?),
            "session.unarchive" => Call::SessionUnarchive(params(request)?),
            "session.subscribe" => Call::SessionSubscribe(params(request)?),
            "config.resolve" => Call::ConfigResolve(params(request)?),
            "config.subscribe" => Call::ConfigSubscribe(params(request)?),
            "project.add" => Call::ProjectAdd(params(request)?),
            "project.remove" => Call::ProjectRemove(params(request)?),
            "project.list" => Call::ProjectList,
            "workspace.add" => Call::WorkspaceAdd(params(request)?),
            "workspace.remove" => Call::WorkspaceRemove(params(request)?),
            "workspace.list" => Call::WorkspaceList,
            "credential.add" => Call::CredentialAdd(params(request)?),
            "credential.list" => Call::CredentialList,
            "credential.remove" => Call::CredentialRemove(params(request)?),
            "credential.set_default" => Call::CredentialSetDefault(params(request)?),
            "session.interrupt" => Call::SessionInterrupt(params(request)?),
            "input.send" => Call::InputSend(params(request)?),
            "input.edit" => Call::InputEdit(params(request)?),
            "input.set_mode" => Call::InputSetMode(params(request)?),
            "input.cancel" => Call::InputCancel(params(request)?),
            "permission.answer" => Call::PermissionAnswer(params(request)?),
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

/// Result of calls that return nothing but success, including `daemon.shutdown` and a
/// `session.subscribe` stream that ended without an error.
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_unknown_method_is_answered_not_dropped() {
        let request = Request {
            id: 3,
            method: "session.teleport".into(),
            params: Value::Null,
        };

        assert_eq!(
            Call::from_request(&request).unwrap_err().code,
            ErrorCode::UnknownMethod
        );
    }

    #[test]
    fn every_call_survives_the_wire() {
        let session = uuid::Uuid::now_v7();
        let folder = |path: &str| FolderRef { path: path.into() };
        let credential = || CredentialRef {
            id: "anthropic-1a2b3c".into(),
        };
        let calls = [
            Call::DaemonStatus,
            Call::DaemonShutdown,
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
            Call::PermissionAnswer(PermissionAnswerParams {
                session,
                id: session,
                answer: PermissionAnswer::Deny {
                    message: Some("not now".into()),
                },
            }),
            Call::CredentialAdd(CredentialAddParams {
                provider: "anthropic".into(),
                label: Some("personal".into()),
                secret: Secret::new("sk-x"),
                verify: false,
            }),
            Call::CredentialList,
            Call::CredentialRemove(credential()),
            Call::CredentialSetDefault(credential()),
            Call::ConfigResolve(folder("/p")),
            Call::ConfigSubscribe(folder("/p")),
            Call::ProjectAdd(folder("/p")),
            Call::ProjectRemove(folder("/p")),
            Call::ProjectList,
            Call::WorkspaceAdd(folder("/w")),
            Call::WorkspaceRemove(folder("/w")),
            Call::WorkspaceList,
        ];

        for call in calls {
            let request = call.clone().into_request(1);
            let wire: Request =
                serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
            assert_eq!(Call::from_request(&wire).unwrap(), call);
        }
    }

    #[test]
    fn omitted_params_take_defaults_and_bad_params_are_refused() {
        let list = Request {
            id: 1,
            method: "session.list".into(),
            params: Value::Null,
        };
        let bad = Request {
            id: 2,
            method: "session.rename".into(),
            params: json!({"session": "not-a-uuid"}),
        };

        assert_eq!(
            Call::from_request(&list).unwrap(),
            Call::SessionList(SessionListParams::default())
        );
        assert_eq!(
            Call::from_request(&bad).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }

    /// A client that leaves out `verify` must not skip checking the key.
    #[test]
    fn credential_add_verifies_unless_asked_not_to() {
        let without_verify = Request {
            id: 1,
            method: "credential.add".into(),
            params: json!({"provider": "anthropic", "secret": "sk-x"}),
        };

        let Call::CredentialAdd(params) = Call::from_request(&without_verify).unwrap() else {
            panic!("not a credential.add call");
        };
        assert!(params.verify);
    }
}
