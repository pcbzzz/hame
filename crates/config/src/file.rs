//! One config file: its typed contents, with unknown keys collected as warnings rather
//! than errors, so a newer config doesn't break an older daemon.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hame_proto::control::config::PermissionMode;
use serde::Deserialize;

/// The contents of a `config.toml` at any level. Every section is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ConfigFile {
    #[serde(default)]
    pub model: ModelSection,
    #[serde(default)]
    pub permissions: PermissionsSection,
    #[serde(default)]
    pub compaction: CompactionSection,
    #[serde(default)]
    pub instructions: InstructionsSection,
    /// Global config only: a repo file mustn't choose what runs commands.
    #[serde(default)]
    pub shell: ShellSection,
    /// Global config only: the daemon's own resources.
    #[serde(default)]
    pub files: FilesSection,
    /// Global config only: a repo file mustn't tell the reviewer what's safe (D68).
    #[serde(default)]
    pub auto: AutoSection,
    /// Registered workspaces. Global config only.
    #[serde(default)]
    pub workspace: Vec<WorkspaceEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ModelSection {
    /// `provider/model`.
    pub default: Option<String>,
    pub reasoning: Option<String>,
    /// `provider/model` entries to move to, in order, when the current one hits a limit.
    pub fallback: Option<Vec<String>>,
}

/// When a session's conversation is summarized (docs/architecture/models.md#compaction).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct CompactionSection {
    /// The conversation's size in tokens past which it's compacted before the next request.
    pub threshold: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct PermissionsSection {
    pub mode: Option<PermissionMode>,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub ask: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct InstructionsSection {
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ShellSection {
    /// Git Bash's `bash.exe`, for Windows installs outside the usual places.
    pub git_bash: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct FilesSection {
    /// How long a project goes unused before the daemon stops watching its files for the
    /// `@` picker.
    pub stop_watching_after: Option<StopWatching>,
}

/// Auto mode's reviewer (docs/architecture/tools.md#auto-mode).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct AutoSection {
    /// `provider/model`; unset uses the session provider's default reviewer.
    pub model: Option<String>,
    /// What's trusted: source hosts, buckets, domains. Plain sentences.
    #[serde(default)]
    pub environment: Vec<String>,
    /// Actions to allow that the policy would otherwise block.
    #[serde(default)]
    pub allow: Vec<String>,
    /// Actions to block whatever the person asked.
    #[serde(default)]
    pub deny: Vec<String>,
}

/// When an unused project's files stop being watched: after a while, or never.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopWatching {
    After(Duration),
    Never,
}

impl Default for StopWatching {
    fn default() -> Self {
        // Rebuilding a picker is cheap (a 68k-file tree scans in 0.2–0.6 s), so this
        // errs short.
        StopWatching::After(Duration::from_secs(10 * 60))
    }
}

impl<'de> Deserialize<'de> for StopWatching {
    /// `"never"`, or a duration such as `"10m"`, `"1h 30m"` or `"90 seconds"`.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text == "never" {
            return Ok(StopWatching::Never);
        }
        let parsed: jiff::SignedDuration = text.parse().map_err(|e| {
            serde::de::Error::custom(format!(
                "expected \"never\" or a duration like \"10m\": {e}"
            ))
        })?;

        Duration::try_from(parsed)
            .map(StopWatching::After)
            .map_err(|_| serde::de::Error::custom("the duration can't be negative"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkspaceEntry {
    pub path: String,
}

impl WorkspaceEntry {
    /// The folder it names, with a leading `~` meaning `home`.
    pub fn folder(&self, home: &Path) -> PathBuf {
        match self.path.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None if self.path == "~" => home.to_path_buf(),
            None => PathBuf::from(&self.path),
        }
    }
}

/// A parsed file and the keys it had that this build doesn't know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub config: ConfigFile,
    pub unknown_keys: Vec<String>,
}

impl ConfigFile {
    /// Parses a config file's text. Syntax errors and wrongly typed values are errors;
    /// unknown keys are reported in `unknown_keys`.
    pub fn parse(text: &str) -> Result<Parsed, toml::de::Error> {
        let deserializer = toml::Deserializer::parse(text)?;
        let mut unknown_keys = Vec::new();
        let config: ConfigFile =
            serde_ignored::deserialize(deserializer, |path| unknown_keys.push(path.to_string()))?;
        unknown_keys.sort();

        Ok(Parsed {
            config,
            unknown_keys,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_of_a_config_file_is_read() {
        let parsed = ConfigFile::parse(
            r#"
            [model]
            default = "anthropic/claude-sonnet-5-5"
            reasoning = "high"
            fallback = ["claude-max/claude-sonnet-5-5"]

            [permissions]
            mode = "accept_edits"
            allow = ["Bash(cargo test *)"]
            deny = ["Read(~/.ssh/**)"]

            [instructions]
            text = "Prefer small commits."

            [[workspace]]
            path = "~/Projects"
            "#,
        )
        .unwrap();
        let c = parsed.config;
        assert_eq!(
            c.model.default.as_deref(),
            Some("anthropic/claude-sonnet-5-5")
        );
        assert_eq!(
            c.model.fallback.as_deref(),
            Some(&["claude-max/claude-sonnet-5-5".to_string()][..])
        );
        assert_eq!(c.permissions.mode, Some(PermissionMode::AcceptEdits));
        assert_eq!(c.permissions.allow, vec!["Bash(cargo test *)"]);
        assert_eq!(c.workspace[0].path, "~/Projects");
        assert!(parsed.unknown_keys.is_empty());
    }

    #[test]
    fn stopping_file_watching_takes_a_duration_or_never_and_refuses_anything_else() {
        let stop = |value: &str| {
            ConfigFile::parse(&format!("[files]\nstop_watching_after = \"{value}\"\n"))
                .map(|p| p.config.files.stop_watching_after)
        };

        assert_eq!(
            stop("1h 30m").unwrap(),
            Some(StopWatching::After(Duration::from_secs(90 * 60)))
        );
        assert_eq!(stop("never").unwrap(), Some(StopWatching::Never));
        assert!(stop("-5m").is_err());
        assert!(stop("forever").is_err());
    }

    #[test]
    fn an_empty_config_file_is_valid() {
        assert_eq!(ConfigFile::parse("").unwrap().config, ConfigFile::default());
    }

    #[test]
    fn unknown_keys_are_warnings_not_errors() {
        let parsed =
            ConfigFile::parse("[model]\ndefault = \"x\"\nturbo = true\n\n[future]\nthing = 1\n")
                .unwrap();
        assert_eq!(parsed.config.model.default.as_deref(), Some("x"));
        assert_eq!(parsed.unknown_keys, vec!["future", "model.turbo"]);
    }

    #[test]
    fn bad_syntax_and_bad_values_are_errors() {
        assert!(ConfigFile::parse("[model\n").is_err());
        assert!(ConfigFile::parse("[permissions]\nmode = \"yolo\"\n").is_err());
        assert!(ConfigFile::parse("[permissions]\nallow = \"not a list\"\n").is_err());
    }

    #[test]
    fn a_leading_tilde_means_the_home_folder() {
        let home = Path::new("/Users/u");
        let folder = |path: &str| WorkspaceEntry { path: path.into() }.folder(home);

        assert_eq!(folder("~/Projects"), Path::new("/Users/u/Projects"));
        assert_eq!(folder("~"), home);
        assert_eq!(folder("/abs"), Path::new("/abs"));
    }
}
