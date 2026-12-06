//! The shell commands run in, and each session's snapshot of it: the user's rc file sourced
//! once in a login shell, its options, functions, aliases and exported environment saved so
//! every command can load them without starting a login shell (D85).

use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hame_platform::fs::PrivatePath;
use hame_platform::paths::Paths;
use hame_platform::process::{ProcessGroup, Signal};
use hame_proto::control::session::SessionId;
use hame_shell::{SearchPath, Shell};
use tokio::sync::OnceCell;
use tracing::{info, warn};

/// How long the user's profile gets to load for a snapshot (Codex uses the same).
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);

/// Set by the last line of a snapshot, so loading one proves the whole file ran.
const SNAPSHOT_DONE: &str = "__hame_snapshot_done";

/// Folders searched for zsh and bash after `PATH`, as Claude Code does.
const USUAL_FOLDERS: [&str; 4] = ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"];

/// The shell commands run in: bash or zsh, the only shells permission checks can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginShell {
    pub path: PathBuf,
    pub kind: Shell,
}

impl LoginShell {
    /// `shell` (the `SHELL` value) when it's bash or zsh, otherwise zsh, then bash, from
    /// `path` (the `PATH` value) or the usual folders. `None` when neither is installed.
    pub fn find(shell: Option<&str>, path: &OsStr) -> Option<Self> {
        let login = shell.and_then(|shell| {
            let kind = Shell::from_path(shell)?;
            Some(Self {
                path: PathBuf::from(shell),
                kind,
            })
        });
        let folders: Vec<PathBuf> = std::env::split_paths(path)
            .filter(|dir| dir.is_absolute())
            .chain(USUAL_FOLDERS.map(PathBuf::from))
            .collect();
        let installed = [("zsh", Shell::Zsh), ("bash", Shell::Bash)]
            .into_iter()
            .flat_map(|(name, kind)| {
                folders.iter().map(move |dir| Self {
                    path: dir.join(name),
                    kind,
                })
            });

        login
            .into_iter()
            .chain(installed)
            .find(|shell| shell.runs())
    }

    /// Whether the file is there and executable.
    fn runs(&self) -> bool {
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.is_file() && meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            meta.is_file()
        }
    }

    /// Prints the snapshot to the file named by `HAME_SNAPSHOT`, after sourcing the rc
    /// file a non-interactive login shell skips. The profile's own output is discarded.
    fn capture_script(&self) -> String {
        let capture = match self.kind {
            Shell::Zsh => {
                r#"__hame_out=$HAME_SNAPSHOT
unset HAME_SNAPSHOT
rc="${ZDOTDIR:-$HOME}/.zshrc"
[ -r "$rc" ] && . "$rc" </dev/null >/dev/null 2>&1
{
  print -r -- 'unalias -a 2>/dev/null'
  typeset -f
  setopt | sed 's/^/setopt /'
  alias -L
  export -p
} >"$__hame_out""#
            }
            Shell::Bash => {
                r#"__hame_out=$HAME_SNAPSHOT
unset HAME_SNAPSHOT
[ -r "$HOME/.bashrc" ] && . "$HOME/.bashrc" </dev/null >/dev/null 2>&1
{
  echo 'unalias -a 2>/dev/null'
  declare -f
  shopt -p
  alias -p
  export -p
} >"$__hame_out""#
            }
        };

        format!("{capture}\necho '{SNAPSHOT_DONE}=1' >>\"$__hame_out\"\nprintf %s \"$PATH\"")
    }

    /// The script a command runs as: load the snapshot, start in `dir`, run `command`,
    /// record the folder it ended in to `cwd_file`, and exit with its status.
    pub(crate) fn wrapper(
        &self,
        snapshot: Option<&Path>,
        dir: &Path,
        command: &str,
        cwd_file: &Path,
    ) -> String {
        let mut script = String::new();
        if let Some(snapshot) = snapshot {
            script.push_str(&format!(
                ". {} >/dev/null 2>&1\n",
                quote(&snapshot.display().to_string())
            ));
        }
        if self.kind == Shell::Bash {
            // Aliases from the snapshot apply to the eval'd command.
            script.push_str("shopt -s expand_aliases 2>/dev/null\n");
        }
        script.push_str(&format!(
            "cd -- {} || exit\neval {}\n__hame_status=$?\npwd -P >{} 2>/dev/null\nexit $__hame_status\n",
            quote(&dir.display().to_string()),
            quote(command),
            quote(&cwd_file.display().to_string()),
        ));

        script
    }

    /// Takes a snapshot into `file`, returning the `PATH` it ends with.
    async fn snapshot(&self, file: &Path, home: &Path) -> Result<String, String> {
        let mut command = tokio::process::Command::new(&self.path);
        command
            .args(["-l", "-c", &self.capture_script()])
            .env("HOME", home)
            .env("HAME_SNAPSHOT", file)
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        // Its own process group, out of any terminal's foreground: a profile that reads
        // from the terminal stops instead of stealing input, and the timeout stops it.
        #[cfg(unix)]
        command.process_group(0);

        let child = command
            .spawn()
            .map_err(|e| format!("couldn't start {}: {e}", self.path.display()))?;
        let group = child.id().map(|pid| ProcessGroup { pid });
        let output = match tokio::time::timeout(SNAPSHOT_TIMEOUT, child.wait_with_output()).await {
            Ok(output) => output.map_err(|e| format!("couldn't run your shell: {e}"))?,
            Err(_) => {
                if let Some(group) = group {
                    let _ = group.signal(Signal::Kill);
                }
                return Err(format!(
                    "your shell profile took longer than {}s to load",
                    SNAPSHOT_TIMEOUT.as_secs()
                ));
            }
        };
        if !output.status.success() {
            return Err(format!(
                "your shell profile failed to load ({})",
                output.status
            ));
        }
        self.check(file, home).await?;

        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Loads a snapshot in a plain shell, as each command will, and checks it ran to its
    /// last line.
    async fn check(&self, file: &Path, home: &Path) -> Result<(), String> {
        let script = format!(
            ". {} >/dev/null 2>&1\n[ -n \"${SNAPSHOT_DONE}\" ]",
            quote(&file.display().to_string())
        );
        let mut command = tokio::process::Command::new(&self.path);
        command
            .args(["-c", &script])
            .env("HOME", home)
            .current_dir(home)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);

        match tokio::time::timeout(SNAPSHOT_TIMEOUT, command.status()).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(_)) => Err("the snapshot of your shell didn't load cleanly".into()),
            Ok(Err(e)) => Err(format!("couldn't run your shell: {e}")),
            Err(_) => Err("loading the snapshot of your shell timed out".into()),
        }
    }
}

