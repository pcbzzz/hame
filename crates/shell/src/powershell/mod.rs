//! Reading PowerShell commands with PowerShell's own parser (D88): a long-running
//! PowerShell process parses each command, resolves aliases and binds parameters the way
//! running it would, and answers with the facts below. Deciding what they allow is
//! `hame-permissions`'s job.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

use base64::Engine;
use serde::Deserialize;

/// The parser, run by PowerShell with `-File`.
pub const SCRIPT: &str = include_str!("parse.ps1");

/// A command as PowerShell parses it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Parsed {
    /// Syntax errors. A command with any is never approved by rules or lists.
    pub errors: Vec<String>,
    /// Every command in it, however nested, in source order, including the commands of
    /// static scripts given to `Invoke-Expression` or another PowerShell.
    pub commands: Vec<PsCommand>,
    /// Constructs a static check can't see through (a .NET method call, a function
    /// definition, a computed command name, ...).
    pub unknowable: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PsCommand {
    /// What runs: a cmdlet or function by its real name (aliases resolved), a program or
    /// script as written. `None` when the name is computed (`& $x`).
    pub name: Option<String>,
    pub kind: CommandKind,
    /// The name and then every element with parameters under their full names
    /// (`del -r x` is `Remove-Item -Recurse x`).
    pub words: Vec<String>,
    /// The elements as written.
    pub written: Vec<String>,
    /// A cmdlet's or function's bound parameters, positional ones included.
    pub params: BTreeMap<String, Param>,
    /// Whether every argument other than script blocks is known before it runs.
    #[serde(rename = "static")]
    pub static_args: bool,
    /// Whether the name and every parameter could be read: none ambiguous or unknown.
    pub complete: bool,
    /// How many script block arguments it's given.
    #[serde(rename = "scriptBlocks")]
    pub script_blocks: usize,
    /// Inside a script block or loop, so it may run any number of times.
    pub repeated: bool,
    /// Run with `.`, in the caller's scope.
    #[serde(rename = "dotSourced")]
    pub dot_sourced: bool,
    pub redirects: Vec<Redirect>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum CommandKind {
    Cmdlet,
    Function,
    Application,
    ExternalScript,
    Script,
    Filter,
    Configuration,
    Unknown,
}

/// A bound parameter's value.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Param {
    /// Whether it's known before the command runs.
    pub known: bool,
    /// Its values when known (an array gives several).
    pub values: Vec<String>,
}

/// An output redirect to a file (`>`, `>>`, `2>`); `$null` targets are left out.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Redirect {
    pub known: bool,
    pub target: String,
}

impl PsCommand {
    /// A bound parameter's known values: `None` if it's bound to something not known
    /// before the command runs, empty if it isn't bound.
    pub fn values(&self, param: &str) -> Option<&[String]> {
        match self.params.get(param) {
            Some(param) if param.known => Some(&param.values),
            Some(_) => None,
            None => Some(&[]),
        }
    }

    /// Whether it names `name`, compared as PowerShell compares names.
    pub fn is(&self, name: &str) -> bool {
        self.name
            .as_deref()
            .is_some_and(|own| own.eq_ignore_ascii_case(name))
    }
}

/// A running parser process. Each command is one line in, one line out.
#[derive(Debug)]
pub struct Parser {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Parser {
    /// Starts `powershell` running `script` (a file holding [`SCRIPT`]), without a profile
    /// and, on Windows, without a window.
    pub fn start(powershell: &Path, script: &Path) -> std::io::Result<Self> {
        let mut command = std::process::Command::new(powershell);
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = command.spawn()?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));

        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// Parses one command. An error means the process is unusable and should be replaced.
    pub fn parse(&mut self, command: &str) -> std::io::Result<Parsed> {
        let line = base64::engine::general_purpose::STANDARD.encode(command);
        writeln!(self.stdin, "{line}")?;
        self.stdin.flush()?;

        let mut answer = String::new();
        if self.stdout.read_line(&mut answer)? == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "the PowerShell parser exited",
            ));
        }

        serde_json::from_str(&answer).map_err(std::io::Error::other)
    }
}

impl Drop for Parser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
