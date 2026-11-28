//! One config file: its typed contents, with unknown keys collected as warnings rather
//! than errors, so a newer config doesn't break an older daemon.

use std::collections::BTreeMap;

use harness_proto::control::config::PermissionMode;
use serde::Deserialize;

/// The contents of a `config.toml` at any level. Every section is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ConfigFile {
    #[serde(default)]
    pub model: ModelSection,
    /// Credential id per provider, e.g. `anthropic = "anthropic-3fa2c1"`.
    #[serde(default)]
    pub credentials: BTreeMap<String, String>,
    #[serde(default)]
    pub permissions: PermissionsSection,
    #[serde(default)]
    pub instructions: InstructionsSection,
    /// Registered workspaces. Global config only.
    #[serde(default)]
    pub workspace: Vec<WorkspaceEntry>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ModelSection {
    pub default: Option<String>,
    pub reasoning: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WorkspaceEntry {
    pub path: String,
}

/// A parsed file and the keys it had that this build doesn't know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub config: ConfigFile,
    pub unknown_keys: Vec<String>,
}

/// Parses a config file's text. Syntax errors and wrongly typed values are errors; unknown
/// keys are reported in `unknown_keys`.
pub fn parse(text: &str) -> Result<Parsed, String> {
    let deserializer = toml::Deserializer::parse(text).map_err(|e| e.to_string())?;
    let mut unknown_keys = Vec::new();
    let config: ConfigFile =
        serde_ignored::deserialize(deserializer, |path| unknown_keys.push(path.to_string()))
            .map_err(|e| e.to_string())?;
    unknown_keys.sort();
    Ok(Parsed {
        config,
        unknown_keys,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_file() {
        let parsed = parse(
            r#"
            [model]
            default = "claude-sonnet-5-5"
            reasoning = "high"

            [credentials]
            anthropic = "anthropic-3fa2c1"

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
        assert_eq!(c.model.default.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(c.credentials["anthropic"], "anthropic-3fa2c1");
        assert_eq!(c.permissions.mode, Some(PermissionMode::AcceptEdits));
        assert_eq!(c.permissions.allow, vec!["Bash(cargo test *)"]);
        assert_eq!(c.workspace[0].path, "~/Projects");
        assert!(parsed.unknown_keys.is_empty());
    }

    #[test]
    fn empty_file_is_all_defaults() {
        assert_eq!(parse("").unwrap().config, ConfigFile::default());
    }

    #[test]
    fn unknown_keys_are_warnings_not_errors() {
        let parsed =
            parse("[model]\ndefault = \"x\"\nturbo = true\n\n[future]\nthing = 1\n").unwrap();
        assert_eq!(parsed.config.model.default.as_deref(), Some("x"));
        assert_eq!(parsed.unknown_keys, vec!["future", "model.turbo"]);
    }

    #[test]
    fn bad_syntax_and_bad_values_are_errors() {
        assert!(parse("[model\n").is_err());
        assert!(parse("[permissions]\nmode = \"yolo\"\n").is_err());
        assert!(parse("[permissions]\nallow = \"not a list\"\n").is_err());
    }
}
