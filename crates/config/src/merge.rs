//! Combining levels into the settings that apply, keeping each value's source.
//!
//! - Single values: the most specific level wins.
//! - Rule lists and instructions: added up across levels.
//! - Only levels that may grant (your global config, a session's own choices) can add
//!   allow rules or loosen the permission mode; repo files can only restrict (D68).
//! - The workspace list, the shell and file watching are global-only.

use std::path::Path;

use hame_proto::control::config::{
    ConfigProblem, Level, PermissionMode, ProblemKind, Settings, Source, Sourced,
};

use crate::file::ConfigFile;

/// The permission mode used when no level chooses one.
const DEFAULT_MODE: PermissionMode = PermissionMode::Ask;

/// One level's contribution.
#[derive(Debug, Clone, Copy)]
pub struct Layer<'a> {
    pub level: Level,
    pub file: Option<&'a Path>,
    pub config: &'a ConfigFile,
}

impl Layer<'_> {
    /// Merges layers (least specific first) into settings, plus warnings for anything
    /// ignored.
    pub fn merge(layers: &[Layer<'_>]) -> (Settings, Vec<ConfigProblem>) {
        let mut merged = Merged::default();
        for layer in layers {
            merged.apply(layer);
        }

        (merged.settings, merged.problems)
    }

    fn source(&self) -> Source {
        Source {
            level: self.level,
            file: self.file.map(|f| f.display().to_string()),
        }
    }

    fn sourced<T>(&self, value: T) -> Sourced<T> {
        Sourced {
            value,
            source: self.source(),
        }
    }

    fn sourced_all<'s>(&self, values: &'s [String]) -> impl Iterator<Item = Sourced<String>> + 's {
        let source = self.source();
        values.iter().map(move |value| Sourced {
            value: value.clone(),
            source: source.clone(),
        })
    }
}

/// Settings as merged so far, and the warnings raised on the way.
struct Merged {
    settings: Settings,
    problems: Vec<ConfigProblem>,
}

impl Default for Merged {
    fn default() -> Self {
        let builtin = Source {
            level: Level::Builtin,
            file: None,
        };

        Self {
            settings: Settings {
                model: None,
                reasoning: None,
                fallback: None,
                compaction_threshold: None,
                mode: Sourced {
                    value: DEFAULT_MODE,
                    source: builtin,
                },
                allow: Vec::new(),
                ask: Vec::new(),
                deny: Vec::new(),
                instructions: Vec::new(),
            },
            problems: Vec::new(),
        }
    }
}

impl Merged {
    fn apply(&mut self, layer: &Layer<'_>) {
        self.model(layer);
        if let Some(threshold) = layer.config.compaction.threshold {
            self.settings.compaction_threshold = Some(layer.sourced(threshold));
        }
        self.permissions(layer);
        self.instructions(layer);
        self.workspaces(layer);
        self.shell(layer);
        self.files(layer);
    }

    fn model(&mut self, layer: &Layer<'_>) {
        let model = &layer.config.model;
        if let Some(default) = &model.default {
            self.settings.model = Some(layer.sourced(default.clone()));
        }
        if let Some(reasoning) = &model.reasoning {
            self.settings.reasoning = Some(layer.sourced(reasoning.clone()));
        }
        if let Some(fallback) = &model.fallback {
            self.settings.fallback = Some(layer.sourced(fallback.clone()));
        }
    }

    /// Repo levels may tighten the mode and add ask and deny rules, but never loosen the
    /// mode or add allow rules (D68).
    fn permissions(&mut self, layer: &Layer<'_>) {
        let permissions = &layer.config.permissions;
        let may_grant = layer.level.may_grant();

        if let Some(mode) = permissions.mode {
            if may_grant || !mode.looser_than(self.settings.mode.value) {
                self.settings.mode = layer.sourced(mode);
            } else {
                self.warn(
                    layer,
                    format!(
                        "permission mode `{mode:?}` ignored: project and workspace files can only make permissions stricter"
                    ),
                );
            }
        }

        if may_grant {
            self.settings
                .allow
                .extend(layer.sourced_all(&permissions.allow));
        } else if !permissions.allow.is_empty() {
            self.warn(
                layer,
                format!(
                    "{} allow rule(s) ignored: only your global config and your own approvals can grant permissions",
                    permissions.allow.len()
                ),
            );
        }
        self.settings
            .ask
            .extend(layer.sourced_all(&permissions.ask));
        self.settings
            .deny
            .extend(layer.sourced_all(&permissions.deny));
    }

    fn instructions(&mut self, layer: &Layer<'_>) {
        if let Some(text) = &layer.config.instructions.text {
            self.settings.instructions.push(layer.sourced(text.clone()));
        }
    }

    fn workspaces(&mut self, layer: &Layer<'_>) {
        if layer.level != Level::Global && !layer.config.workspace.is_empty() {
            self.warn(
                layer,
                "workspaces can only be registered in your global config".to_string(),
            );
        }
    }

    fn shell(&mut self, layer: &Layer<'_>) {
        if layer.level != Level::Global && layer.config.shell != Default::default() {
            self.warn(
                layer,
                "the shell can only be set in your global config".to_string(),
            );
        }
    }

