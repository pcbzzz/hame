//! OS plumbing shared by the daemon, the process supervisor and clients: where hame keeps
//! its files, private files and folders, the singleton lock, local sockets, starting
//! detached processes, and signalling process groups.

pub mod fs;
pub mod lock;
pub mod machine;
pub mod paths;
pub mod process;
// Windows security calls are FFI throughout.
#[cfg(windows)]
#[allow(unsafe_code)]
mod security;
pub mod socket;
pub mod spawn;
