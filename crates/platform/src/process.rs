//! A running command's process group: signalling it, and identifying its leader exactly.

use std::process::{Command, Stdio};

/// A signal that asks a process group to stop, from politest to forced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    Interrupt,
    Terminate,
    Kill,
}

/// The process group led by `pid`. Each supervised command leads its own group, so signals
/// reach everything it started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessGroup {
    pub pid: u32,
}

impl ProcessGroup {
    /// Signals every process in the group. A group that's already gone isn't an error.
    #[cfg(unix)]
    pub fn signal(self, signal: Signal) -> std::io::Result<()> {
        use rustix::process::{Signal as Unix, kill_process_group};

        let signal = match signal {
            Signal::Interrupt => Unix::INT,
            Signal::Terminate => Unix::TERM,
            Signal::Kill => Unix::KILL,
        };

        match kill_process_group(self.leader()?, signal) {
            Ok(()) => Ok(()),
            Err(e) if e == rustix::io::Errno::SRCH => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    #[cfg(not(unix))]
    pub fn signal(self, _signal: Signal) -> std::io::Result<()> {
        Err(std::io::Error::other(
            "signalling is not supported on this platform yet",
        ))
    }

    /// Whether the group's leader still exists.
    #[cfg(unix)]
    pub fn is_alive(self) -> bool {
        self.leader()
            .is_ok_and(|pid| rustix::process::test_kill_process(pid).is_ok())
    }

    #[cfg(not(unix))]
    pub fn is_alive(self) -> bool {
        false
    }

    /// The OS's start time for the leader, as `ps` reports it. With the pid it names one
    /// exact process, never a later one that reused the pid.
    pub fn start_marker(self) -> Option<String> {
        let output = Command::new("ps")
            .args(["-o", "lstart=", "-p", &self.pid.to_string()])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        let marker = String::from_utf8_lossy(&output.stdout).trim().to_string();

        (!marker.is_empty()).then_some(marker)
    }

    #[cfg(unix)]
    fn leader(self) -> std::io::Result<rustix::process::Pid> {
        i32::try_from(self.pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
            .ok_or_else(|| std::io::Error::other(format!("invalid pid {}", self.pid)))
    }
}
