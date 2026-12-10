//! Syncing a project to another of your nodes (docs/architecture/projects.md#how-a-sync-works).
//! The source writes its working tree into a commit and offers it; the target fetches from
//! the source over `hame://`, refuses if its copy changed since hame last wrote it, and
//! makes the copy match: the same branch, commit and working tree.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hame_identity::DeviceKey;
use hame_proto::control::Control;
use hame_proto::control::config::ProjectInfo;
use hame_proto::control::sync::{ProjectReceive, Synced};
use hame_proto::rpc::client;
use hame_proto::rpc::handshake::Hello;
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_store::Store;
use iroh::Endpoint;
use tokio::process::Command;

use crate::config::ConfigService;
use crate::directory::Directory;
use crate::git::find_project;
use crate::remote::CONTROL_ALPN;

/// Where the source keeps the commit of its working tree that the target fetches.
const WORKTREE_REF: &str = "refs/hame/worktree";

/// Where the target fetches that commit to.
const INCOMING_REF: &str = "refs/hame/incoming";

#[derive(Debug)]
pub(crate) struct ProjectSync {
    pub endpoint: Endpoint,
    pub store: Arc<Store>,
    pub config: Arc<ConfigService>,
    pub directory: Arc<Directory>,
    /// The folder holding `git-remote-hame`, put first on git's `PATH`.
    pub helpers: PathBuf,
}

impl ProjectSync {
    /// Makes `to`'s copy of `project` match this node's.
    pub(crate) async fn send(&self, project: &str, to: &str) -> Result<Synced, ErrorBody> {
        let projects = self.config.list_projects().await?;
        let project = projects
            .iter()
            .find(|p| p.path == project)
            .map_or_else(|| find_project(&projects, project), Ok)
            .map_err(invalid)?;
        let node = self.directory.node(to).await.map_err(invalid)?;
        let repo = Repo::open(&project.path, &self.helpers).await?;

        let offer = ProjectReceive {
            project: project.id,
            name: file_name(&project.path),
            branch: repo.branch().await,
            head: repo.head().await?,
            worktree: repo.write_worktree().await?,
        };
        let connection = self
            .endpoint
            .connect(node, CONTROL_ALPN)
            .await
            .map_err(|e| unavailable(format!("reaching {to}: {e}")))?;
        let (send, recv) = connection
            .open_bi()
            .await
            .map_err(|e| unavailable(e.to_string()))?;
        let client = client::Client::<Control>::connect(
            tokio::io::join(recv, send),
            &Hello::new::<Control>("node"),
        )
        .await
        .map_err(|e| unavailable(e.to_string()))?;
        let synced = client.call(offer).await;
        connection.close(0u32.into(), b"done");

        synced.map_err(|e| match e {
            client::Error::Remote(body) => body,
            e => unavailable(e.to_string()),
        })
    }

    /// Makes this node's copy match what `from` offers, making the copy if there's none.
    pub(crate) async fn receive(
        &self,
        from: DeviceKey,
        offer: ProjectReceive,
    ) -> Result<Synced, ErrorBody> {
        let url = format!("hame://{from}/{}", offer.project);
        let remote = remote_name(&self.directory.name(from).await.unwrap_or_default());
        let projects = self.config.list_projects().await?;
        let copy = projects.iter().find(|p| p.id == offer.project).cloned();

        let (repo, first_copy) = match &copy {
            Some(project) => (self.check_unchanged(project).await?, false),
            None => (
                self.clone_into_workspace(&offer, &url, &remote).await?,
                true,
            ),
        };
        repo.fetch(&remote, &url).await?;
        repo.apply(&offer).await?;

        let tree = repo.tree_of(&offer.worktree).await?;
        let (id, head, path) = (offer.project, offer.head.clone(), repo.dir.clone());
        self.store
            .write(move |w| {
                if first_copy {
                    w.projects().add_copy(&path, id)?;
                }
                w.projects().set_last_write(id, &head, &tree)
            })
            .await?;

        Ok(Synced {
            path: repo.dir,
            first_copy,
        })
    }

