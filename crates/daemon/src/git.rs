//! Serving git to your other nodes (docs/architecture/projects.md#how-a-sync-works): a
//! listed device names a project here, and its stream is piped to `git upload-pack` in the
//! project's folder. Only fetching: nothing pushes into this node's repos.

use std::path::Path;
use std::process::Stdio;

use hame_identity::DeviceKey;
use hame_proto::control::config::ProjectInfo;
use hame_proto::tunnel::{self, Git};
use iroh::endpoint::{RecvStream, SendStream};
use tokio::process::Command;
use tracing::debug;

use crate::Shared;

/// The git service's ALPN.
pub const GIT_ALPN: &[u8] = b"hame/git/1";

/// Answers one git stream from `peer`.
pub(crate) async fn serve(shared: &Shared, peer: DeviceKey, send: SendStream, recv: RecvStream) {
    let mut stream = tokio::io::join(recv, send);
    let Ok(git) = tunnel::read_request::<_, Git>(&mut stream).await else {
        return;
    };

    let mut child = match start(shared, &git).await {
        Ok(child) => child,
        Err(reason) => {
            let _ = tunnel::reply(&mut stream, Some(&reason)).await;
            return;
        }
    };
    let stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    if tunnel::reply(&mut stream, None).await.is_err() {
        return;
    }
    if let Err(e) = crate::tunnel::pipe(stream, tokio::io::join(stdout, stdin)).await {
        debug!(node = %peer, "a git stream ended: {e}");
    }
    let _ = child.wait().await;
}

/// Starts the git service for the project asked for.
async fn start(shared: &Shared, git: &Git) -> Result<tokio::process::Child, String> {
    if git.service != "git-upload-pack" {
        return Err(format!(
            "{} isn't offered: other nodes can only fetch",
            git.service
        ));
    }
    let projects = shared.config.list_projects().await.map_err(|e| e.message)?;
    let path = &find_project(&projects, &git.project)?.path;

    let mut command = Command::new("git");
    command
        .arg("upload-pack")
        .arg(path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(protocol) = &git.protocol {
        command.env("GIT_PROTOCOL", protocol);
    }

    command.spawn().map_err(|e| format!("running git: {e}"))
}

/// The project whose id is `wanted`, or the one whose folder is named it.
pub(crate) fn find_project<'p>(
    projects: &'p [ProjectInfo],
    wanted: &str,
) -> Result<&'p ProjectInfo, String> {
    if let Some(project) = projects.iter().find(|p| p.id.to_string() == wanted) {
        return Ok(project);
    }
    let named: Vec<&ProjectInfo> = projects
        .iter()
        .filter(|p| Path::new(&p.path).file_name().is_some_and(|n| n == wanted))
        .collect();

    match named.as_slice() {
        [project] => Ok(project),
        [] => Err(format!("no project called {wanted} here")),
        _ => Err(format!(
            "more than one project here is called {wanted}; use its id"
        )),
    }
}

/// Points `git-remote-hame` at `program`, the running hame binary, so git finds the helper
/// under that name. Remade on every start, as the binary may have moved.
pub(crate) fn link_helper(helper: &Path, program: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(helper.parent().expect("the helper is in a folder"))?;
    match std::fs::remove_file(helper) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }

    // Symlinks on Windows need a privilege most users lack; a hard link needs none.
    #[cfg(unix)]
    return std::os::unix::fs::symlink(program, helper);
    #[cfg(windows)]
    return std::fs::hard_link(program, helper);
}
