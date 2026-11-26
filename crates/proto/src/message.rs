//! Messages exchanged after the handshake.
//!
//! On the wire, requests carry a method name and JSON params, so a daemon can answer
//! "unknown method" for calls it doesn't know without failing to decode the frame. In
//! code, calls are the typed [`Call`] enum.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

/// A message from client to daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientMessage {
    Request(Request),
}

/// A message from daemon to client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerMessage {
    Response(Response),
    /// A message kind from a newer daemon that this client doesn't know.
    #[serde(other)]
    Unknown,
}

pub type RequestId = u64;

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
}

impl Call {
    pub const DAEMON_STATUS: &str = "daemon.status";
    pub const DAEMON_SHUTDOWN: &str = "daemon.shutdown";

    pub fn method(&self) -> &'static str {
        match self {
            Call::DaemonStatus => Self::DAEMON_STATUS,
            Call::DaemonShutdown => Self::DAEMON_SHUTDOWN,
        }
    }

    pub fn params(&self) -> Value {
        match self {
            Call::DaemonStatus | Call::DaemonShutdown => Value::Null,
        }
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
        match request.method.as_str() {
            Self::DAEMON_STATUS => Ok(Call::DaemonStatus),
            Self::DAEMON_SHUTDOWN => Ok(Call::DaemonShutdown),
            other => Err(ErrorBody::new(
                ErrorCode::UnknownMethod,
                format!("unknown method `{other}`"),
            )),
        }
    }
}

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

        let unknown_kind = r#"{"kind":"stream_item","id":1,"item":{}}"#;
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
}
