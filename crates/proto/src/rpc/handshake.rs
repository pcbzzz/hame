//! The first exchange on every connection, the same for every service: the caller offers the
//! protocol versions it speaks, the server picks one or says why it can't.

use serde::{Deserialize, Serialize};

use crate::VERSION;
use crate::rpc::Service;

/// Sent by the caller as its first frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Versions of the service's protocol the caller speaks.
    pub protocol_versions: Vec<u32>,
    pub client: ClientInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    /// What kind of caller this is, e.g. "cli", "tui" or "daemon".
    pub kind: String,
    pub version: String,
}

/// The server's reply to [`Hello`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum HelloReply {
    Welcome(Welcome),
    Rejected(Rejected),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub protocol_version: u32,
    pub server: ServerInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub version: String,
    pub pid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejected {
    pub reason: RejectReason,
    pub message: String,
    /// The protocol versions the server speaks, so the caller can explain the mismatch.
    pub supported_protocol_versions: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    NoCommonProtocolVersion,
    #[serde(other)]
    Other,
}

impl Hello {
    /// A hello offering every version of `S` this build speaks.
    pub fn new<S: Service>(kind: impl Into<String>) -> Self {
        Self {
            protocol_versions: S::VERSIONS.to_vec(),
            client: ClientInfo {
                kind: kind.into(),
                version: VERSION.to_string(),
            },
        }
    }

    /// The server's reply for service `S`: the newest version both sides speak.
    pub fn negotiate<S: Service>(&self) -> HelloReply {
        let version = S::VERSIONS
            .iter()
            .rev()
            .find(|v| self.protocol_versions.contains(v));
        let Some(&protocol_version) = version else {
            return HelloReply::Rejected(Rejected {
                reason: RejectReason::NoCommonProtocolVersion,
                message: format!(
                    "caller speaks protocol versions {:?}, server speaks {:?}",
                    self.protocol_versions,
                    S::VERSIONS
                ),
                supported_protocol_versions: S::VERSIONS.to_vec(),
            });
        };

        HelloReply::Welcome(Welcome {
            protocol_version,
            server: ServerInfo {
                version: VERSION.to_string(),
                pid: std::process::id(),
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Test;

    impl Service for Test {
        const VERSIONS: &'static [u32] = &[1, 2];
    }

    #[test]
    fn a_caller_offering_a_newer_version_gets_one_the_server_speaks() {
        let mut hello = Hello::new::<Test>("test");
        hello.protocol_versions = vec![1, 99];

        let reply = hello.negotiate::<Test>();

        let HelloReply::Welcome(welcome) = reply else {
            panic!("unexpected {reply:?}");
        };
        assert_eq!(welcome.protocol_version, 1);
    }

    #[test]
    fn a_caller_with_no_common_version_learns_which_the_server_speaks() {
        let mut hello = Hello::new::<Test>("test");
        hello.protocol_versions = vec![999];

        let reply = hello.negotiate::<Test>();

        let HelloReply::Rejected(rejected) = reply else {
            panic!("unexpected {reply:?}");
        };
        assert_eq!(rejected.reason, RejectReason::NoCommonProtocolVersion);
        assert_eq!(rejected.supported_protocol_versions, Test::VERSIONS);
    }

    #[test]
    fn an_old_caller_reads_a_newer_servers_rejection() {
        let json = r#"{"result":"rejected","reason":"from_the_future","message":"x","supported_protocol_versions":[2]}"#;

        let reply: HelloReply = serde_json::from_str(json).unwrap();

        assert!(matches!(
            reply,
            HelloReply::Rejected(Rejected {
                reason: RejectReason::Other,
                ..
            })
        ));
    }
}
