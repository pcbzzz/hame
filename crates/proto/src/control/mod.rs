//! The control service: what clients ask of the daemon. Each area holds its data next to the
//! methods on it; the daemon's own methods are here.

pub mod blob;
pub mod config;
pub mod device;
pub mod directory;
pub mod files;
pub mod provider;
pub mod session;
pub mod sync;

use serde::{Deserialize, Serialize};

use crate::rpc::{Done, Method, Service};

/// The client ↔ daemon service.
#[derive(Debug)]
pub struct Control;

impl Service for Control {
    const VERSIONS: &'static [u32] = &[1];
}

/// The daemon's version, pid and uptime.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DaemonStatus {}

impl Method for DaemonStatus {
    type Service = Control;
    const NAME: &'static str = "daemon.status";
    type Output = Status;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub daemon_version: String,
    pub protocol_version: u32,
    pub pid: u32,
    pub uptime_secs: u64,
}

/// Stops the daemon once the answer has gone out.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DaemonShutdown {}

impl Method for DaemonShutdown {
    type Service = Control;
    const NAME: &'static str = "daemon.shutdown";
    type Output = Done;
}

/// Restarts the daemon without interrupting turns: answered once every session is at a
/// safe point and listed for the next daemon, which the caller then starts.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DaemonRestart {}

impl Method for DaemonRestart {
    type Service = Control;
    const NAME: &'static str = "daemon.restart";
    type Output = Done;
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use serde_json::json;
    use uuid::Uuid;

    use super::blob::*;
    use super::config::*;
    use super::provider::*;
    use super::session::*;
    use super::*;
    use crate::rpc::message::Request;

    fn survives_the_wire<M: Method + Clone + PartialEq + Debug>(method: M) {
        let request = Request::new(1, &method);

        let wire: Request =
            serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();

        assert_eq!(wire.method, M::NAME);
        assert_eq!(wire.params::<M>().unwrap(), method);
    }

    #[test]
    fn every_method_survives_the_wire() {
        let session = Uuid::now_v7();
        let path = || "/p".to_string();

        survives_the_wire(DaemonStatus {});
        survives_the_wire(DaemonShutdown {});
        survives_the_wire(DaemonRestart {});
        survives_the_wire(SessionCreate {
            title: Some("t".into()),
            working_dir: "/work".into(),
        });
        survives_the_wire(SessionList {
            include_archived: true,
        });
        survives_the_wire(SessionRename {
            session,
            title: None,
        });
        survives_the_wire(SessionArchive { session });
        survives_the_wire(SessionUnarchive { session });
        survives_the_wire(SessionSubscribe {
            session,
            after_seq: 5,
        });
        survives_the_wire(SessionHistory {
            session,
            before_seq: 40,
            until_seq: 5,
        });
        survives_the_wire(SessionInterrupt { session });
        survives_the_wire(InputSend {
            session,
            text: "hi".into(),
            attachments: Vec::new(),
            mode: SendMode::Now,
        });
        survives_the_wire(InputEdit {
            session,
            id: session,
            text: "hello".into(),
        });
        survives_the_wire(InputSetMode {
            session,
            id: session,
            mode: InputMode::Steer,
        });
        survives_the_wire(InputCancel {
            session,
            id: session,
        });
        survives_the_wire(PermissionAnswer {
            session,
            id: session,
            answer: Answer::Deny {
                message: Some("not now".into()),
            },
        });
        survives_the_wire(ConfigResolve { path: path() });
        survives_the_wire(ConfigSubscribe { path: path() });
        survives_the_wire(ProjectAdd { path: path() });
        survives_the_wire(ProjectRemove { path: path() });
        survives_the_wire(ProjectList {});
        survives_the_wire(WorkspaceAdd { path: path() });
        survives_the_wire(WorkspaceRemove { path: path() });
        survives_the_wire(WorkspaceList {});
        survives_the_wire(ProviderAdd {
            provider_type: ProviderType::Anthropic,
            name: Some("claude-max".into()),
            url: Some("http://localhost:1".into()),
            secret: Some(Secret::new("sk-x")),
            verify: false,
        });
        survives_the_wire(ProviderList {});
        survives_the_wire(ProviderRemove {
            name: "claude-max".into(),
        });
        survives_the_wire(BlobGet {
            hash: "3fa2".into(),
        });
    }

    /// A client that leaves out `verify` must not skip checking the key.
    #[test]
    fn provider_add_verifies_unless_asked_not_to() {
        let request = Request {
            id: 1,
            method: ProviderAdd::NAME.into(),
            params: json!({"type": "anthropic", "secret": "sk-x"}),
        };

        assert!(request.params::<ProviderAdd>().unwrap().verify);
    }
}
