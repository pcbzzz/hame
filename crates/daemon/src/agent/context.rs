//! What the model is told besides the conversation (docs/architecture/context.md): base
//! instructions as the system prompt, and the session's context state, whose first
//! rendering and later changes are appended to the conversation as `context.updated`
//! events, so the cached prefix never changes.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use hame_platform::fs::PrivatePath;
use hame_platform::paths::Paths;
use hame_proto::control::config::PermissionMode;
use hame_proto::control::session::{SessionEvent, SessionInfo};
use hame_shell::Shell;
use tracing::warn;

use crate::commands::powershell::Edition;
use crate::commands::shell::Shells;
use crate::config::ConfigService;

/// The context state: named sections, each the text the model is told.
pub(crate) type Sections = BTreeMap<String, String>;

/// Base instructions for Claude models, our own wording in the style of Claude Code's.
const CLAUDE: &str = include_str!("prompts/claude-family.md");

/// Where a session's context comes from. An interface so tests can leave it out.
pub(crate) trait ContextSource: Send + Sync {
    /// The system prompt.
    fn instructions(&self) -> Option<String>;

    /// The session's context state now.
    fn state<'a>(&'a self, session: &'a SessionInfo) -> BoxFuture<'a, Sections>;
}

/// The real context: the session's folders, the machine, the date, the permission mode
/// and the deferred tools.
pub(crate) struct SessionContext {
    pub config: Arc<ConfigService>,
    pub shells: Arc<Shells>,
    pub paths: Paths,
    /// The deferred tools' names, each with its line on when to load it.
    pub deferred: Vec<(String, Option<&'static str>)>,
}

impl ContextSource for SessionContext {
    fn instructions(&self) -> Option<String> {
        Some(CLAUDE.to_string())
    }

    fn state<'a>(&'a self, session: &'a SessionInfo) -> BoxFuture<'a, Sections> {
        Box::pin(async move {
            let mut sections = Sections::new();
            sections.insert("environment".into(), self.environment(session));
            sections.insert("date".into(), today());
            match self.config.resolve(&session.current_dir).await {
                Ok((resolution, _)) => {
                    sections.insert(
                        "mode".into(),
                        mode(session.mode.unwrap_or(resolution.settings.mode.value)),
                    );
                }
                Err(e) => {
                    warn!(error = %e.message, "couldn't read the permission mode for the context")
                }
            }
            let scratchpad = self.scratchpad(session);
            match scratchpad.create_private_dir() {
                Ok(()) => {
                    sections.insert(
                        "scratchpad".into(),
                        format!(
                            "Your scratchpad for temporary files is {}. Use it instead of /tmp \
                             or the project; writing there never asks.",
                            scratchpad.display()
                        ),
                    );
                }
                Err(e) => warn!(error = %e, "couldn't create the session's scratchpad"),
            }
            if !self.deferred.is_empty() {
                sections.insert("deferred tools".into(), self.deferred_tools());
            }

            sections
        })
    }
}

impl SessionContext {
    fn environment(&self, session: &SessionInfo) -> String {
        let mut lines = vec![format!("Working directory: {}", session.current_dir)];
        if session.current_dir != session.working_dir {
            lines.push(format!("Session folder: {}", session.working_dir));
        }
        lines.push(format!(
            "Platform: {} ({})",
            std::env::consts::OS,
            std::env::consts::ARCH
        ));
        if let Some(shell) = self.shells.kind() {
            let name = match (shell, cfg!(windows)) {
                (_, true) => "Git Bash",
                (Shell::Bash, false) => "bash",
                (Shell::Zsh, false) => "zsh",
            };
            lines.push(format!("The Bash tool runs {name}."));
        }
        if let Some(powershell) = self.shells.powershell() {
            let edition = match powershell.exe.edition {
                Edition::Desktop => "Windows PowerShell 5.1",
                Edition::Core => "PowerShell 7",
            };
            lines.push(format!("The PowerShell tool runs {edition}."));
        }

        lines.join("\n")
    }

    fn scratchpad(&self, session: &SessionInfo) -> PathBuf {
        self.paths
            .session_temp(&session.id.to_string())
            .join("scratchpad")
    }

