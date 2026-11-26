//! Starting background processes (the daemon, the supervisor) detached from the caller.

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::path::Path;
use std::process::{Command, Stdio};

use harness_proto::paths::Paths;

/// Starts `program args` in its own process group with stdout and stderr appended to
/// `log`, so it isn't killed with the caller's terminal. `paths` is handed down so the
/// child uses exactly the caller's folders. Returns its pid.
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
        crate::fs::create_private_dir(dir)?;
    }
    let log = OpenOptions::new().create(true).append(true).open(log)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .envs(paths.to_env())
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    detach(&mut command);
    let mut child = command.spawn()?;
    let pid = child.id();
    // Reap it if it exits while we're still running (e.g. "already running"), so
    // long-lived callers don't collect zombie processes.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

#[cfg(unix)]
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(windows)]
fn detach(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
}