    /// The copy, if it's as hame last wrote it.
    async fn check_unchanged(&self, project: &ProjectInfo) -> Result<Repo, ErrorBody> {
        let repo = Repo::open(&project.path, &self.helpers).await?;
        let id = project.id;
        let Some((head, tree)) = self
            .store
            .read(move |r| r.projects().last_write(id))
            .await?
        else {
            return Err(conflict(format!(
                "{} wasn't written by a sync, so it won't be overwritten",
                project.path
            )));
        };

        if repo.head().await? != head || repo.worktree_tree().await? != tree {
            return Err(conflict(format!(
                "{} changed since the last sync (new commits or edits); commit there and \
                 fetch instead, so nothing is lost",
                project.path
            )));
        }

        Ok(repo)
    }

    /// Clones the source into this node's default workspace, under the project's name.
    async fn clone_into_workspace(
        &self,
        offer: &ProjectReceive,
        url: &str,
        remote: &str,
    ) -> Result<Repo, ErrorBody> {
        let workspaces = self.config.list_workspaces();
        let workspace = workspaces.first().ok_or_else(|| {
            invalid("this node has no workspace for a copy to land in; add one first")
        })?;
        let dest = Path::new(&workspace.path).join(&offer.name);
        if dest.exists() {
            return Err(conflict(format!(
                "{} already exists and isn't this project; nothing was written",
                dest.display()
            )));
        }

        let dest = dest.display().to_string();
        git(Path::new(&workspace.path), &self.helpers)
            .args(&["clone", "-q", "--origin", remote, url, &dest])
            .run()
            .await?;

        Ok(Repo {
            dir: dest,
            helpers: self.helpers.clone(),
        })
    }
}

/// A git repo that is a project's folder.
struct Repo {
    dir: String,
    helpers: PathBuf,
}

impl Repo {
    /// The repo at `dir`, which must be its top folder.
    async fn open(dir: &str, helpers: &Path) -> Result<Self, ErrorBody> {
        let repo = Self {
            dir: dir.to_string(),
            helpers: helpers.to_path_buf(),
        };
        let top = repo
            .git(&["rev-parse", "--show-toplevel"])
            .await
            .map_err(|_| {
                invalid(format!(
                    "{dir} isn't a git repo; only git repos sync so far"
                ))
            })?;
        if dunce::canonicalize(&top).ok() != dunce::canonicalize(dir).ok() {
            return Err(invalid(format!(
                "{dir} is inside the git repo at {top}, not its top"
            )));
        }

        Ok(repo)
    }

    async fn head(&self) -> Result<String, ErrorBody> {
        self.git(&["rev-parse", "HEAD"])
            .await
            .map_err(|_| invalid(format!("{} has no commits yet", self.dir)))
    }

    async fn branch(&self) -> Option<String> {
        self.git(&["symbolic-ref", "-q", "--short", "HEAD"])
            .await
            .ok()
    }

    /// The tree of the working tree as it is: tracked changes and new files, ignores
    /// respected. Written through a temporary index, so yours is untouched.
    async fn worktree_tree(&self) -> Result<String, ErrorBody> {
        let index = self.git(&["rev-parse", "--git-path", "hame-index"]).await?;
        let index = Path::new(&self.dir).join(index);
        let _ = std::fs::remove_file(&index);

        let tree = async {
            let with_index = |args: &[&str]| {
                let mut command = git(Path::new(&self.dir), &self.helpers);
                command.0.env("GIT_INDEX_FILE", &index).args(args);
                command
            };
            if self.head().await.is_ok() {
                with_index(&["read-tree", "HEAD"]).run().await?;
            }
            with_index(&["add", "-A"]).run().await?;
            with_index(&["write-tree"]).run().await
        }
        .await;
        let _ = std::fs::remove_file(&index);

        tree
    }

