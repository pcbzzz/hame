//! Where harness keeps its files: the XDG layout on Linux and macOS (D51), with a
//! `HARNESS_HOME` override that puts everything in one folder.
//!
//! Resolution is pure: callers pass an environment lookup, so tests don't touch the real
//! environment.

use std::path::{Path, PathBuf};

const APP: &str = "harness";

/// Variables naming every folder explicitly; all six must be set to take effect.
const EXPLICIT_VARS: [&str; 6] = [
    "HARNESS_CONFIG_DIR",
    "HARNESS_DATA_DIR",
    "HARNESS_STATE_DIR",
    "HARNESS_CACHE_DIR",
    "HARNESS_RUNTIME_DIR",
    "HARNESS_TEMP_DIR",
];

/// Folders harness uses.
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
    #[error("cannot find the home folder: set HOME or HARNESS_HOME")]
    NoHome,
}

impl Paths {
    /// Resolves folders from the process environment.
    pub fn from_env() -> Result<Self, PathsError> {
        Self::resolve(|key| std::env::var_os(key).map(PathBuf::from))
    }

    /// Resolves folders using `env` to look up environment variables.
    pub fn resolve(env: impl Fn(&str) -> Option<PathBuf>) -> Result<Self, PathsError> {
        let non_empty = |key: &str| env(key).filter(|p| !p.as_os_str().is_empty());

        // An exact layout handed down by a parent process (see `Paths::to_env`) wins.
        let explicit: Vec<Option<PathBuf>> = EXPLICIT_VARS.iter().map(|k| non_empty(k)).collect();
        if let [
            Some(config),
            Some(data),
            Some(state),
            Some(cache),
            Some(runtime),
            Some(temp),
        ] = &explicit[..]
        {
            return Ok(Self {
                config: config.clone(),
                data: data.clone(),
                state: state.clone(),
                cache: cache.clone(),
                runtime: runtime.clone(),
                temp: temp.clone(),
            });
        }

        if let Some(root) = non_empty("HARNESS_HOME") {
            return Ok(Self {
                config: root.join("config"),
                data: root.join("data"),
                state: root.join("state"),
                cache: root.join("cache"),
                runtime: root.join("run"),
                temp: root.join("tmp"),
            });
        }

        let home = non_empty("HOME").ok_or(PathsError::NoHome)?;
        let xdg = |key: &str, default: &str| {
            non_empty(key)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(default))
                .join(APP)
        };
        let state = xdg("XDG_STATE_HOME", ".local/state");
        // On Linux the runtime folder is per-login and private; elsewhere fall back to state.
        let runtime = if cfg!(target_os = "linux") {
            non_empty("XDG_RUNTIME_DIR")
                .filter(|p| p.is_absolute())
                .map(|p| p.join(APP))
                .unwrap_or_else(|| state.join("run"))
        } else {
            state.join("run")
        };
        // Like Claude Code's `/tmp/claude-<user>`: one folder per user in the system's temp
        // folder.
        let user = non_empty("USER")
            .or_else(|| non_empty("LOGNAME"))
            .map(|u| u.to_string_lossy().into_owned())
            .unwrap_or_else(|| "user".into());
        let temp = non_empty("TMPDIR")
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join(format!("{APP}-{user}"));
        Ok(Self {
            config: xdg("XDG_CONFIG_HOME", ".config"),
            data: xdg("XDG_DATA_HOME", ".local/share"),
            state,
            cache: xdg("XDG_CACHE_HOME", ".cache"),
            runtime,
            temp,
        })
    }

    /// Environment variables that make a child process use exactly this layout, whatever
    /// its own environment says. Set them when starting the daemon or supervisor.
    pub fn to_env(&self) -> Vec<(&'static str, PathBuf)> {
        let dirs = [
            &self.config,
            &self.data,
            &self.state,
            &self.cache,
            &self.runtime,
            &self.temp,
        ];
        EXPLICIT_VARS
            .iter()
            .zip(dirs)
            .map(|(k, v)| (*k, v.clone()))
            .collect()
    }

    /// A session's temporary folder (its scratchpad and command output live inside).
    pub fn session_temp(&self, session: &str) -> PathBuf {
        self.temp.join(session)
    }

    /// Where sessions' large tool results are kept, one folder per session.
    pub fn results(&self) -> PathBuf {
        self.data.join("sessions")
    }

    /// Where a session's large tool results are kept.
    pub fn session_results(&self, session: &str) -> PathBuf {
        self.results().join(session)
    }

    pub fn socket(&self) -> PathBuf {
        self.runtime.join("daemon.sock")
    }

    pub fn lock(&self) -> PathBuf {
        self.runtime.join("daemon.lock")
    }

    /// The daemon's SQLite database: session event logs and derived tables.
    pub fn database(&self) -> PathBuf {
        self.data.join("harness.db")
    }

    pub fn daemon_log(&self) -> PathBuf {
        self.state.join("daemon.log")
    }

    /// The Windows named pipe name for this layout. Pipes live in their own namespace, so the
    /// name is derived from the socket path with a fixed hash (FNV-1a): daemon and client
    /// must compute the same name even when built by different compiler versions.
    pub fn pipe_name(&self) -> String {
        pipe_name_for(&self.socket())
    }

    /// The process supervisor's socket and lock, next to the daemon's.
    pub fn supervisor_socket(&self) -> PathBuf {
        self.runtime.join("supervisor.sock")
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

/// The Windows named pipe name for a socket path, with a fixed hash (FNV-1a) so every
/// build computes the same name.
pub fn pipe_name_for(socket: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in socket.as_os_str().as_encoded_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("harness-{hash:016x}")
}

/// Longest socket path the OS accepts (`sun_path` minus the trailing NUL).
pub const MAX_SOCKET_PATH_LEN: usize = if cfg!(target_os = "linux") { 107 } else { 103 };

/// Whether `path` fits in a Unix socket address.
pub fn socket_path_fits(path: &Path) -> bool {
    path.as_os_str().len() <= MAX_SOCKET_PATH_LEN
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

    #[test]
    fn defaults_follow_xdg() {
        let p = resolve(&[("HOME", "/home/u")]).unwrap();
        assert_eq!(p.config, PathBuf::from("/home/u/.config/harness"));
        assert_eq!(p.data, PathBuf::from("/home/u/.local/share/harness"));
        assert_eq!(p.state, PathBuf::from("/home/u/.local/state/harness"));
        assert_eq!(p.cache, PathBuf::from("/home/u/.cache/harness"));
        assert_eq!(p.temp, PathBuf::from("/tmp/harness-user"));
        assert_eq!(
            p.daemon_log(),
            PathBuf::from("/home/u/.local/state/harness/daemon.log")
        );
    }

    #[test]
    fn xdg_variables_override_defaults() {
        let p = resolve(&[
            ("HOME", "/home/u"),
            ("XDG_CONFIG_HOME", "/cfg"),
            ("XDG_DATA_HOME", "/data"),
        ])
        .unwrap();
        assert_eq!(p.config, PathBuf::from("/cfg/harness"));
        assert_eq!(p.data, PathBuf::from("/data/harness"));
    }

    #[test]
    fn relative_xdg_variables_are_ignored() {
        let p = resolve(&[("HOME", "/home/u"), ("XDG_CONFIG_HOME", "relative")]).unwrap();
        assert_eq!(p.config, PathBuf::from("/home/u/.config/harness"));
    }

    #[test]
    fn harness_home_puts_everything_in_one_folder() {
        let p = resolve(&[("HOME", "/home/u"), ("HARNESS_HOME", "/h")]).unwrap();
        assert_eq!(p.socket(), PathBuf::from("/h/run/daemon.sock"));
        assert_eq!(p.lock(), PathBuf::from("/h/run/daemon.lock"));
        assert_eq!(p.config, PathBuf::from("/h/config"));
        assert_eq!(p.temp, PathBuf::from("/h/tmp"));
    }

    #[test]
    fn temp_is_per_user_in_the_system_temp_folder() {
        let p = resolve(&[("HOME", "/home/u"), ("USER", "u"), ("TMPDIR", "/var/tmp/x")]).unwrap();
        assert_eq!(p.temp, PathBuf::from("/var/tmp/x/harness-u"));
        assert_eq!(
            p.session_temp("s1"),
            PathBuf::from("/var/tmp/x/harness-u/s1")
        );
    }

    #[test]
    fn empty_values_count_as_unset() {
        let p = resolve(&[("HOME", "/home/u"), ("HARNESS_HOME", "")]).unwrap();
        assert_eq!(p.config, PathBuf::from("/home/u/.config/harness"));
    }

    #[test]
    fn missing_home_is_an_error() {
        assert_eq!(resolve(&[]).unwrap_err(), PathsError::NoHome);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_uses_xdg_runtime_dir() {
        let p = resolve(&[("HOME", "/home/u"), ("XDG_RUNTIME_DIR", "/run/user/1000")]).unwrap();
        assert_eq!(
            p.socket(),
            PathBuf::from("/run/user/1000/harness/daemon.sock")
        );
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn runtime_lives_in_state_elsewhere() {
        let p = resolve(&[("HOME", "/Users/u"), ("XDG_RUNTIME_DIR", "/ignored")]).unwrap();
        assert_eq!(
            p.socket(),
            PathBuf::from("/Users/u/.local/state/harness/run/daemon.sock")
        );
    }

    #[test]
    fn pipe_name_is_stable_and_per_layout() {
        let a = resolve(&[("HARNESS_HOME", "/h")]).unwrap();
        let b = resolve(&[("HARNESS_HOME", "/other")]).unwrap();
        assert_eq!(a.pipe_name(), a.pipe_name());
        assert_ne!(a.pipe_name(), b.pipe_name());
        // Pinned value: changing the hash would break daemons and clients of other versions.
        assert_eq!(a.pipe_name(), "harness-34864db335cdabb1");
    }

    #[test]
    fn socket_path_length_limit() {
        assert!(socket_path_fits(Path::new("/tmp/h/run/daemon.sock")));
        let long = format!("/{}", "x".repeat(MAX_SOCKET_PATH_LEN));
        assert!(!socket_path_fits(Path::new(&long)));
    }

    #[test]
    fn an_explicit_layout_round_trips_through_the_environment() {
        let original = resolve(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "/d")]).unwrap();
        let env: HashMap<String, PathBuf> = original
            .to_env()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        // Even with a different HOME and HARNESS_HOME, the handed-down layout wins.
        let child = Paths::resolve(|k| match k {
            "HOME" => Some(PathBuf::from("/elsewhere")),
            "HARNESS_HOME" => Some(PathBuf::from("/other")),
            _ => env.get(k).cloned(),
        })
        .unwrap();
        assert_eq!(child, original);
    }
}
