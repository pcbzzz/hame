//! PowerShell, on Windows (D87, D88): the installed PowerShell, the wrapper its commands
//! run in, and the long-running parser that permission checks read commands with.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use hame_shell::powershell::{Parsed, Parser, SCRIPT};
use tracing::warn;

use super::shell::write_script;

/// The wrapper every PowerShell command runs in.
const WRAPPER: &str = include_str!("wrapper.ps1");

/// Which PowerShell runs commands: they differ in syntax (`&&` and `||` exist only in 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edition {
    /// Windows PowerShell 5.1, `powershell.exe`, on every Windows.
    Desktop,
    /// PowerShell 7, `pwsh.exe`.
    Core,
}

/// An installed PowerShell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PowerShellExe {
    pub path: PathBuf,
    pub edition: Edition,
}

impl PowerShellExe {
    /// PowerShell 7 (or its preview), else Windows PowerShell 5.1, from their standard
    /// install paths only, so a folder early on `PATH` can't stand in for it.
    #[cfg(windows)]
    pub fn find() -> Option<Self> {
        [
            (r"C:\Program Files\PowerShell\7\pwsh.exe", Edition::Core),
            (
                r"C:\Program Files\PowerShell\7-preview\pwsh.exe",
                Edition::Core,
            ),
            (
                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                Edition::Desktop,
            ),
        ]
        .into_iter()
        .map(|(path, edition)| Self {
            path: PathBuf::from(path),
            edition,
        })
        .find(|exe| exe.path.is_file())
    }

    /// The PowerShell tool is Windows-only.
    #[cfg(not(windows))]
    pub fn find() -> Option<Self> {
        None
    }
}

/// PowerShell with its scripts written and its parser started on first use.
#[derive(Debug)]
pub(crate) struct PowerShell {
    pub exe: PowerShellExe,
    wrapper: PathBuf,
    parser_script: PathBuf,
    parser: Arc<Mutex<Option<Parser>>>,
}

impl PowerShell {
    /// Writes the wrapper and parser scripts into `dir`.
    pub(crate) fn new(exe: PowerShellExe, dir: &Path) -> std::io::Result<Self> {
        Ok(Self {
            exe,
            wrapper: write_script(dir, "wrapper", "ps1", WRAPPER)?,
            parser_script: write_script(dir, "parse", "ps1", SCRIPT)?,
            parser: Arc::new(Mutex::new(None)),
        })
    }

    /// Parses a command with PowerShell's own parser, starting it (again) when it isn't
    /// running. A parser that can't run answers with an error, so the command asks.
    pub(crate) async fn parse(&self, command: &str) -> Parsed {
        let (parser, exe, script, command) = (
            Arc::clone(&self.parser),
            self.exe.path.clone(),
            self.parser_script.clone(),
            command.to_string(),
        );

        tokio::task::spawn_blocking(move || {
            let mut parser = parser.lock().expect("parser poisoned");
            let parsed = match &mut *parser {
                Some(running) => running.parse(&command),
                None => Err(std::io::ErrorKind::NotConnected.into()),
            };
            // One fresh start and retry: the process may have exited since the last command.
            let parsed = parsed.or_else(|_| {
                let fresh = parser.insert(Parser::start(&exe, &script)?);
                fresh.parse(&command)
            });

            parsed.unwrap_or_else(|e| {
                warn!(error = %e, "the PowerShell parser couldn't run");
                *parser = None;
                Parsed {
                    errors: vec![format!("PowerShell's parser couldn't run: {e}")],
                    ..Parsed::default()
                }
            })
        })
        .await
        .expect("parsing doesn't panic")
    }

    /// The program and arguments that run a command, and the environment telling the
    /// wrapper what to run, where, and where to record the folder it ends in.
    pub(crate) fn command(
        &self,
        dir: &Path,
        command: &str,
        cwd_file: &Path,
    ) -> (Vec<String>, Vec<(String, String)>) {
        let argv = [
            self.exe.path.display().to_string(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-ExecutionPolicy".into(),
            "Bypass".into(),
            "-File".into(),
            self.wrapper.display().to_string(),
        ];
        let env = vec![
            ("HAME_COMMAND".to_string(), command.to_string()),
            ("HAME_DIR".to_string(), dir.display().to_string()),
            ("HAME_CWD_FILE".to_string(), cwd_file.display().to_string()),
        ];

        (argv.into(), env)
    }
}