/// What a session's commands run with.
#[derive(Debug)]
pub(crate) struct SessionShell {
    /// `None` when the snapshot failed: commands then run in the daemon's environment.
    pub snapshot: Option<PathBuf>,
    /// Where commands find programs, for permission checks.
    pub search_path: SearchPath,
    /// Why there's no snapshot, said once in a command's result.
    pub problem: Mutex<Option<String>>,
}

/// Every session's shell, snapshotted on first use and reused until the file is gone.
#[derive(Debug)]
pub(crate) struct Shells {
    login: Option<LoginShell>,
    paths: Paths,
    home: PathBuf,
    /// The daemon's own `PATH`, for sessions without a snapshot.
    pub fallback: SearchPath,
    sessions: Mutex<HashMap<SessionId, Arc<OnceCell<Arc<SessionShell>>>>>,
}

impl Shells {
    pub(crate) fn new(
        login: Option<LoginShell>,
        paths: Paths,
        home: PathBuf,
        fallback: SearchPath,
    ) -> Self {
        Self {
            login,
            paths,
            home,
            fallback,
            sessions: Mutex::new(HashMap::new()),
        }
    }

    /// The shell commands run in. Commands come only from the Bash tool, which exists only
    /// when a login shell was found.
    pub(crate) fn login(&self) -> &LoginShell {
        self.login
            .as_ref()
            .expect("commands run only where a login shell was found")
    }

    /// The kind of shell commands are parsed as, if there is one.
    pub(crate) fn kind(&self) -> Option<Shell> {
        self.login.as_ref().map(|login| login.kind)
    }

    /// The session's shell, taking its snapshot on first use.
    pub(crate) async fn session(&self, session: SessionId) -> Arc<SessionShell> {
        let cell = Arc::clone(
            self.sessions
                .lock()
                .expect("shells poisoned")
                .entry(session)
                .or_default(),
        );

        Arc::clone(cell.get_or_init(|| self.load(session)).await)
    }

    /// The snapshot a previous daemon took, or a new one.
    async fn load(&self, session: SessionId) -> Arc<SessionShell> {
        let dir = self.paths.session_state(&session.to_string());
        let (file, path_file) = (dir.join("shell-snapshot"), dir.join("shell-path"));
        if let (true, Ok(path)) = (file.exists(), std::fs::read_to_string(&path_file)) {
            return Arc::new(self.with_snapshot(file, &path));
        }

        let taken = match dir.create_private_dir() {
            Ok(()) => self.login().snapshot(&file, &self.home).await,
            Err(e) => Err(format!("couldn't create {}: {e}", dir.display())),
        };
        let path = taken.and_then(|path| {
            path_file
                .write_private_atomic(path.as_bytes())
                .map(|()| path)
                .map_err(|e| format!("couldn't write {}: {e}", path_file.display()))
        });
        match path {
            Ok(path) => {
                info!(%session, "took a shell snapshot");
                Arc::new(self.with_snapshot(file, &path))
            }
            Err(problem) => {
                warn!(%session, problem, "no shell snapshot; commands use the daemon's environment");
                let _ = std::fs::remove_file(&file);
                Arc::new(SessionShell {
                    snapshot: None,
                    search_path: self.fallback.clone(),
                    problem: Mutex::new(Some(problem)),
                })
            }
        }
    }

    fn with_snapshot(&self, file: PathBuf, path: &str) -> SessionShell {
        SessionShell {
            snapshot: Some(file),
            search_path: SearchPath::new(path.as_ref()),
            problem: Mutex::new(None),
        }
    }
}

/// `text` as one single-quoted shell word.
pub(crate) fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}
