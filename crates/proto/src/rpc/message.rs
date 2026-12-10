//! The envelope every message travels in after the handshake: requests, responses, stream
//! items and errors.
//!
//! A request carries a method name and JSON params, so a server can answer "unknown method"
//! for a call it doesn't know without failing to decode the frame.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::rpc::Method;

/// A message from a caller to a server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClientMessage {
    Request(Request),
    /// Stop a request that's still running (typically a stream). The server ends it with a
    /// `cancelled` error response.
    Cancel {
        id: RequestId,
    },
}

/// A message from a server to a caller.
///
/// Every request ends with exactly one [`Response`]. A request that opens a stream sends
/// any number of [`StreamItem`]s with the same id before that response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerMessage {
    Response(Response),
    StreamItem(StreamItem),
    /// A message kind from a newer server that this caller doesn't know.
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
    /// Doing it would overwrite changes someone made, e.g. a project sync to a copy that
    /// changed since the last.
    Conflict,
    ShuttingDown,
    Internal,
    /// An error code from a newer server that this caller doesn't know.
    #[serde(other)]
    Unknown,
}

impl Request {
    /// A request calling `method`.
    pub fn new<M: Method>(id: RequestId, method: &M) -> Request {
        Request {
            id,
            method: M::NAME.to_string(),
            params: serde_json::to_value(method).expect("params serialize to JSON"),
        }
    }

    /// The params, as method `M`'s. Omitted params read as an empty object, so a method
    /// whose params all have defaults can be called without any.
    pub fn params<M: Method>(&self) -> Result<M, ErrorBody> {
        let params = match &self.params {
            Value::Null => Value::Object(serde_json::Map::new()),
            params => params.clone(),
        };

        serde_json::from_value(params).map_err(|e| {
            ErrorBody::new(
                ErrorCode::InvalidParams,
                format!("invalid params for `{}`: {e}", self.method),
            )
        })
    }
}

impl Response {
    /// A response with a call's output or error.
    pub fn new<T: Serialize>(id: RequestId, result: Result<T, ErrorBody>) -> Response {
        let outcome = match result {
            Ok(output) => Outcome::result(&output),
            Err(error) => Outcome::Error(error),
        };

        Response { id, outcome }
    }
}

impl Outcome {
    /// A successful outcome carrying `result`.
    pub fn result<T: Serialize>(result: &T) -> Outcome {
        Outcome::Result(serde_json::to_value(result).expect("results serialize to JSON"))
    }

    /// The typed result, or the error the server sent.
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
    use crate::rpc::{Done, Service};
    use serde_json::json;

    struct Test;

    impl Service for Test {
        const VERSIONS: &'static [u32] = &[1];
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct Rename {
        title: Option<String>,
        #[serde(default)]
        quiet: bool,
    }

    impl Method for Rename {
        type Service = Test;
        const NAME: &'static str = "test.rename";
        type Output = Version;
    }

    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    struct Version {
        version: String,
    }

    /// Callers and servers of other versions read these.
    #[test]
    fn messages_keep_their_wire_shape() {
        let rename = Rename {
            title: Some("t".into()),
            quiet: false,
        };
        let request = ClientMessage::Request(Request::new(7, &rename));
        let ok = ServerMessage::Response(Response::new(1, Ok(Done {})));
        let error = ServerMessage::Response(Response::new::<Done>(
            2,
            Err(ErrorBody::new(ErrorCode::UnknownMethod, "nope")),
        ));
        let item = ServerMessage::StreamItem(StreamItem {
            id: 3,
            item: json!({"item": "caught_up", "seq": 0}),
        });

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({"kind": "request", "id": 7, "method": "test.rename", "params": {"title": "t", "quiet": false}})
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
        for message in [ok, error, item] {
            let text = serde_json::to_string(&message).unwrap();
            assert_eq!(
                serde_json::from_str::<ServerMessage>(&text).unwrap(),
                message
            );
        }
    }

    #[test]
    fn an_old_caller_reads_a_newer_servers_responses() {
        let newer =
            r#"{"kind":"response","id":1,"result":{"version":"9","new_field":true},"trace":"abc"}"#;
        let unknown_kind = r#"{"kind":"notification","topic":"x"}"#;
        let unknown_code =
            r#"{"kind":"response","id":1,"error":{"code":"brand_new","message":"m"}}"#;

        let ServerMessage::Response(response) = serde_json::from_str(newer).unwrap() else {
            panic!()
        };
        let version: Version = response.outcome.decode().unwrap();
        assert_eq!(version.version, "9");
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

    #[test]
    fn omitted_params_take_defaults_and_bad_params_are_refused() {
        let omitted = Request {
            id: 1,
            method: Rename::NAME.into(),
            params: Value::Null,
        };
        let bad = Request {
            id: 2,
            method: Rename::NAME.into(),
            params: json!({"title": 5}),
        };

        assert_eq!(
            omitted.params::<Rename>().unwrap(),
            Rename {
                title: None,
                quiet: false
            }
        );
        assert_eq!(
            bad.params::<Rename>().unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
}
