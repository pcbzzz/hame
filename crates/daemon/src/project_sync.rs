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
        let (repo, head) = Repo::open(&project.path, &self.helpers).await?;

        let (tree, worktree) = repo.write_worktree(&head.commit).await?;
        let offer = ProjectReceive {
            project: project.id,
            name: file_name(&project.path),
            branch: head.branch,
            head: head.commit,
            tree,
            worktree,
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
            Some(project) => {
                let (repo, current) = self.check_unchanged(project).await?;
                repo.fetch(&remote, &url).await?;
                // The checked-out branch is covered by the check; another of that name
                // could hold commits made here.
                if let Some(branch) = &offer.branch
                    && current.branch.as_ref() != Some(branch)
                {
                    repo.check_fast_forward(branch, &offer.head).await?;
                }
                (repo, false)
            }
            None => (
                self.clone_into_workspace(&offer, &url, &remote).await?,
                true,
            ),
        };
        repo.apply(&offer).await?;

        let (id, path) = (offer.project, repo.dir.clone());
        let (head, tree) = (offer.head, offer.tree);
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

    /// The copy and its HEAD, if it's as hame last wrote it. Leaves its scratch index
    /// matching the disk, for [`Repo::apply`].
    async fn check_unchanged(&self, project: &ProjectInfo) -> Result<(Repo, Head), ErrorBody> {
        let (repo, current) = Repo::open(&project.path, &self.helpers).await?;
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

        if current.commit != head || repo.worktree_tree().await? != tree {
            return Err(conflict(format!(
                "{} changed since the last sync (new commits or edits); commit there and \
                 fetch instead, so nothing is lost",
                project.path
            )));
        }

        Ok((repo, current))
    }

    /// Clones the source into this node's default workspace, under the project's name,
    /// fetching its working tree commit too and checking nothing out.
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

        let git_dir = dest.join(".git");
        let worktree = format!("remote.{remote}.fetch=+{WORKTREE_REF}:{INCOMING_REF}");
        let dest = dest.display().to_string();
        git(Path::new(&workspace.path), &self.helpers)
            .args(&[
                "clone",
                "-q",
                "--no-checkout",
                "--origin",
                remote,
                "--config",
                &worktree,
                url,
                &dest,
            ])
            .run()
            .await?;

        Ok(Repo {
            dir: dest,
            helpers: self.helpers.clone(),
            index: git_dir.join("index"),
            scratch: git_dir.join("hame-index"),
        })
    }
}

/// A git repo that is a project's folder.
struct Repo {
    dir: String,
    helpers: PathBuf,

    /// The repo's index, which hame only changes by resetting it to HEAD.
    index: PathBuf,
    /// An index of hame's own for reading and writing the working tree.
    scratch: PathBuf,
}

/// What a repo has checked out.
struct Head {
    commit: String,
    /// `None` when HEAD is detached.
    branch: Option<String>,
}

impl Repo {
    /// The repo at `dir`, which must be its top folder and have a commit, and its HEAD.
    async fn open(dir: &str, helpers: &Path) -> Result<(Self, Head), ErrorBody> {
        let output = git(Path::new(dir), helpers)
            .args(&[
                "rev-parse",
                "--show-toplevel",
                "--git-path",
                "index",
                "--git-path",
                "hame-index",
                "HEAD",
                "--symbolic-full-name",
                "HEAD",
            ])
            .run()
            .await
            .map_err(|_| {
                invalid(format!(
                    "{dir} isn't a git repo with a commit; only those sync so far"
                ))
            })?;
        let [top, index, scratch, commit, symbolic] = output.lines().collect::<Vec<_>>()[..] else {
            return Err(ErrorBody::new(
                ErrorCode::Internal,
                format!("git rev-parse gave {output:?}"),
            ));
        };
        if dunce::canonicalize(top).ok() != dunce::canonicalize(dir).ok() {
            return Err(invalid(format!(
                "{dir} is inside the git repo at {top}, not its top"
            )));
        }

        let repo = Self {
            dir: dir.to_string(),
            helpers: helpers.to_path_buf(),
            index: Path::new(dir).join(index),
            scratch: Path::new(dir).join(scratch),
        };
        let head = Head {
            commit: commit.to_string(),
            branch: symbolic.strip_prefix("refs/heads/").map(str::to_string),
        };

        Ok((repo, head))
    }

