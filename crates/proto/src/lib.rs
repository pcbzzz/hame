//! Wire types, framing and shared on-disk layout for harness.
//!
//! This crate opens no sockets and touches no files. Framing helpers are generic over
//! async streams; path resolution takes an environment lookup function.

pub mod config;
pub mod conversation;
pub mod credential;
pub mod frame;
pub mod handshake;
pub mod message;
pub mod paths;
pub mod session;
pub mod supervisor;

/// Protocol versions this build understands, newest last.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u32] = &[1];

/// The only encoding implemented so far.
pub const ENCODING_JSON: &str = "json";

/// Version of this build of harness.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
