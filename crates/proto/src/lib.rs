//! Everything that crosses the wire between hame's processes: the RPC layer every service
//! shares, and each service's methods with the data they carry.
//!
//! This crate opens no sockets and touches no files: the RPC layer runs over any async
//! stream it's given.

pub mod control;
pub mod conversation;
pub mod rpc;
pub mod supervisor;
pub mod tunnel;

/// Version of this build of hame.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
