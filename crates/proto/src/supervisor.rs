//! Messages between the daemon and the process supervisor. Same framing as the control
//! protocol (length-prefixed JSON), with its own small message set and version.

use serde::{Deserialize, Serialize};

/// The supervisor protocol version. Kept tiny so it rarely changes.
pub const SUPERVISOR_PROTOCOL_VERSION: u32 = 1;

/// A command's id, chosen by the daemon. Letters, digits, `-` and `_` only (it names a
/// folder).
pub type ProcessId = String;

/// Request id, for matching replies.
pub type Req = u64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_version: u32,
    pub client_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum HelloReply {
    Welcome {
        protocol_version: u32,
        supervisor_version: String,
        pid: u32,
    },
    Rejected {
        message: String,
        protocol_version: u32,
    },
}

/// What to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnSpec {
    pub id: ProcessId,
    /// Program and arguments; no shell is involved unless argv starts one.
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// Added to (or overriding) the supervisor's environment.
    #[serde(default)]
    pub env: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopSignal {
    Interrupt,
    Terminate,
    Kill,
}

/// From the daemon to the supervisor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Spawn {
        req: Req,
        spec: SpawnSpec,
    },
    List {
        req: Req,
    },
    /// Signals the command's whole process group.
    Signal {
        req: Req,
        id: ProcessId,
        signal: StopSignal,
    },
    /// Deletes a finished command's folder and record.
    Forget {
        req: Req,
        id: ProcessId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProcessState {
    Running,
    Exited {
        /// Exit code, if it exited normally.
        code: Option<i32>,
        /// The signal that ended it, if one did.
        signal: Option<i32>,
        /// Milliseconds since the Unix epoch.
        ended_at: i64,
    },
    /// Its supervisor died while it ran; a later supervisor stopped it (or found it gone).
    Lost {
        /// Milliseconds since the Unix epoch.
        ended_at: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub id: ProcessId,
    pub pid: u32,
    /// Milliseconds since the Unix epoch.
    pub started_at: i64,
    pub state: ProcessState,
    /// The file stdout and stderr are written to, in the order produced.
    pub output: String,
}

/// From the supervisor to the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Message {
    Spawned {
        req: Req,
        info: ProcessInfo,
    },
    Processes {
        req: Req,
        processes: Vec<ProcessInfo>,
    },
    Done {
        req: Req,
    },
    Failed {
        req: Req,
        error: String,
    },
    /// Sent to every connected client when a command ends.
    Exited {
        info: ProcessInfo,
    },
    #[serde(other)]
    Unknown,
}

impl Message {
    /// The request this message answers, if it's a reply.
    pub fn req(&self) -> Option<Req> {
        match self {
            Message::Spawned { req, .. }
            | Message::Processes { req, .. }
            | Message::Done { req }
            | Message::Failed { req, .. } => Some(*req),
            Message::Exited { .. } | Message::Unknown => None,
        }
    }
}

impl SpawnSpec {
    /// Whether its id is safe to use as a folder name.
    pub fn has_valid_id(&self) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 64
            && self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn supervisor_messages_keep_their_wire_shape() {
        let spawn = Request::Spawn {
            req: 1,
            spec: SpawnSpec {
                id: "bash-1".into(),
                argv: vec!["echo".into(), "hi".into()],
                cwd: None,
                env: vec![],
            },
        };
        assert_eq!(
            serde_json::to_value(&spawn).unwrap(),
            json!({"op": "spawn", "req": 1, "spec": {"id": "bash-1", "argv": ["echo", "hi"], "cwd": null, "env": []}})
        );
        let exited = Message::Exited {
            info: ProcessInfo {
                id: "bash-1".into(),
                pid: 10,
                started_at: 1,
                state: ProcessState::Exited {
                    code: Some(0),
                    signal: None,
                    ended_at: 2,
                },
                output: "/x/output".into(),
            },
        };
        let text = serde_json::to_string(&exited).unwrap();
        assert_eq!(serde_json::from_str::<Message>(&text).unwrap(), exited);
        assert_eq!(
            serde_json::from_str::<Message>(r#"{"kind":"from_the_future"}"#).unwrap(),
            Message::Unknown
        );
    }

    #[test]
    fn a_process_id_that_could_escape_its_folder_is_refused() {
        let spec = |id: &str| SpawnSpec {
            id: id.into(),
            argv: vec!["true".into()],
            cwd: None,
            env: vec![],
        };

        assert!(spec("bash-01_a").has_valid_id());
        for bad in ["", "../x", "a/b", "a b", ".", &"x".repeat(65)] {
            assert!(!spec(bad).has_valid_id(), "{bad:?}");
        }
    }
}
