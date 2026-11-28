//! The envelope every message travels in after the handshake: requests, responses, stream
//! items and errors.
//!
//! A request carries a method name and JSON params, so a daemon can answer "unknown method"
//! for a call it doesn't know without failing to decode the frame. The typed calls are in
//! [`crate::call`].

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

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

impl Response {
    /// A successful response carrying `result`.
    pub fn ok<T: Serialize>(id: RequestId, result: &T) -> Response {
        Response {
            id,
            outcome: Outcome::result(result),
        }
    }

    pub fn error(id: RequestId, error: ErrorBody) -> Response {
        Response {
            id,
            outcome: Outcome::Error(error),
        }
    }
}

impl Outcome {
    /// A successful outcome carrying `result`.
    pub fn result<T: Serialize>(result: &T) -> Outcome {
        Outcome::Result(serde_json::to_value(result).expect("results serialize to JSON"))
    }

    /// The typed result, or the error the daemon sent.
    pub fn decode<T: DeserializeOwned>(self) -> Result<T, ErrorBody> {
        match self {
            Outcome::Result(value) => serde_json::from_value(value).map_err(|e| {
                ErrorBody::new(ErrorCode::Internal, format!("could not decode result: {e}"))
            }),
            Outcome::Error(error) => Err(error),
        }
    }
}

impl ErrorBody {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call::{Call, Done, StatusResult};
    use serde_json::json;

    /// Clients and daemons of other versions read these.
    #[test]
    fn messages_keep_their_wire_shape() {
        let request = ClientMessage::Request(Call::DaemonStatus.into_request(7));
        let ok = ServerMessage::Response(Response::ok(1, &Done {}));
        let error = ServerMessage::Response(Response::error(
            2,
            ErrorBody::new(ErrorCode::UnknownMethod, "nope"),
        ));
        let item = ServerMessage::StreamItem(StreamItem {
            id: 3,
            item: json!({"item": "caught_up", "seq": 0}),
        });
        let status = ServerMessage::Response(Response::ok(
            4,
            &StatusResult {
                daemon_version: "1".into(),
                protocol_version: 1,
                pid: 42,
                uptime_secs: 3,
            },
        ));

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({"kind": "request", "id": 7, "method": "daemon.status"})
        );
        assert_eq!(
            serde_json::to_value(ClientMessage::Cancel { id: 9 }).unwrap(),
            json!({"kind": "cancel", "id": 9})
        );
        assert_eq!(
            serde_json::to_value(&ok).unwrap(),
            json!({"kind": "response", "id": 1, "result": {}})
        );
        assert_eq!(
            serde_json::to_value(&error).unwrap(),
            json!({"kind": "response", "id": 2, "error": {"code": "unknown_method", "message": "nope"}})
        );
        assert_eq!(
            serde_json::to_value(&item).unwrap(),
            json!({"kind": "stream_item", "id": 3, "item": {"item": "caught_up", "seq": 0}})
        );
        for message in [ok, error, item, status] {
            let text = serde_json::to_string(&message).unwrap();
            assert_eq!(
                serde_json::from_str::<ServerMessage>(&text).unwrap(),
                message
            );
        }
    }

    #[test]
    fn an_old_client_reads_a_newer_daemons_responses() {
        let newer = r#"{"kind":"response","id":1,"result":{"daemon_version":"9","protocol_version":1,"pid":1,"uptime_secs":0,"new_field":true},"trace":"abc"}"#;
        let unknown_kind = r#"{"kind":"notification","topic":"x"}"#;
        let unknown_code =
            r#"{"kind":"response","id":1,"error":{"code":"brand_new","message":"m"}}"#;

        let ServerMessage::Response(response) = serde_json::from_str(newer).unwrap() else {
            panic!()
        };
        let status: StatusResult = response.outcome.decode().unwrap();
        assert_eq!(status.daemon_version, "9");
        assert_eq!(
            serde_json::from_str::<ServerMessage>(unknown_kind).unwrap(),
            ServerMessage::Unknown
        );
        let ServerMessage::Response(response) = serde_json::from_str(unknown_code).unwrap() else {
            panic!()
        };
        assert_eq!(
            response.outcome.decode::<Done>().unwrap_err().code,
            ErrorCode::Unknown
        );
    }
}