    /// Commits the working tree on top of HEAD under [`WORKTREE_REF`].
    async fn write_worktree(&self) -> Result<String, ErrorBody> {
        let (tree, head) = (self.worktree_tree().await?, self.head().await?);
        let commit = git(Path::new(&self.dir), &self.helpers)
            .args(&[
                "commit-tree",
                &tree,
                "-p",
                &head,
                "-m",
                "hame: working tree",
            ])
            .run()
            .await?;
        self.git(&["update-ref", WORKTREE_REF, &commit]).await?;

        Ok(commit)
    }

    /// Fetches the source's branches and working tree commit.
    async fn fetch(&self, remote: &str, url: &str) -> Result<(), ErrorBody> {
        if self.git(&["remote", "get-url", remote]).await.is_err() {
            self.git(&["remote", "add", remote, url]).await?;
        }
        let branches = format!("+refs/heads/*:refs/remotes/{remote}/*");
        let worktree = format!("+{WORKTREE_REF}:{INCOMING_REF}");

        self.git(&["fetch", "-q", remote, &branches, &worktree])
            .await
            .map(|_| ())
    }

    /// Puts the source's working tree on disk, then its branch and commit as HEAD, leaving
    /// the working tree's changes uncommitted as they were on the source.
    async fn apply(&self, offer: &ProjectReceive) -> Result<(), ErrorBody> {
        // From an index matching the disk, so files the last sync wrote and the source has
        // since deleted are removed too.
        let current = self.worktree_tree().await?;
        self.git(&["read-tree", "--reset", &current]).await?;
        self.git(&["read-tree", "--reset", "-u", &offer.worktree])
            .await?;

        match &offer.branch {
            Some(branch) => {
                let branch = format!("refs/heads/{branch}");
                self.git(&["update-ref", &branch, &offer.head]).await?;
                self.git(&["symbolic-ref", "HEAD", &branch]).await?;
            }
            None => {
                self.git(&["update-ref", "--no-deref", "HEAD", &offer.head])
                    .await?;
            }
        }
        self.git(&["reset", "-q"]).await.map(|_| ())
    }

    async fn tree_of(&self, commit: &str) -> Result<String, ErrorBody> {
        self.git(&["rev-parse", &format!("{commit}^{{tree}}")])
            .await
    }

    async fn git(&self, args: &[&str]) -> Result<String, ErrorBody> {
        git(Path::new(&self.dir), &self.helpers)
            .args(args)
            .run()
            .await
    }
}

/// A git command in `dir` that finds `git-remote-hame`, never prompts, and writes as hame:
/// its commits never leave hame's own refs, and its reflog entries are hame's doing.
/// Without an identity, git guesses an email from the host name, and that lookup can take
/// 5 s (measured, mDNS timing out).
fn git(dir: &Path, helpers: &Path) -> Git {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(helpers.to_path_buf()).chain(std::env::split_paths(&path)),
    )
    .expect("PATH entries join");
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .env("PATH", path)
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true);
    for (key, value) in [
        ("GIT_AUTHOR_NAME", "hame"),
        ("GIT_AUTHOR_EMAIL", "hame@localhost"),
        ("GIT_COMMITTER_NAME", "hame"),
        ("GIT_COMMITTER_EMAIL", "hame@localhost"),
    ] {
        command.env(key, value);
    }

    Git(command)
}

struct Git(Command);

impl Git {
    fn args(mut self, args: &[&str]) -> Self {
        self.0.args(args);
        self
    }

    /// Runs it; its trimmed output, or its error message.
    async fn run(mut self) -> Result<String, ErrorBody> {
        let output = self
            .0
            .output()
            .await
            .map_err(|e| unavailable(format!("running git: {e}")))?;
        if !output.status.success() {
            let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("git: {message}"),
            ));
        }

        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }
}

/// A git remote name for a node: its name with anything git rejects replaced.
fn remote_name(node: &str) -> String {
    let name: String = node
        .chars()
        .map(
            |c| match c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                true => c,
                false => '-',
            },
        )
        .collect();

    match name.is_empty() {
        true => "hame".into(),
        false => name,
    }
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn invalid(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::InvalidParams, message)
}

fn conflict(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::Conflict, message)
}

fn unavailable(message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(ErrorCode::Unavailable, message)
}
