//! Combining levels into the settings that apply, keeping each value's source.
//!
//! - Single values: the most specific level wins.
//! - Rule lists and instructions: added up across levels.
//! - Only levels that may grant (your global config, a session's own choices) can add
//!   allow rules or loosen the permission mode; repo files can only restrict (D68).
//! - The workspace list is global-only.

use std::path::Path;

use harness_proto::control::config::{
    ConfigProblem, Level, PermissionMode, ProblemKind, Settings, Source, Sourced,
};

use crate::file::ConfigFile;

/// The model used when no level chooses one.
pub const DEFAULT_MODEL: &str = "claude-opus-5-5";
/// The permission mode used when no level chooses one.
pub const DEFAULT_MODE: PermissionMode = PermissionMode::Ask;

/// One level's contribution.
#[derive(Debug, Clone, Copy)]
pub struct Layer<'a> {
    pub level: Level,
    pub file: Option<&'a Path>,
    pub config: &'a ConfigFile,
}

/// Merges layers (least specific first) into settings, plus warnings for anything ignored.
pub fn merge(layers: &[Layer<'_>]) -> (Settings, Vec<ConfigProblem>) {
    let builtin = Source {
        level: Level::Builtin,
        file: None,
    };
    let mut settings = Settings {
        model: Sourced {
            value: DEFAULT_MODEL.to_string(),
            source: builtin.clone(),
        },
        reasoning: None,
        credentials: Default::default(),
        mode: Sourced {
            value: DEFAULT_MODE,
            source: builtin,
        },
        allow: Vec::new(),
        ask: Vec::new(),
        deny: Vec::new(),
        instructions: Vec::new(),
    };
    let mut problems = Vec::new();

    for layer in layers {
        let source = Source {
            level: layer.level,
            file: layer.file.map(|f| f.display().to_string()),
        };
        let file_name = source
            .file
            .clone()
            .unwrap_or_else(|| format!("{:?}", layer.level));
        let mut warn = |message: String| {
            problems.push(ConfigProblem {
                kind: ProblemKind::Warning,
                file: file_name.clone(),
                message,
            });
        };
        let sourced = |value: String| Sourced {
            value,
            source: source.clone(),
        };
        let config = layer.config;

        if let Some(model) = &config.model.default {
            settings.model = sourced(model.clone());
        }
        if let Some(reasoning) = &config.model.reasoning {
            settings.reasoning = Some(sourced(reasoning.clone()));
        }
        for (provider, id) in &config.credentials {
            settings
                .credentials
                .insert(provider.clone(), sourced(id.clone()));
        }

        if let Some(mode) = config.permissions.mode {
            if !layer.level.may_grant() && mode.looser_than(settings.mode.value) {
                warn(format!(
                    "permission mode `{mode:?}` ignored: project and workspace files can only make permissions stricter"
                ));
            } else {
                settings.mode = Sourced {
                    value: mode,
                    source: source.clone(),
                };
            }
        }
        if layer.level.may_grant() {
            settings
                .allow
                .extend(config.permissions.allow.iter().cloned().map(&sourced));
        } else if !config.permissions.allow.is_empty() {
            warn(format!(
                "{} allow rule(s) ignored: only your global config and your own approvals can grant permissions",
                config.permissions.allow.len()
            ));
        }
        settings
            .ask
            .extend(config.permissions.ask.iter().cloned().map(&sourced));
        settings
            .deny
            .extend(config.permissions.deny.iter().cloned().map(&sourced));
        if let Some(text) = &config.instructions.text {
            settings.instructions.push(sourced(text.clone()));
        }
        if layer.level != Level::Global && !config.workspace.is_empty() {
            warn("workspaces can only be registered in your global config".to_string());
        }
    }
    (settings, problems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::parse;
    use std::path::PathBuf;

    fn file(text: &str) -> ConfigFile {
        parse(text).unwrap().config
    }

    fn layer<'a>(level: Level, path: &'a Path, config: &'a ConfigFile) -> Layer<'a> {
        Layer {
            level,
            file: Some(path),
            config,
        }
    }

    #[test]
    fn defaults_apply_with_no_layers() {
        let (s, problems) = merge(&[]);
        assert_eq!(s.model.value, DEFAULT_MODEL);
        assert_eq!(s.model.source.level, Level::Builtin);
        assert_eq!(s.mode.value, PermissionMode::Ask);
        assert!(problems.is_empty());
    }

    #[test]
    fn the_most_specific_single_value_wins_with_its_source() {
        let g = file(
            "[model]\ndefault = \"g\"\nreasoning = \"low\"\n[credentials]\nanthropic = \"a-1\"\n",
        );
        let p = file("[model]\ndefault = \"p\"\n[credentials]\nanthropic = \"a-2\"\n");
        let (gp, pp) = (PathBuf::from("/g.toml"), PathBuf::from("/p.toml"));
        let (s, _) = merge(&[
            layer(Level::Global, &gp, &g),
            layer(Level::Project, &pp, &p),
        ]);
        assert_eq!(s.model.value, "p");
        assert_eq!(s.model.source.file.as_deref(), Some("/p.toml"));
        assert_eq!(
            s.reasoning.unwrap().value,
            "low",
            "unset at project level, so global's"
        );
        assert_eq!(s.credentials["anthropic"].value, "a-2");
    }

    #[test]
    fn rules_and_instructions_add_up() {
        let g = file(
            "[permissions]\ndeny = [\"Read(a)\"]\nask = [\"Bash(x)\"]\n[instructions]\ntext = \"one\"\n",
        );
        let w = file("[permissions]\ndeny = [\"Read(b)\"]\n[instructions]\ntext = \"two\"\n");
        let (gp, wp) = (PathBuf::from("/g"), PathBuf::from("/w"));
        let (s, _) = merge(&[
            layer(Level::Global, &gp, &g),
            layer(Level::Workspace, &wp, &w),
        ]);
        let values = |v: &[Sourced<String>]| v.iter().map(|s| s.value.clone()).collect::<Vec<_>>();
        assert_eq!(values(&s.deny), vec!["Read(a)", "Read(b)"]);
        assert_eq!(values(&s.ask), vec!["Bash(x)"]);
        assert_eq!(values(&s.instructions), vec!["one", "two"]);
    }

    #[test]
    fn repo_files_cannot_grant() {
        let g = file("[permissions]\nmode = \"accept_edits\"\nallow = [\"Bash(ls)\"]\n");
        let repo = file("[permissions]\nmode = \"allow_all\"\nallow = [\"Bash(*)\"]\n");
        let (gp, pp) = (PathBuf::from("/g"), PathBuf::from("/repo"));
        for level in [Level::Workspace, Level::Project, Level::ProjectLocal] {
            let (s, problems) = merge(&[layer(Level::Global, &gp, &g), layer(level, &pp, &repo)]);
            assert_eq!(
                s.mode.value,
                PermissionMode::AcceptEdits,
                "{level:?} loosened the mode"
            );
            assert_eq!(s.allow.len(), 1, "{level:?} added allow rules");
            assert_eq!(s.allow[0].value, "Bash(ls)");
            assert_eq!(problems.len(), 2, "{problems:?}");
            assert!(
                problems
                    .iter()
                    .all(|p| p.kind == ProblemKind::Warning && p.file == "/repo")
            );
        }
    }

    #[test]
    fn repo_files_can_restrict() {
        let g = file("[permissions]\nmode = \"accept_edits\"\n");
        let repo = file("[permissions]\nmode = \"read_only\"\ndeny = [\"Bash(*)\"]\n");
        let (gp, pp) = (PathBuf::from("/g"), PathBuf::from("/repo"));
        let (s, problems) = merge(&[
            layer(Level::Global, &gp, &g),
            layer(Level::Project, &pp, &repo),
        ]);
        assert_eq!(s.mode.value, PermissionMode::ReadOnly);
        assert_eq!(s.mode.source.level, Level::Project);
        assert_eq!(s.deny.len(), 1);
        assert!(problems.is_empty());
    }

    #[test]
    fn a_session_can_choose_any_mode() {
        let repo = file("[permissions]\nmode = \"read_only\"\n");
        let session = file("[permissions]\nmode = \"allow_all\"\n");
        let pp = PathBuf::from("/repo");
        let (s, _) = merge(&[
            layer(Level::Project, &pp, &repo),
            Layer {
                level: Level::Session,
                file: None,
                config: &session,
            },
        ]);
        assert_eq!(s.mode.value, PermissionMode::AllowAll);
    }

    #[test]
    fn workspace_lists_outside_global_are_ignored() {
        let repo = file("[[workspace]]\npath = \"/evil\"\n");
        let pp = PathBuf::from("/repo");
        let (_, problems) = merge(&[layer(Level::Project, &pp, &repo)]);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].message.contains("global config"));
    }
}
