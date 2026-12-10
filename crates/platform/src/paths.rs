//! Where hame keeps its files: the XDG layout on Linux and macOS (D51), the app data
//! folders on Windows, and a `HAME_HOME` override that puts everything in one folder.
//!
//! Resolution is pure: callers pass an environment lookup, so tests don't touch the real
//! environment.

use std::path::{Path, PathBuf};

use crate::socket::SocketPath;

const APP: &str = "hame";

/// Folders hame uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Config and the global `AGENTS.md`.
    pub config: PathBuf,
    /// Session databases, blobs, installed versions.
    pub data: PathBuf,
    /// Logs.
    pub state: PathBuf,
    pub cache: PathBuf,
    /// The daemon socket and lock. Must be private to the user.
    pub runtime: PathBuf,
    /// Per-session temporary folders: scratchpads and background command output.
    pub temp: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PathsError {
    #[error(
        "cannot find the user's folders: set HOME (APPDATA, LOCALAPPDATA and TEMP on Windows) or HAME_HOME"
    )]
    NoHome,
}

impl Paths {
    /// Resolves folders from the process environment.
    pub fn from_env() -> Result<Self, PathsError> {
        Self::resolve(|key| std::env::var_os(key).map(PathBuf::from))
    }

    /// Every folder under `root`, the layout `HAME_HOME` gives.
    pub fn in_folder(root: &Path) -> Self {
        Self {
            config: root.join("config"),
            data: root.join("data"),
            state: root.join("state"),
            cache: root.join("cache"),
            runtime: root.join("run"),
            temp: root.join("tmp"),
        }
    }

    /// Resolves folders using `lookup` to read environment variables: everything under
    /// `HAME_HOME` when it's set, otherwise the platform's usual places. Tests pass their
    /// own lookup, since they can't safely change the process environment.
    fn resolve(lookup: impl Fn(&str) -> Option<PathBuf>) -> Result<Self, PathsError> {
        let env = Env(lookup);

        if let Some(root) = env.var("HAME_HOME") {
            return Ok(Self::in_folder(&root));
        }

        if cfg!(windows) {
            Self::windows(&env)
        } else {
            Self::xdg(&env)
        }
    }

    /// The XDG layout on Linux and macOS (D51).
    fn xdg<F: Fn(&str) -> Option<PathBuf>>(env: &Env<F>) -> Result<Self, PathsError> {
        let home = env.var("HOME").ok_or(PathsError::NoHome)?;
        let state = env
            .base("XDG_STATE_HOME", home.join(".local/state"))
            .join(APP);
        // On Linux the runtime folder is per-login and private; elsewhere fall back to state.
        let runtime = if cfg!(target_os = "linux") {
            env.var("XDG_RUNTIME_DIR")
                .filter(|p| p.is_absolute())
                .map(|p| p.join(APP))
                .unwrap_or_else(|| state.join("run"))
        } else {
            state.join("run")
        };
        // Like Claude Code's `/tmp/claude-<user>`: one folder per user in the system's temp
        // folder.
        let temp = env
            .base("TMPDIR", PathBuf::from("/tmp"))
            .join(env.temp_name(&["USER", "LOGNAME"]));

        Ok(Self {
            config: env.base("XDG_CONFIG_HOME", home.join(".config")).join(APP),
            data: env
                .base("XDG_DATA_HOME", home.join(".local/share"))
                .join(APP),
            state,
            cache: env.base("XDG_CACHE_HOME", home.join(".cache")).join(APP),
            runtime,
            temp,
        })
    }

    /// The Windows layout: config in the roaming app data folder, which follows the user
    /// between machines; everything else in the local one.
    fn windows<F: Fn(&str) -> Option<PathBuf>>(env: &Env<F>) -> Result<Self, PathsError> {
        let roaming = env.var("APPDATA").ok_or(PathsError::NoHome)?.join(APP);
        let local = env.var("LOCALAPPDATA").ok_or(PathsError::NoHome)?.join(APP);
        let state = local.join("state");
        let temp = env
            .var("TEMP")
            .or_else(|| env.var("TMP"))
            .ok_or(PathsError::NoHome)?
            .join(env.temp_name(&["USERNAME"]));

        Ok(Self {
            config: roaming,
            data: local.join("data"),
            runtime: state.join("run"),
            state,
            cache: local.join("cache"),
            temp,
        })
    }

