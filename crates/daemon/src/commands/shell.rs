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

use super::powershell::{PowerShell, PowerShellExe};
use tokio::sync::OnceCell;
use tracing::{info, warn};

/// How long the user's profile gets to load for a snapshot (Codex uses the same).
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);

/// Set by the last line of a snapshot, so loading one proves the whole file ran.
const SNAPSHOT_DONE: &str = "__hame_snapshot_done";

/// Folders searched for zsh and bash after `PATH`, as Claude Code does.
#[cfg(unix)]
const USUAL_FOLDERS: [&str; 4] = ["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"];

/// Git Bash's standard installs, as Claude Code checks them.
#[cfg(windows)]
const GIT_BASH_FOLDERS: [&str; 2] = [
    r"C:\Program Files\Git\bin\bash.exe",
    r"C:\Program Files (x86)\Git\bin\bash.exe",
];

/// The shell commands run in: bash or zsh, the only shells permission checks can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginShell {
    pub path: PathBuf,
    pub kind: Shell,
}

impl LoginShell {
    /// `shell` (the `SHELL` value) when it's bash or zsh, otherwise zsh, then bash, from
    /// `path` (the `PATH` value) or the usual folders. `None` when neither is installed.
    #[cfg(unix)]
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

    /// Git Bash, as Claude Code finds it: `configured` (from the global config), else the
    /// standard install folders, else the `bash.exe` beside the `git.exe` on `path`. `None`
    /// when it isn't installed.
    #[cfg(windows)]
    pub fn find(configured: Option<&Path>, path: &OsStr) -> Option<Self> {
        let standard = GIT_BASH_FOLDERS.map(PathBuf::from);
        let beside_git = std::env::split_paths(path)
            .map(|dir| dir.join("git.exe"))
            .find(|git| git.is_file())
            .and_then(|git| Some(git.parent()?.parent()?.join("bin").join("bash.exe")));

        configured
            .map(Path::to_path_buf)
            .into_iter()
            .chain(standard)
            .chain(beside_git)
            .map(|path| Self {
                path,
                kind: Shell::Bash,
            })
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
    /// file a non-interactive login shell skips, then prints `PATH`. The profile's own
    /// output is discarded.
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

        format!("{capture}\necho '{SNAPSHOT_DONE}=1' >>\"$__hame_out\"\nprintf %s \"$PATH\"\n")
    }

    /// Loads the snapshot named by `HAME_SNAPSHOT` and fails unless it ran to its last line.
    fn check_script(&self) -> String {
        format!(". \"$HAME_SNAPSHOT\" >/dev/null 2>&1\n[ -n \"${SNAPSHOT_DONE}\" ]\n")
    }

    /// What every command runs as: load the snapshot (`HAME_SNAPSHOT`, if set), start in
    /// `HAME_DIR`, run `HAME_COMMAND`, record the folder it ended in to `HAME_CWD_FILE`,
    /// and exit with its status. The variables are gone before the command runs.
    fn wrapper_script(&self) -> String {
        let mut script = String::from(
            r#"__hame_command=$HAME_COMMAND
__hame_dir=$HAME_DIR
__hame_cwd=$HAME_CWD_FILE
__hame_snapshot=$HAME_SNAPSHOT
unset HAME_COMMAND HAME_DIR HAME_CWD_FILE HAME_SNAPSHOT
if [ -n "$__hame_snapshot" ]; then . "$__hame_snapshot" >/dev/null 2>&1; fi
"#,
        );
        if self.kind == Shell::Bash {
            // Aliases from the snapshot apply to the eval'd command.
            script.push_str("shopt -s expand_aliases 2>/dev/null\n");
        }
        // Git Bash's `pwd -W` gives the Windows path (`C:/...`), not its own `/c/...`.
        let pwd = if cfg!(windows) { "pwd -W" } else { "pwd -P" };
        script.push_str(&format!(
            "cd -- \"$__hame_dir\" || exit\neval \"$__hame_command\"\n__hame_status=$?\n{pwd} >\"$__hame_cwd\" 2>/dev/null\nexit $__hame_status\n"
        ));

        script
    }
}

/// The scripts a shell runs, written once to the daemon's state folder. They never change:
/// what differs per call comes in environment variables, so nothing is quoted into a
/// command line, which Windows and Git Bash read by different rules.
#[derive(Debug)]
struct Scripts {
    capture: PathBuf,
    check: PathBuf,
    wrapper: PathBuf,
}

impl Scripts {
    fn write(login: &LoginShell, dir: &Path) -> std::io::Result<Self> {
        Ok(Self {
            capture: write_script(dir, "capture", "sh", &login.capture_script())?,
            check: write_script(dir, "check", "sh", &login.check_script())?,
            wrapper: write_script(dir, "wrapper", "sh", &login.wrapper_script())?,
        })
    }
}

/// Writes a script into `dir`, named after its contents, so a running command never has
/// its script replaced under it.
pub(crate) fn write_script(
    dir: &Path,
    name: &str,
    extension: &str,
    text: &str,
) -> std::io::Result<PathBuf> {
    use std::hash::{Hash, Hasher};

    dir.create_private_dir()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    let file = dir.join(format!("{name}-{:016x}.{extension}", hasher.finish()));
    if !file.exists() {
        file.write_private_atomic(text.as_bytes())?;
    }

    Ok(file)
}

/// A shell's process for a snapshot: no window on Windows, and its own process group (a
/// job on Windows) so a timeout stops everything the profile started. Out of any
/// terminal's foreground, a profile that reads from the terminal stops instead of
/// stealing input.
fn snapshot_command(program: &Path, script: &Path, login: bool) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    if login {
        command.arg("-l");
    }
    command
        .arg(script)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(hame_platform::process::CREATE_NO_WINDOW);

    command
}

