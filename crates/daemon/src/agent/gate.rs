//! The permission check before a tool call runs: the session's rules (config and stored
//! grants), mode and folders, decided by `hame_permissions`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use hame_permissions::{Anchors, Context, Decision, Rule, RuleSet};
use hame_platform::paths::Paths;
use hame_proto::control::config::{Level, Sourced};
use hame_proto::control::session::{GrantScope, Remember, SessionId, SessionInfo};
use hame_store::{Grant, Store};
use tracing::warn;

use crate::commands::shell::Shells;
use crate::config::ConfigService;
use crate::tools::Access;

/// Decides tool calls. An interface so tests can use fixed rules.
pub(crate) trait Gate: Send + Sync {
    fn check<'a>(
        &'a self,
        session: &'a SessionInfo,
        tool: &'a str,
        access: &'a Access,
    ) -> BoxFuture<'a, Decision>;

    /// Stores rules the user chose to allow from now on.
    fn remember<'a>(
        &'a self,
        session: SessionId,
        working_dir: &'a str,
        remember: &'a Remember,
    ) -> BoxFuture<'a, Result<(), String>>;
}

/// The real gate: rules and mode from config, grants from the store.
pub(crate) struct ConfiguredGate {
    pub config: Arc<ConfigService>,
    pub store: Arc<Store>,
    pub paths: Paths,
    pub home: PathBuf,
    /// The shell commands run in, and each session's snapshot of it, whose `PATH` says
    /// where commands find programs.
    pub shells: Arc<Shells>,
}

impl ConfiguredGate {
    /// Built-in protections: hame's own folders, never readable or writable by agents
    /// (the session's own folders are let through by `session_dirs`).
    fn forbidden(&self) -> Vec<PathBuf> {
        vec![
            self.paths.config.clone(),
            self.paths.data.clone(),
            self.paths.state.clone(),
            self.paths.runtime.clone(),
            self.paths.cache.clone(),
            self.paths.temp.clone(),
        ]
    }
}

impl Gate for ConfiguredGate {
    fn check<'a>(
        &'a self,
        session: &'a SessionInfo,
        tool: &'a str,
        access: &'a Access,
    ) -> BoxFuture<'a, Decision> {
        Box::pin(async move {
            let (working_dir, own_mode) = (session.current_dir.as_str(), session.mode);
            let session = session.id;
            let resolution = match self.config.resolve(working_dir).await {
                Ok((resolution, _)) => resolution,
                Err(e) => {
                    return Decision::Ask {
                        reason: format!("the settings couldn't be read: {}", e.message),
                        suggestions: Vec::new(),
                    };
                }
            };
            let cwd = PathBuf::from(&resolution.working_dir);
            let project = resolution.project.map(PathBuf::from);
            let workspace = resolution.workspace.map(PathBuf::from);
            let project_root = project.clone().unwrap_or_else(|| cwd.clone());

            let anchors_for = |level: Level| -> PathBuf {
                match level {
                    Level::Global => self.config.global_dir().to_path_buf(),
                    Level::Workspace => workspace.clone().unwrap_or_else(|| project_root.clone()),
                    _ => project_root.clone(),
                }
            };
            let parse = |list: &[Sourced<String>]| -> Vec<Rule> {
                list.iter()
                    .filter_map(|rule| {
                        let root = anchors_for(rule.source.level);
                        parse_rule(&rule.value, &root, &cwd, &self.home)
                    })
                    .collect()
            };
            let settings = &resolution.settings;
            let mut rules = RuleSet {
                deny: parse(&settings.deny),
                ask: parse(&settings.ask),
                allow: parse(&settings.allow),
            };
            let folders: Vec<String> = [&project, &workspace]
                .into_iter()
                .flatten()
                .map(|p| p.display().to_string())
                .collect();
            match self
                .store
                .read(move |r| r.grants().applying(session, &folders))
                .await
            {
                Ok(grants) => {
                    for grant in grants {
                        let root = match grant.scope {
                            GrantScope::Session => project_root.clone(),
                            GrantScope::Project | GrantScope::Workspace => {
                                PathBuf::from(&grant.key)
                            }
                        };
                        rules
                            .allow
                            .extend(parse_rule(&grant.rule, &root, &cwd, &self.home));
                    }
                }
                Err(e) => warn!(error = %e, "can't read permission grants"),
            }

            let session_key = session.to_string();
            let session_dirs = vec![
                self.paths.session_temp(&session_key),
                self.paths.session_results(&session_key),
            ];
            let roots = vec![project_root.clone()];
            let forbidden = self.forbidden();
            // Only commands need the session's shell, and the first one takes its snapshot.
            let search_path = match access {
                Access::Command(_) => Some(self.shells.session(session).await),
                _ => None,
            };
            let parsed = match (access, self.shells.powershell()) {
                (Access::PowerShell(command), Some(powershell)) => {
                    Some(powershell.parse(command).await)
                }
                _ => None,
            };
            let ctx = Context {
                mode: own_mode.unwrap_or(settings.mode.value),
                cwd: &cwd,
                roots: &roots,
                home: &self.home,
                shell: self.shells.kind(),
                search_path: search_path
                    .as_ref()
                    .map_or(&self.shells.fallback, |shell| &shell.search_path),
                rules: &rules,
                forbidden: &forbidden,
                session_dirs: &session_dirs,
            };
            access.decide(tool, &ctx, parsed.as_ref())
        })
    }

    fn remember<'a>(
        &'a self,
        session: SessionId,
        working_dir: &'a str,
        remember: &'a Remember,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            let (location, _) = self
                .config
                .locate(working_dir)
                .await
                .map_err(|e| e.message)?;
            let key = match remember.scope {
                GrantScope::Session => session.to_string(),
                GrantScope::Project => location
                    .project
                    .ok_or("the session isn't in a project")?
                    .display()
                    .to_string(),
                GrantScope::Workspace => location
                    .workspace
                    .ok_or("the session's project isn't in a workspace")?
                    .display()
                    .to_string(),
            };
            let grants = remember
                .rules
                .iter()
                .map(|rule| Grant {
                    scope: remember.scope,
                    key: key.clone(),
                    rule: rule.clone(),
                })
                .collect::<Vec<_>>();
            self.store
                .write(move |w| w.grants().add(&grants))
                .await
                .map_err(|e| e.to_string())
        })
    }
}

