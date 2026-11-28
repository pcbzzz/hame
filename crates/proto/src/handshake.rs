//! The first exchange on every connection.

use serde::{Deserialize, Serialize};

use crate::{ENCODING_JSON, SUPPORTED_PROTOCOL_VERSIONS, VERSION};

/// Sent by the client as its first frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Protocol versions the client supports.
    pub protocol_versions: Vec<u32>,
    /// Encodings the client supports, in order of preference.
    pub encodings: Vec<String>,
    pub client: ClientInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientInfo {
    /// What kind of client this is, e.g. "cli" or "tui".
    pub kind: String,
    pub version: String,
}

/// The daemon's reply to [`Hello`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum HelloReply {
    Welcome(Welcome),
    Rejected(Rejected),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub protocol_version: u32,
    pub encoding: String,
    pub daemon: DaemonInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonInfo {
    pub version: String,
    pub pid: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejected {
    pub reason: RejectReason,
    pub message: String,
    /// The protocol versions the daemon supports, so the client can explain the mismatch.
    pub supported_protocol_versions: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectReason {
    NoCommonProtocolVersion,
    NoCommonEncoding,
    #[serde(other)]
    Other,
}

impl Hello {
    /// A hello offering everything this build supports.
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            protocol_versions: SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
            encodings: vec![ENCODING_JSON.to_string()],
            client: ClientInfo {
                kind: kind.into(),
                version: VERSION.to_string(),
            },
        }
    }

    /// The daemon's reply: the newest protocol version and the first encoding both sides
    /// support.
    pub fn negotiate(&self, daemon: DaemonInfo) -> HelloReply {
        let version = SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .rev()
            .find(|v| self.protocol_versions.contains(v));
        let Some(&protocol_version) = version else {
            return HelloReply::Rejected(Rejected {
                reason: RejectReason::NoCommonProtocolVersion,
                message: format!(
                    "client supports protocol versions {:?}, daemon supports {:?}",
                    self.protocol_versions, SUPPORTED_PROTOCOL_VERSIONS
                ),
                supported_protocol_versions: SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
            });
        };
        if !self.encodings.iter().any(|e| e == ENCODING_JSON) {
            return HelloReply::Rejected(Rejected {
                reason: RejectReason::NoCommonEncoding,
                message: format!(
                    "client offered encodings {:?}, daemon supports [\"{ENCODING_JSON}\"]",
                    self.encodings
                ),
                supported_protocol_versions: SUPPORTED_PROTOCOL_VERSIONS.to_vec(),
            });
        }

        HelloReply::Welcome(Welcome {
            protocol_version,
            encoding: ENCODING_JSON.to_string(),
            daemon,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn daemon() -> DaemonInfo {
        DaemonInfo {
            version: "0.0.0".into(),
            pid: 1,
        }
    }

    #[test]
    fn a_client_offering_a_newer_version_gets_one_the_daemon_speaks() {
        let mut hello = Hello::new("test");
        hello.protocol_versions = vec![1, 99];
        match hello.negotiate(daemon()) {
            HelloReply::Welcome(w) => assert_eq!(w.protocol_version, 1),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_client_with_no_common_version_learns_which_the_daemon_speaks() {
        let mut hello = Hello::new("test");
        hello.protocol_versions = vec![999];
        match hello.negotiate(daemon()) {
            HelloReply::Rejected(r) => {
                assert_eq!(r.reason, RejectReason::NoCommonProtocolVersion);
                assert_eq!(r.supported_protocol_versions, SUPPORTED_PROTOCOL_VERSIONS);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_client_with_no_common_encoding_is_rejected() {
        let mut hello = Hello::new("test");
        hello.encodings = vec!["cbor".into()];
        assert!(matches!(
            hello.negotiate(daemon()),
            HelloReply::Rejected(Rejected {
                reason: RejectReason::NoCommonEncoding,
                ..
            })
        ));
    }

    #[test]
    fn an_old_client_reads_a_newer_daemons_rejection() {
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