    fn files(&mut self, layer: &Layer<'_>) {
        if layer.level != Level::Global && layer.config.files != Default::default() {
            self.warn(
                layer,
                "file watching can only be set in your global config".to_string(),
            );
        }
        if layer.level != Level::Global && layer.config.auto != Default::default() {
            self.warn(
                layer,
                "auto mode's reviewer can only be set in your global config".to_string(),
            );
        }
    }

    fn warn(&mut self, layer: &Layer<'_>, message: String) {
        self.problems.push(ConfigProblem {
            kind: ProblemKind::Warning,
            file: layer
                .file
                .map_or_else(|| format!("{:?}", layer.level), |f| f.display().to_string()),
            message,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn file(text: &str) -> ConfigFile {
        ConfigFile::parse(text).unwrap().config
    }

    fn layer<'a>(level: Level, path: &'a Path, config: &'a ConfigFile) -> Layer<'a> {
        Layer {
            level,
            file: Some(path),
            config,
        }
    }

    #[test]
    fn the_most_specific_single_value_wins_with_its_source() {
        let g = file("[model]\ndefault = \"g\"\nreasoning = \"low\"\nfallback = [\"g/1\"]\n");
        let p = file("[model]\ndefault = \"p\"\nfallback = [\"p/1\", \"p/2\"]\n");
        let (gp, pp) = (PathBuf::from("/g.toml"), PathBuf::from("/p.toml"));
        let (s, _) = Layer::merge(&[
            layer(Level::Global, &gp, &g),
            layer(Level::Project, &pp, &p),
        ]);
        let model = s.model.unwrap();
        assert_eq!(model.value, "p");
        assert_eq!(model.source.file.as_deref(), Some("/p.toml"));
        assert_eq!(
            s.reasoning.unwrap().value,
            "low",
            "unset at project level, so global's"
        );
        assert_eq!(
            s.fallback.unwrap().value,
            ["p/1", "p/2"],
            "a list is one value"
        );
    }

    #[test]
    fn a_more_specific_level_adds_rules_and_instructions_instead_of_replacing_them() {
        let g = file(
            "[permissions]\ndeny = [\"Read(a)\"]\nask = [\"Bash(x)\"]\n[instructions]\ntext = \"one\"\n",
        );
        let w = file("[permissions]\ndeny = [\"Read(b)\"]\n[instructions]\ntext = \"two\"\n");
        let (gp, wp) = (PathBuf::from("/g"), PathBuf::from("/w"));
        let (s, _) = Layer::merge(&[
            layer(Level::Global, &gp, &g),
            layer(Level::Workspace, &wp, &w),
        ]);
        let values = |v: &[Sourced<String>]| v.iter().map(|s| s.value.clone()).collect::<Vec<_>>();
        assert_eq!(values(&s.deny), vec!["Read(a)", "Read(b)"]);
        assert_eq!(values(&s.ask), vec!["Bash(x)"]);
        assert_eq!(values(&s.instructions), vec!["one", "two"]);
    }

    #[test]
    fn a_repo_file_cannot_loosen_the_mode_or_add_allow_rules() {
        let g = file("[permissions]\nmode = \"accept_edits\"\nallow = [\"Bash(ls)\"]\n");
        let repo = file("[permissions]\nmode = \"allow_all\"\nallow = [\"Bash(*)\"]\n");
        let (gp, pp) = (PathBuf::from("/g"), PathBuf::from("/repo"));
        for level in [Level::Workspace, Level::Project, Level::ProjectLocal] {
            let (s, problems) =
                Layer::merge(&[layer(Level::Global, &gp, &g), layer(level, &pp, &repo)]);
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
    fn a_repo_file_can_tighten_the_mode_and_add_deny_rules() {
        let g = file("[permissions]\nmode = \"accept_edits\"\n");
        let repo = file("[permissions]\nmode = \"read_only\"\ndeny = [\"Bash(*)\"]\n");
        let (gp, pp) = (PathBuf::from("/g"), PathBuf::from("/repo"));
        let (s, problems) = Layer::merge(&[
            layer(Level::Global, &gp, &g),
            layer(Level::Project, &pp, &repo),
        ]);
        assert_eq!(s.mode.value, PermissionMode::ReadOnly);
        assert_eq!(s.mode.source.level, Level::Project);
        assert_eq!(s.deny.len(), 1);
        assert!(problems.is_empty());
    }

    #[test]
    fn a_session_can_loosen_a_mode_a_repo_file_tightened() {
        let repo = file("[permissions]\nmode = \"read_only\"\n");
        let session = file("[permissions]\nmode = \"allow_all\"\n");
        let pp = PathBuf::from("/repo");
        let (s, _) = Layer::merge(&[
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
    fn a_repo_file_cannot_register_workspaces() {
        let repo = file("[[workspace]]\npath = \"/evil\"\n");
        let pp = PathBuf::from("/repo");
        let (_, problems) = Layer::merge(&[layer(Level::Project, &pp, &repo)]);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].message.contains("global config"));
    }

    #[test]
    fn a_repo_file_cannot_set_file_watching() {
        let repo = file("[files]\nstop_watching_after = \"never\"\n");
        let pp = PathBuf::from("/repo");
        let (_, problems) = Layer::merge(&[layer(Level::Project, &pp, &repo)]);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].message.contains("global config"));
    }
}
