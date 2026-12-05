//! The supervisor service: the daemon asks the process supervisor to start, list, signal and
//! forget commands, and watches for them ending. Kept small so its version rarely changes.

use serde::{Deserialize, Serialize};

use crate::rpc::{Done, Method, Service, Streaming};

/// The daemon ↔ supervisor service.
#[derive(Debug)]
pub struct Supervisor;

impl Service for Supervisor {
    const VERSIONS: &'static [u32] = &[1];
}

/// A command's id, chosen by the daemon. Letters, digits, `-` and `_` only (it names a
/// folder).
pub type ProcessId = String;

/// Starts a command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spawn {
    pub id: ProcessId,
    /// Program and arguments; no shell is involved unless argv starts one.
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// Added to (or overriding) the supervisor's environment.
    #[serde(default)]
    pub env: Vec<(String, String)>,
    /// The file stdout and stderr go to (absolute; its folder must exist). The daemon picks
    /// it so agents can read it; the supervisor's own records stay in its folder.
    pub output: String,
}

impl Method for Spawn {
    type Service = Supervisor;
    const NAME: &'static str = "process.spawn";
    type Output = ProcessInfo;
}

impl Spawn {
    /// Whether its id is safe to use as a folder name.
    pub fn has_valid_id(&self) -> bool {
        !self.id.is_empty()
            && self.id.len() <= 64
            && self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    }
}

/// Every command the supervisor knows, running or ended and not yet forgotten.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct List {}

impl Method for List {
    type Service = Supervisor;
    const NAME: &'static str = "process.list";
    type Output = Processes;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Processes {
    pub processes: Vec<ProcessInfo>,
}

/// Signals a command's whole process group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signal {
    pub id: ProcessId,
    pub signal: StopSignal,
}

impl Method for Signal {
    type Service = Supervisor;
    const NAME: &'static str = "process.signal";
    type Output = Done;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopSignal {
    Interrupt,
    Terminate,
    Kill,
}

/// Deletes an ended command's folder and record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forget {
    pub id: ProcessId,
}

impl Method for Forget {
    type Service = Supervisor;
    const NAME: &'static str = "process.forget";
    type Output = Done;
}

/// Every command that has ended and isn't forgotten, then each one as it ends, so a
/// daemon that was away still learns of them.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Watch {}

impl Method for Watch {
    type Service = Supervisor;
    const NAME: &'static str = "process.watch";
    type Output = Done;
}

impl Streaming for Watch {
    type Item = ProcessInfo;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProcessState {
    Running,
    Exited {
        /// Exit code, if it exited normally.
        code: Option<i32>,
        /// The signal that ended it, if one did.
        signal: Option<i32>,
        /// Milliseconds since the Unix epoch.
        ended_at: i64,
    },
    /// Its supervisor died while it ran; a later supervisor stopped it (or found it gone).
    Lost {
        /// Milliseconds since the Unix epoch.
        ended_at: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub id: ProcessId,
    pub pid: u32,
    /// Milliseconds since the Unix epoch.
    pub started_at: i64,
    pub state: ProcessState,
    /// The file stdout and stderr are written to, in the order produced.
    pub output: String,
}

impl ProcessInfo {
    /// Whether it has ended, by exiting or by being lost.
    pub fn ended(&self) -> bool {
        self.state.ended_at().is_some()
    }
}

impl ProcessState {
    /// When it ended, if it has.
    pub fn ended_at(&self) -> Option<i64> {
        match self {
            ProcessState::Exited { ended_at, .. } | ProcessState::Lost { ended_at } => {
                Some(*ended_at)
            }
            ProcessState::Running => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fmt::Debug;

    use super::*;
    use crate::rpc::message::Request;

    fn survives_the_wire<M: Method + Clone + PartialEq + Debug>(method: M) {
        let request = Request::new(1, &method);

        let wire: Request =
            serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();

        assert_eq!(wire.method, M::NAME);
        assert_eq!(wire.params::<M>().unwrap(), method);
    }

    /// A daemon keeps talking to the older supervisor until its last command ends.
    #[test]
    fn every_method_survives_the_wire() {
        survives_the_wire(Spawn {
            id: "bash-1".into(),
            argv: vec!["echo".into(), "hi".into()],
            cwd: Some("/w".into()),
            env: vec![("A".into(), "1".into())],
            output: "/t/bash-1.output".into(),
        });
        survives_the_wire(List {});
        survives_the_wire(Signal {
            id: "bash-1".into(),
            signal: StopSignal::Terminate,
        });
        survives_the_wire(Forget {
            id: "bash-1".into(),
        });
        survives_the_wire(Watch {});
    }

    #[test]
    fn a_process_id_that_could_escape_its_folder_is_refused() {
        let spawn = |id: &str| Spawn {
            id: id.into(),
            argv: vec!["true".into()],
            cwd: None,
            env: vec![],
            output: "/t/out".into(),
        };

        assert!(spawn("bash-01_a").has_valid_id());
        for bad in ["", "../x", "a/b", "a b", ".", &"x".repeat(65)] {
            assert!(!spawn(bad).has_valid_id(), "{bad:?}");
        }
    }
}
