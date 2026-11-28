//! OS plumbing shared by the daemon, the process supervisor and clients: where harness keeps
//! its files, private files and folders, the singleton lock, local sockets, and starting
//! detached processes.

pub mod fs;
pub mod lock;
pub mod paths;
pub mod socket;
pub mod spawn;