    /// A session's temporary folder (its scratchpad and command output live inside).
    pub fn session_temp(&self, session: &str) -> PathBuf {
        self.temp.join(session)
    }

    /// Where a session's commands write their output, one file per command.
    pub fn session_tasks(&self, session: &str) -> PathBuf {
        self.session_temp(session).join("tasks")
    }

    /// A session's private state, out of agents' reach: its shell snapshot and the folder
    /// each command ended in.
    pub fn session_state(&self, session: &str) -> PathBuf {
        self.state.join("sessions").join(session)
    }

    /// The sessions a daemon paused for a restart, for the next one to continue.
    pub fn paused_sessions(&self) -> PathBuf {
        self.data.join("paused-sessions.json")
    }

    /// Where sessions' large tool results are kept, one folder per session.
    pub fn results(&self) -> PathBuf {
        self.data.join("sessions")
    }

    /// Where a session's large tool results are kept.
    pub fn session_results(&self, session: &str) -> PathBuf {
        self.results().join(session)
    }

    pub fn socket(&self) -> SocketPath {
        SocketPath::new(self.runtime.join("daemon.sock"))
    }

    pub fn lock(&self) -> PathBuf {
        self.runtime.join("daemon.lock")
    }

    /// Attachments, as files named by their hash (docs/architecture/event-log.md).
    pub fn blobs(&self) -> PathBuf {
        self.data.join("blobs")
    }

    /// The `@` picker's record of recently used files (an LMDB database).
    pub fn frecency(&self) -> PathBuf {
        self.data.join("frecency")
    }

    /// This device's admin key, encrypted with a passphrase; held by clients, never the
    /// daemon (docs/architecture/identity.md).
    pub fn admin_key(&self) -> PathBuf {
        self.data.join("admin-key")
    }

    /// `git-remote-hame`, a link to the hame binary that git runs for `hame://` remotes
    /// (docs/architecture/projects.md#how-a-sync-works).
    pub fn git_helper(&self) -> PathBuf {
        let name = format!("git-remote-hame{}", std::env::consts::EXE_SUFFIX);
        self.data.join("bin").join(name)
    }

    /// The daemon's SQLite database: session event logs and derived tables.
    pub fn database(&self) -> PathBuf {
        self.data.join("hame.db")
    }

    pub fn daemon_log(&self) -> PathBuf {
        self.state.join("daemon.log")
    }

    /// Where local clients ask the daemon for a pipe to another of your nodes.
    pub fn tunnel_socket(&self) -> SocketPath {
        SocketPath::new(self.runtime.join("tunnel.sock"))
    }

    /// The process supervisor's socket and lock, next to the daemon's.
    pub fn supervisor_socket(&self) -> SocketPath {
        SocketPath::new(self.runtime.join("supervisor.sock"))
    }

    pub fn supervisor_lock(&self) -> PathBuf {
        self.runtime.join("supervisor.lock")
    }

    pub fn supervisor_log(&self) -> PathBuf {
        self.state.join("supervisor.log")
    }

    /// One folder per command the supervisor runs: its output, metadata and exit status.
    pub fn processes(&self) -> PathBuf {
        self.state.join("processes")
    }
}

/// The environment variables folders are worked out from.
struct Env<F>(F);

impl<F: Fn(&str) -> Option<PathBuf>> Env<F> {
    /// A variable's value. An empty one counts as unset, since `export HAME_HOME=` is a
    /// common way to clear one.
    fn var(&self, key: &str) -> Option<PathBuf> {
        (self.0)(key).filter(|value| !value.as_os_str().is_empty())
    }

    /// The folder `key` names if it's absolute, else `fallback`: the XDG spec says relative
    /// values are ignored.
    fn base(&self, key: &str, fallback: PathBuf) -> PathBuf {
        self.var(key)
            .filter(|path| path.is_absolute())
            .unwrap_or(fallback)
    }