/// Starts a snapshot process in a group a timeout can stop whole.
fn start_grouped(
    command: &mut tokio::process::Command,
) -> std::io::Result<(tokio::process::Child, ProcessGroup)> {
    let child = command.spawn()?;
    let group = ProcessGroup {
        pid: child.id().expect("a child just started has a pid"),
    };
    #[cfg(windows)]
    {
        let handle = child.raw_handle().expect("a running child has a handle");
        // SAFETY: `child` owns the handle and outlives the borrow.
        #[allow(unsafe_code)]
        group.adopt(unsafe { std::os::windows::io::BorrowedHandle::borrow_raw(handle) })?;
    }

    Ok((child, group))
}

impl Shells {
    /// Takes a snapshot into `file`, returning the `PATH` it ends with.
    async fn snapshot(&self, file: &Path) -> Result<String, String> {
        let (login, scripts) = self.login();
        let mut command = snapshot_command(&login.path, &scripts.capture, true);
        command
            .env("HOME", &self.home)
            .env("HAME_SNAPSHOT", for_shell(file))
            .current_dir(&self.home)
            .stdout(Stdio::piped());

        let (child, group) = start_grouped(&mut command)
            .map_err(|e| format!("couldn't start {}: {e}", login.path.display()))?;
        let output = match tokio::time::timeout(SNAPSHOT_TIMEOUT, child.wait_with_output()).await {
            Ok(output) => output.map_err(|e| format!("couldn't run your shell: {e}"))?,
            Err(_) => {
                let _ = group.signal(Signal::Kill);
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
        self.check(file).await?;

        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Loads a snapshot in a plain shell, as each command will, and checks it ran to its
    /// last line.
    async fn check(&self, file: &Path) -> Result<(), String> {
        let (login, scripts) = self.login();
        let mut command = snapshot_command(&login.path, &scripts.check, false);
        command
            .env("HOME", &self.home)
            .env("HAME_SNAPSHOT", for_shell(file))
            .current_dir(&self.home)
            .stdout(Stdio::null());

        let (mut child, group) =
            start_grouped(&mut command).map_err(|e| format!("couldn't run your shell: {e}"))?;
        match tokio::time::timeout(SNAPSHOT_TIMEOUT, child.wait()).await {
            Ok(Ok(status)) if status.success() => Ok(()),
            Ok(Ok(_)) => Err("the snapshot of your shell didn't load cleanly".into()),
            Ok(Err(e)) => Err(format!("couldn't run your shell: {e}")),
            Err(_) => {
                let _ = group.signal(Signal::Kill);
                Err("loading the snapshot of your shell timed out".into())
            }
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
    login: Option<(LoginShell, Scripts)>,
    powershell: Option<PowerShell>,
    paths: Paths,
    home: PathBuf,
    /// The daemon's own `PATH`, for sessions without a snapshot.
    pub fallback: SearchPath,
    sessions: Mutex<HashMap<SessionId, Arc<OnceCell<Arc<SessionShell>>>>>,
}

impl Shells {
    /// Writes the shells' scripts to the state folder.
    pub(crate) fn new(
        login: Option<LoginShell>,
        powershell: Option<PowerShellExe>,
        paths: Paths,
        home: PathBuf,
        fallback: SearchPath,
    ) -> std::io::Result<Self> {
        let dir = paths.state.join("scripts");
        let login = match login {
            Some(login) => {
                let scripts = Scripts::write(&login, &dir)?;
                Some((login, scripts))
            }
            None => None,
        };
        let powershell = powershell
            .map(|exe| PowerShell::new(exe, &dir))
            .transpose()?;

        Ok(Self {
            login,
            powershell,
            paths,
            home,
            fallback,
            sessions: Mutex::new(HashMap::new()),
        })
    }

    /// The shell commands run in, and its scripts. Commands come only from the Bash tool,
    /// which exists only when a login shell was found.
    fn login(&self) -> (&LoginShell, &Scripts) {
        let (login, scripts) = self
            .login
            .as_ref()
            .expect("commands run only where a login shell was found");

        (login, scripts)
    }

    /// PowerShell, where it's installed (Windows).
    pub(crate) fn powershell(&self) -> Option<&PowerShell> {
        self.powershell.as_ref()
    }

    /// The kind of shell commands are parsed as, if there is one.
    pub(crate) fn kind(&self) -> Option<Shell> {
        self.login.as_ref().map(|(login, _)| login.kind)
    }

    /// The program and arguments that run a command, and the environment telling the
    /// wrapper what to run, where, and where to record the folder it ends in.
    pub(crate) fn command(
        &self,
        shell: &SessionShell,
        dir: &Path,
        command: &str,
        cwd_file: &Path,
    ) -> (Vec<String>, Vec<(String, String)>) {
        let (login, scripts) = self.login();
        let mut env = vec![
            ("HAME_COMMAND".to_string(), command.to_string()),
            ("HAME_DIR".to_string(), for_shell(dir)),
            ("HAME_CWD_FILE".to_string(), for_shell(cwd_file)),
        ];
        if let Some(snapshot) = &shell.snapshot {
            env.push(("HAME_SNAPSHOT".to_string(), for_shell(snapshot)));
        }

        (
            vec![
                login.path.display().to_string(),
                scripts.wrapper.display().to_string(),
            ],
            env,
        )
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
            Ok(()) => self.snapshot(&file).await,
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
            search_path: SearchPath::new(path),
            problem: Mutex::new(None),
        }
    }
}

/// A path as the shell takes it: on Windows the `C:/...` form Git Bash itself prints.
pub(crate) fn for_shell(path: &Path) -> String {
    let text = path.display().to_string();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text
    }
}
