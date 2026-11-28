//! The RPC layer every service shares (D77): framing, the message envelope, the handshake,
//! and methods as types, with a client and a server that run any service over any byte
//! stream. See docs/architecture/protocol.md.

pub mod client;
pub mod frame;
pub mod handshake;
pub mod message;
pub mod server;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// A set of methods with its own protocol version, like the control service clients use.
pub trait Service: Send + Sync + 'static {
    /// Protocol versions this build speaks, newest last.
    const VERSIONS: &'static [u32];
}

/// A call: its fields are its params, and it declares what comes back.
pub trait Method: Serialize + DeserializeOwned + Send + 'static {
    type Service: Service;
    /// The name on the wire, like `session.create`.
    const NAME: &'static str;
    type Output: Serialize + DeserializeOwned + Send + 'static;
}

/// A call that streams items before its output.
pub trait Streaming: Method {
    type Item: Serialize + DeserializeOwned + Send + Sync + 'static;
}

/// The output of a call that returns nothing but success.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Done {}
