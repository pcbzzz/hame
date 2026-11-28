//! Everything that crosses the wire between harness's processes: framing, the handshake, the
//! message envelope and the calls, and the payloads they carry (conversations, session
//! events, settings, credentials).
//!
//! This crate opens no sockets and touches no files: framing is generic over async streams.

pub mod call;
pub mod config;
pub mod conversation;
pub mod credential;
pub mod frame;
pub mod handshake;
pub mod message;
pub mod session;
pub mod supervisor;

/// Protocol versions this build understands, newest last.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u32] = &[1];

/// Version of this build of harness.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