    /// The tree of the working tree as it is: tracked changes and new files, ignores
    /// respected. Built in the scratch index, from a copy of the repo's so unchanged files
    /// aren't read again; the scratch index is left matching the disk.
    async fn worktree_tree(&self) -> Result<String, ErrorBody> {
        let _ = std::fs::remove_file(&self.scratch);
        match std::fs::copy(&self.index, &self.scratch) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(unavailable(format!("copying the git index: {e}"))),
        }

        self.scratch_git(&["add", "-A"]).await?;
        self.scratch_git(&["write-tree"]).await
    }

    /// Commits the working tree on top of `head` under [`WORKTREE_REF`]; the tree and
    /// the commit.
    async fn write_worktree(&self, head: &str) -> Result<(String, String), ErrorBody> {
        let tree = self.worktree_tree().await;
        let _ = std::fs::remove_file(&self.scratch);
        let tree = tree?;

        let message = "hame: working tree";
        let commit = self
            .git(&["commit-tree", &tree, "-p", head, "-m", message])
            .await?;
        self.git(&["update-ref", WORKTREE_REF, &commit]).await?;

        Ok((tree, commit))
    }

    /// Fetches the source's branches and working tree commit.
    async fn fetch(&self, remote: &str, url: &str) -> Result<(), ErrorBody> {
        let branches = format!("+refs/heads/*:refs/remotes/{remote}/*");
        let worktree = format!("+{WORKTREE_REF}:{INCOMING_REF}");

        self.git(&["fetch", "-q", url, &branches, &worktree])
            .await
            .map(|_| ())
    }

    /// Refuses unless moving `branch` to `head` loses no commits: it doesn't exist here, or
    /// all it holds is in `head`'s history. `head` must have been fetched.
    async fn check_fast_forward(&self, branch: &str, head: &str) -> Result<(), ErrorBody> {
        let name = format!("refs/heads/{branch}");
        let no_merged = format!("--no-merged={head}");
        let unmerged = self
            .git(&["for-each-ref", "--format=%(refname)", &no_merged, &name])
            .await?;

        // The pattern also matches branches under `name/`.
        match unmerged.lines().any(|r| r == name) {
            true => Err(conflict(format!(
                "{branch} in {} has commits the source's {branch} doesn't; merge them on                  the source, or rename the branch here, so nothing is lost",
                self.dir
            ))),
            false => Ok(()),
        }
    }

    /// Puts the source's working tree on disk, then its branch and commit as HEAD, leaving
    /// the working tree's changes uncommitted as they were on the source. The scratch
    /// index must match the disk, or be absent for a copy with nothing checked out, so
    /// files the source has since deleted are removed too.
    async fn apply(&self, offer: &ProjectReceive) -> Result<(), ErrorBody> {
        let written = self
            .scratch_git(&["read-tree", "--reset", "-u", &offer.worktree])
            .await;
        let _ = std::fs::remove_file(&self.scratch);
        written?;

        match &offer.branch {
            Some(branch) => {
                let branch = format!("refs/heads/{branch}");
                self.git(&["symbolic-ref", "HEAD", &branch]).await?;
            }
            None => {
                self.git(&["update-ref", "--no-deref", "HEAD", &offer.head])
                    .await?;
            }
        }
        // Moves the branch HEAD names and resets the index to it.
        self.git(&["reset", "-q", &offer.head]).await.map(|_| ())
    }

    async fn scratch_git(&self, args: &[&str]) -> Result<String, ErrorBody> {
        let mut command = git(Path::new(&self.dir), &self.helpers);
        command.0.env("GIT_INDEX_FILE", &self.scratch);

        command.args(args).run().await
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
/// Each command starts as few processes as it can, since on Windows each costs about
/// 0.2 s (measured): no automatic maintenance after a fetch, which the user's own git
/// commands still run.
fn git(dir: &Path, helpers: &Path) -> Git {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(helpers.to_path_buf()).chain(std::env::split_paths(&path)),
    )
    .expect("PATH entries join");
    let mut command = Command::new("git");
    command
        .args(["-c", "maintenance.auto=false"])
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
