//! Starting the daemon or the supervisor in the background, detached from whoever started
//! it.

use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::fs::PrivatePath;
use crate::paths::Paths;

/// A hame process that runs in the background: clients start the daemon, the daemon starts
/// the supervisor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Background {
    Daemon,
    Supervisor,
}

impl Background {
    fn subcommand(self) -> &'static str {
        match self {
            Background::Daemon => "daemon",
            Background::Supervisor => "supervisor",
        }
    }

    pub fn log(self, paths: &Paths) -> PathBuf {
        match self {
            Background::Daemon => paths.daemon_log(),
            Background::Supervisor => paths.supervisor_log(),
        }
    }

    /// Starts `program <subcommand>` detached from the caller: in a session of its own with
    /// no controlling terminal, working in the data folder, stdout and stderr appended to
    /// its log. It inherits the caller's environment, so it works out the same folders.
    /// Returns its pid.
    pub fn start(self, program: &Path, paths: &Paths) -> std::io::Result<u32> {
        let log = self.log(paths);
        if let Some(dir) = log.parent() {
            dir.create_private_dir()?;
        }
        paths.data.create_private_dir()?;
        let log = OpenOptions::new().create(true).append(true).open(&log)?;

        detached(program, self.subcommand(), paths, log)
    }
}

fn detached(program: &Path, subcommand: &str, paths: &Paths, log: File) -> std::io::Result<u32> {
    #[cfg(windows)]
    keep_stdio_from_children();
    let mut command = Command::new(program);
    command
        .arg(subcommand)
        .current_dir(&paths.data)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // In a session of its own, with no controlling terminal.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        // SAFETY: runs in the child between fork and exec, and only calls setsid, which is
        // async-signal-safe and touches no memory shared with the parent.
        #[allow(unsafe_code)]
        unsafe {
            command.pre_exec(|| {
                rustix::process::setsid()?;
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }

    let mut child = command.spawn()?;
    let pid = child.id();
    // Reap it if it exits while we're still running (e.g. "already running"), so
    // long-lived callers don't collect zombie processes.
    std::thread::spawn(move || {
        let _ = child.wait();
    });

    Ok(pid)
}

/// Makes this process's own stdin, stdout and stderr uninheritable. Windows children inherit
/// every inheritable handle, so a background process would otherwise hold its starter's
/// stdout pipe open, and whoever reads that pipe would wait for EOF forever. Children that
/// are given these streams still get them: `Command` duplicates what it passes on.
#[cfg(windows)]
fn keep_stdio_from_children() {
    use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };

    for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        // SAFETY: GetStdHandle only reads the process's standard handle table, and clearing
        // a flag on a handle that's null or invalid just fails, which is fine here.
        #[allow(unsafe_code)]
        unsafe {
            let handle = GetStdHandle(stream);
            SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
        }
    }
}

/// Closes every file descriptor above stderr. A background process calls it first thing:
/// on macOS a caller spawning from several threads can leak one child's pipe into another,
/// and a daemon holding that pipe keeps its reader waiting for EOF forever.
#[cfg(unix)]
pub fn close_inherited_fds() {
    // Listed before closing: the listing's own descriptor is gone by then.
    let fds: Vec<i32> = std::fs::read_dir("/dev/fd")
        .expect("/dev/fd lists the open descriptors")
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .filter(|&fd| fd > 2)
        .collect();
    for fd in fds {
        // SAFETY: runs before anything else in the process opens a descriptor, so none of
        // these is owned by Rust code; closing one already closed only returns EBADF.
        #[allow(unsafe_code)]
        unsafe {
            rustix::io::close(fd);
        }
    }
}

#[cfg(not(unix))]
pub fn close_inherited_fds() {}