fn parse_rule(text: &str, root: &Path, cwd: &Path, home: &Path) -> Option<Rule> {
    let anchors = Anchors { root, cwd, home };
    match Rule::parse(text, &anchors) {
        Ok(rule) => Some(rule),
        Err(e) => {
            warn!(rule = text, error = %e, "ignoring a permission rule that doesn't parse");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::shell::LoginShell;
    use hame_proto::control::config::PermissionMode;
    use uuid::Uuid;

    struct Env {
        _dir: tempfile::TempDir,
        root: PathBuf,
        paths: Paths,
        store: Arc<Store>,
        gate: ConfiguredGate,
    }

    async fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let paths = Paths::in_folder(&root.join("home"));
        let store = Store::open(&paths.database()).unwrap();
        let config = ConfigService::start(&paths, root.join("user"), store.clone());
        let gate = ConfiguredGate {
            config,
            store: store.clone(),
            paths: paths.clone(),
            home: root.join("user"),
            shells: Arc::new(
                Shells::new(
                    Some(LoginShell {
                        path: "/bin/zsh".into(),
                        kind: hame_shell::Shell::Zsh,
                    }),
                    None,
                    paths.clone(),
                    root.join("user"),
                    hame_shell::SearchPath::new("/usr/bin:/bin"),
                )
                .unwrap(),
            ),
        };
        Env {
            _dir: dir,
            root,
            paths,
            store,
            gate,
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    impl Env {
        async fn project(&self, name: &str) -> String {
            let dir = self.root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.display().to_string();
            self.gate.config.add_project(&path).await.unwrap();
            path
        }

        async fn check(&self, session: SessionId, wd: &str, access: Access) -> Decision {
            self.check_in(None, session, wd, access).await
        }

        /// Checks `access` for a session whose own mode is `mode`.
        async fn check_in(
            &self,
            mode: Option<PermissionMode>,
            session: SessionId,
            wd: &str,
            access: Access,
        ) -> Decision {
            let session = SessionInfo {
                id: session,
                title: None,
                working_dir: wd.to_string(),
                current_dir: wd.to_string(),
                created_at: 0,
                archived: false,
                last_seq: 0,
                state: Default::default(),
                model: None,
                reasoning: None,
                mode,
            };

            self.gate.check(&session, "Shell", &access).await
        }
    }

    fn is_ask(d: &Decision) -> bool {
        matches!(d, Decision::Ask { .. })
    }

    #[tokio::test]
    async fn a_sessions_own_mode_decides_in_place_of_the_configs() {
        let env = env().await;
        let app = env.project("app").await;
        let s = Uuid::now_v7();
        let edit = || Access::Write(Path::new(&app).join("src/main.rs"));

        let config = env.check(s, &app, edit()).await;
        let read_only = env
            .check_in(Some(PermissionMode::ReadOnly), s, &app, edit())
            .await;
        let accept_edits = env
            .check_in(Some(PermissionMode::AcceptEdits), s, &app, edit())
            .await;

        assert!(is_ask(&config), "{config:?}");
        assert!(matches!(read_only, Decision::Deny { .. }), "{read_only:?}");
        assert_eq!(accept_edits, Decision::Allow);
    }

    #[tokio::test]
    async fn rules_come_from_config_with_their_anchors() {
        let env = env().await;
        let app = env.project("app").await;
        write(
            &env.paths.config.join("config.toml"),
            "[permissions]\nallow = [\"Bash(cargo test *)\"]\n",
        );
        // A repo file can deny (anchored at the project) but not allow.
        write(
            &Path::new(&app).join(".hame/config.toml"),
            "[permissions]\ndeny = [\"Edit(/secrets/**)\"]\nallow = [\"Bash(curl *)\"]\n",
        );
        let s = Uuid::now_v7();
        let cmd = |c: &str| Access::Command(c.to_string());
        assert_eq!(
            env.check(s, &app, cmd("cargo test -p x")).await,
            Decision::Allow
        );
        assert!(is_ask(&env.check(s, &app, cmd("curl example.com")).await));
        let secret = Access::Write(Path::new(&app).join("secrets/key"));
        assert!(matches!(
            env.check(s, &app, secret).await,
            Decision::Deny { .. }
        ));
        // Reads inside the project run; hame's own folders are off limits, except the
        // session's own.
        let inside = Access::Read(Path::new(&app).join("src/main.rs"));
        assert_eq!(env.check(s, &app, inside).await, Decision::Allow);
        let db = Access::Read(env.paths.database());
        assert!(matches!(
            env.check(s, &app, db).await,
            Decision::Deny { .. }
        ));
        let scratch = Access::Write(env.paths.session_temp(&s.to_string()).join("notes.txt"));
        assert_eq!(env.check(s, &app, scratch).await, Decision::Allow);
        let other_session = Access::Read(env.paths.session_temp("someone-else").join("x"));
        assert!(matches!(
            env.check(s, &app, other_session).await,
            Decision::Deny { .. }
        ));
    }

    #[tokio::test]
    async fn remembered_grants_apply_in_their_scope() {
        let env = env().await;
        let app = env.project("app").await;
        let other = env.project("other").await;
        let (s1, s2) = (Uuid::now_v7(), Uuid::now_v7());
        let make = || Access::Command("make build".to_string());
        assert!(is_ask(&env.check(s1, &app, make()).await));

        let session_only = Remember {
            rules: vec!["Bash(make *)".into()],
            scope: GrantScope::Session,
        };
        env.gate.remember(s1, &app, &session_only).await.unwrap();
        assert_eq!(env.check(s1, &app, make()).await, Decision::Allow);
        assert!(is_ask(&env.check(s2, &app, make()).await));

        let project = Remember {
            rules: vec!["Bash(make *)".into()],
            scope: GrantScope::Project,
        };
        env.gate.remember(s2, &app, &project).await.unwrap();
        assert_eq!(env.check(s2, &app, make()).await, Decision::Allow);
        assert!(is_ask(&env.check(s2, &other, make()).await));

        // Not in a workspace: a workspace grant has nowhere to go.
        let workspace = Remember {
            rules: vec!["Bash(make *)".into()],
            scope: GrantScope::Workspace,
        };
        assert!(env.gate.remember(s2, &app, &workspace).await.is_err());
        assert_eq!(
            env.store
                .read(move |r| r.grants().applying(s2, &[app]))
                .await
                .unwrap()
                .len(),
            1
        );
    }
}