    /// The per-user folder name in the system's temp folder, from the first of `keys` set.
    fn temp_name(&self, keys: &[&str]) -> String {
        let user = keys
            .iter()
            .find_map(|key| self.var(key))
            .map_or_else(|| "user".into(), |user| user.to_string_lossy().into_owned());

        format!("{APP}-{user}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn resolve(vars: &[(&str, &str)]) -> Result<Paths, PathsError> {
        let map: HashMap<String, PathBuf> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), PathBuf::from(v)))
            .collect();
        Paths::resolve(|k| map.get(k).cloned())
    }

    #[cfg(not(windows))]
    #[test]
    fn xdg_variables_move_hame_folders() {
        let p = resolve(&[
            ("HOME", "/home/u"),
            ("XDG_CONFIG_HOME", "/cfg"),
            ("XDG_DATA_HOME", "/data"),
        ])
        .unwrap();
        assert_eq!(p.config, PathBuf::from("/cfg/hame"));
        assert_eq!(p.data, PathBuf::from("/data/hame"));
    }

    #[cfg(not(windows))]
    #[test]
    fn a_relative_xdg_variable_is_ignored() {
        let p = resolve(&[("HOME", "/home/u"), ("XDG_CONFIG_HOME", "relative")]).unwrap();
        assert_eq!(p.config, PathBuf::from("/home/u/.config/hame"));
    }

    #[test]
    fn hame_home_puts_everything_in_one_folder() {
        let p = resolve(&[("HOME", "/home/u"), ("HAME_HOME", "/h")]).unwrap();
        assert_eq!(p.socket().as_path(), PathBuf::from("/h/run/daemon.sock"));
        assert_eq!(p.lock(), PathBuf::from("/h/run/daemon.lock"));
        assert_eq!(p.config, PathBuf::from("/h/config"));
        assert_eq!(p.temp, PathBuf::from("/h/tmp"));
    }

    #[cfg(not(windows))]
    #[test]
    fn users_sharing_a_machine_get_separate_temp_folders() {
        let p = resolve(&[("HOME", "/home/u"), ("USER", "u"), ("TMPDIR", "/var/tmp/x")]).unwrap();
        assert_eq!(p.temp, PathBuf::from("/var/tmp/x/hame-u"));
        assert_eq!(p.session_temp("s1"), PathBuf::from("/var/tmp/x/hame-u/s1"));
    }

    #[cfg(not(windows))]
    #[test]
    fn an_empty_variable_counts_as_unset() {
        let p = resolve(&[("HOME", "/home/u"), ("HAME_HOME", "")]).unwrap();
        assert_eq!(p.config, PathBuf::from("/home/u/.config/hame"));
    }

    #[test]
    fn no_home_is_an_error_not_a_guess() {
        assert_eq!(resolve(&[]).unwrap_err(), PathsError::NoHome);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn on_linux_the_socket_lives_in_the_private_runtime_dir() {
        let p = resolve(&[("HOME", "/home/u"), ("XDG_RUNTIME_DIR", "/run/user/1000")]).unwrap();
        assert_eq!(
            p.socket().as_path(),
            PathBuf::from("/run/user/1000/hame/daemon.sock")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn elsewhere_the_socket_lives_in_state() {
        let p = resolve(&[("HOME", "/Users/u"), ("XDG_RUNTIME_DIR", "/ignored")]).unwrap();
        assert_eq!(
            p.socket().as_path(),
            PathBuf::from("/Users/u/.local/state/hame/run/daemon.sock")
        );
    }

    /// Windows has no `HOME`; hame must still find its folders there.
    #[cfg(windows)]
    #[test]
    fn windows_finds_its_folders_without_home() {
        let p = resolve(&[
            ("APPDATA", r"C:\Users\u\AppData\Roaming"),
            ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
            ("TEMP", r"C:\Users\u\AppData\Local\Temp"),
            ("USERNAME", "u"),
        ])
        .unwrap();

        assert_eq!(p.config, PathBuf::from(r"C:\Users\u\AppData\Roaming\hame"));
        assert_eq!(p.data, PathBuf::from(r"C:\Users\u\AppData\Local\hame\data"));
        assert_eq!(
            p.temp,
            PathBuf::from(r"C:\Users\u\AppData\Local\Temp\hame-u")
        );
    }
}