    fn deferred_tools(&self) -> String {
        let lines: Vec<String> = self
            .deferred
            .iter()
            .map(|(name, when)| match when {
                Some(when) => format!("- {name}: {when}"),
                None => format!("- {name}"),
            })
            .collect();

        format!(
            "These tools are deferred: load them with ToolSearch before calling them.\n{}",
            lines.join("\n")
        )
    }
}

/// The context update to record, if the state differs from what the model was last told
/// (`told`, folded from earlier updates).
pub(crate) fn update(told: &Sections, now: &Sections) -> Option<SessionEvent> {
    let mut changed = Sections::new();
    for (name, text) in now {
        if told.get(name) != Some(text) {
            changed.insert(name.clone(), text.clone());
        }
    }
    for name in told.keys().filter(|name| !now.contains_key(*name)) {
        changed.insert(name.clone(), String::new());
    }
    if changed.is_empty() {
        return None;
    }

    let parts: Vec<String> = changed
        .iter()
        .map(|(name, text)| match text.is_empty() {
            true => format!("The {name} section no longer applies."),
            false => text.clone(),
        })
        .collect();
    let heading = match told.is_empty() {
        true => "Context for this session:",
        false => "Context update:",
    };

    Some(SessionEvent::ContextUpdated {
        sections: changed,
        text: format!("<context>\n{heading}\n\n{}\n</context>", parts.join("\n\n")),
    })
}

/// What the model was last told, from the session's context updates. A compaction drops
/// what was told before it, so the full state is told again after one.
pub(crate) fn told<'a>(events: impl IntoIterator<Item = &'a SessionEvent>) -> Sections {
    let mut told = Sections::new();
    for event in events {
        match event {
            SessionEvent::ContextUpdated { sections, .. } => {
                for (name, text) in sections {
                    match text.is_empty() {
                        true => told.remove(name),
                        false => told.insert(name.clone(), text.clone()),
                    };
                }
            }
            SessionEvent::Compacted { .. } => told.clear(),
            _ => {}
        }
    }

    told
}

fn today() -> String {
    let now = jiff::Zoned::now();

    format!(
        "Today's date is {} ({}).",
        now.date(),
        now.time_zone().iana_name().unwrap_or("local time")
    )
}

fn mode(mode: PermissionMode) -> String {
    let what = match mode {
        PermissionMode::ReadOnly => {
            "read-only: only reading tools and read-only commands run; anything that changes \
             files or runs other commands is refused"
        }
        PermissionMode::Ask => {
            "ask: reading inside the project runs; edits and most commands ask the user first"
        }
        PermissionMode::AcceptEdits => {
            "accept edits: file edits inside the project run without asking; other commands ask"
        }
        PermissionMode::Auto => {
            "auto: reads and edits inside the project run; a reviewer decides other calls \
             from what the user asked for, and blocks risky ones the user didn't ask for"
        }
        PermissionMode::AllowAll => "allow all: every call runs unless a rule says otherwise",
    };

    format!("Permission mode: {what}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sections(pairs: &[(&str, &str)]) -> Sections {
        pairs
            .iter()
            .map(|(name, text)| (name.to_string(), text.to_string()))
            .collect()
    }

    #[test]
    fn only_changed_and_removed_sections_are_sent_again() {
        let first = sections(&[("date", "Monday"), ("mode", "ask"), ("tools", "TaskList")]);
        let now = sections(&[("date", "Tuesday"), ("mode", "ask")]);
        let events = [update(&Sections::new(), &first).unwrap()];

        let told = told(&events);
        let Some(SessionEvent::ContextUpdated {
            sections: sent,
            text,
        }) = update(&told, &now)
        else {
            panic!("nothing was sent");
        };

        assert_eq!(sent, sections(&[("date", "Tuesday"), ("tools", "")]));
        assert_eq!(
            text,
            "<context>\nContext update:\n\nTuesday\n\nThe tools section no longer applies.\n</context>"
        );
        assert_eq!(update(&now, &now), None);
    }
}
