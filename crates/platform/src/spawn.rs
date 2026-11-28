//! Starting background processes (the daemon, the supervisor) detached from the caller.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::fs::PrivatePath;
use crate::paths::Paths;

/// Starts `program args` detached from the caller: in a session of its own with no
/// controlling terminal, working in the data folder, stdout and stderr appended to `log`.
/// `paths` is handed down so the child uses exactly the caller's folders. Returns its pid.
pub fn spawn_detached<I, S>(
    program: &Path,
    args: I,
    paths: &Paths,
    log: &Path,
) -> std::io::Result<u32>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    if let Some(dir) = log.parent() {
        dir.create_private_dir()?;
    }
    paths.data.create_private_dir()?;
    let log = OpenOptions::new().create(true).append(true).open(log)?;

    let mut command = Command::new(program);
    command
        .args(args)
        .envs(paths.to_env())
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
