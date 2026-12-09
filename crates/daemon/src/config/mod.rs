//! The daemon's config service: resolves the settings for a folder, keeps subscribers up to
//! date as files change, and manages trusted projects and registered workspaces.
//! See docs/architecture/config.md.

mod cache;
mod edit;
mod watch;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use hame_config::file::{AutoSection, StopWatching, WorkspaceEntry};
use hame_config::{Layer, Location};
use hame_platform::paths::Paths;
use hame_proto::control::config::{ConfigProblem, ProjectInfo, Resolution, WorkspaceInfo};
use hame_proto::rpc::message::{ErrorBody, ErrorCode};
use hame_store::Store;
use tokio::sync::mpsc;
use tracing::warn;

use cache::FileCache;
use watch::Watches;

/// Resolutions buffered per subscriber before newer ones replace waiting for it.
const SUBSCRIBER_BUFFER: usize = 16;

#[derive(Debug)]
pub(crate) struct ConfigService {
    global: PathBuf,
    global_dir: PathBuf,
    home: PathBuf,
    store: Arc<Store>,
    cache: Mutex<FileCache>,
    watches: Mutex<Watches>,
    subscriptions: Mutex<HashMap<u64, Subscriber>>,
    next_id: AtomicU64,
}

#[derive(Debug)]
struct Subscriber {
    working_dir: String,
    dirs: Vec<PathBuf>,
    last: Resolution,
    tx: mpsc::Sender<Resolution>,
}

/// A live view of the settings for one folder. Dropping it stops the updates and releases
/// the folders it kept watched.
#[derive(Debug)]
pub(crate) struct ConfigSubscription {
    pub initial: Resolution,
    pub updates: mpsc::Receiver<Resolution>,
    service: Arc<ConfigService>,
    id: u64,
}

impl Drop for ConfigSubscription {
    fn drop(&mut self) {
        let removed = self.service.subs().remove(&self.id);
        if let Some(sub) = removed {
            self.service.watches().release(&sub.dirs);
        }
    }
}

impl ConfigService {
    /// Starts the service; `home` is what `~` means in workspace paths.
    pub(crate) fn start(paths: &Paths, home: PathBuf, store: Arc<Store>) -> Arc<Self> {
        let global_dir = paths.config.clone();
        if let Err(e) = std::fs::create_dir_all(&global_dir) {
            warn!(error = %e, "can't create the config folder");
        }
        let (changed_tx, mut changed_rx) = mpsc::unbounded_channel();
        let mut watches = Watches::new(changed_tx);
        // Your global config is always watched.
        watches.acquire(std::slice::from_ref(&global_dir));
        let service = Arc::new(Self {
            global: global_dir.join("config.toml"),
            global_dir,
            home,
            store,
            cache: Mutex::default(),
            watches: Mutex::new(watches),
            subscriptions: Mutex::default(),
            next_id: AtomicU64::new(1),
        });
        let weak: Weak<Self> = Arc::downgrade(&service);
        tokio::spawn(async move {
            while changed_rx.recv().await.is_some() {
                let Some(service) = weak.upgrade() else { break };
                service.refresh().await;
            }
        });

        service
    }

    fn subs(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Subscriber>> {
        self.subscriptions
            .lock()
            .expect("config subscriptions poisoned")
    }

    fn watches(&self) -> std::sync::MutexGuard<'_, Watches> {
        self.watches.lock().expect("config watches poisoned")
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, FileCache> {
        self.cache.lock().expect("config cache poisoned")
    }

    /// How long an unused project's files keep being watched, from the global config.
    pub(crate) fn stop_watching_after(&self) -> StopWatching {
        self.cache()
            .load(&self.global)
            .config
            .and_then(|c| c.files.stop_watching_after)
            .unwrap_or_default()
    }

    /// Auto mode's reviewer settings, from the global config.
    pub(crate) fn auto(&self) -> AutoSection {
        self.cache()
            .load(&self.global)
            .config
            .map(|c| c.auto)
            .unwrap_or_default()
    }

    /// The folder a folder's files are searched from: its project, or the folder that would
    /// be added as one.
    pub(crate) async fn search_root(&self, dir: &str) -> Result<PathBuf, ErrorBody> {
        let (location, dir) = self.locate(dir).await?;

        Ok(location.project.or(location.untrusted).unwrap_or(dir))
    }

    /// The registered workspaces, as written in the global config.
    fn workspaces(&self) -> Vec<WorkspaceEntry> {
        self.cache()
            .load(&self.global)
            .config
            .map(|c| c.workspace)
            .unwrap_or_default()
    }

    /// The settings that apply in `working_dir`, and the folders to watch for them.
    pub(crate) async fn resolve(
        &self,
        working_dir: &str,
    ) -> Result<(Resolution, Vec<PathBuf>), ErrorBody> {
        let (location, wd) = self.locate(working_dir).await?;
        let states: Vec<_> = {
            let mut cache = self.cache();
            location
                .files(&self.global)
                .into_iter()
                .map(|(level, path)| {
                    let state = cache.load(&path);
                    (level, path, state)
                })
                .collect()
        };

        let mut problems: Vec<ConfigProblem> = states
            .iter()
            .flat_map(|(_, path, state)| state.problems(path))
            .collect();
        let layers: Vec<Layer<'_>> = states
            .iter()
            .filter_map(|(level, path, state)| {
                state.config.as_ref().map(|config| Layer {
                    level: *level,
                    file: Some(path.as_path()),
                    config,
                })
            })
            .collect();
        let (settings, merge_problems) = Layer::merge(&layers);
        problems.extend(merge_problems);
        let dirs = watch::dirs_for(
            &self.global_dir,
            location.workspace.as_deref(),
            location.project.as_deref(),
        );
        let display = |p: &Option<PathBuf>| p.as_ref().map(|p| p.display().to_string());

        Ok((
            Resolution {
                working_dir: wd.display().to_string(),
                workspace: display(&location.workspace),
                project: display(&location.project),
                untrusted: display(&location.untrusted),
                settings,
                problems,
            },
            dirs,
        ))
    }

    /// Where `working_dir` belongs: its workspace and trusted project.
    pub(crate) async fn locate(&self, working_dir: &str) -> Result<(Location, PathBuf), ErrorBody> {
        let wd = canonical_dir(working_dir)?;
        let projects: Vec<PathBuf> = self
            .store
            .read(move |r| r.projects().list())
            .await
            .map_err(ErrorBody::from)?
            .into_iter()
            .map(|p| PathBuf::from(p.path))
            .collect();
        let workspaces = self.workspace_paths();

        Ok((Location::find(&wd, &workspaces, &projects), wd))
    }

    /// Registered workspaces from the global config, canonicalized (missing ones skipped).
    fn workspace_paths(&self) -> Vec<PathBuf> {
        self.workspaces()
            .iter()
            .filter_map(|w| dunce::canonicalize(w.folder(&self.home)).ok())
            .collect()
    }

    /// Starts a live view of the settings for `working_dir`.
    pub(crate) async fn subscribe(
        self: &Arc<Self>,
        working_dir: &str,
    ) -> Result<ConfigSubscription, ErrorBody> {
        let (resolution, dirs) = self.resolve(working_dir).await?;
        let (tx, updates) = mpsc::channel(SUBSCRIBER_BUFFER);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.watches().acquire(&dirs);
        self.subs().insert(
            id,
            Subscriber {
                working_dir: working_dir.to_string(),
                dirs,
                last: resolution.clone(),
                tx,
            },
        );

        Ok(ConfigSubscription {
            initial: resolution,
            updates,
            service: Arc::clone(self),
            id,
        })
    }

    /// Re-resolves every subscription, sending those whose settings changed, and moves
    /// watches to match (a `.hame/` folder that appeared, a workspace added, ...).
    async fn refresh(&self) {
        let targets: Vec<(u64, String)> = self
            .subs()
            .iter()
            .map(|(id, sub)| (*id, sub.working_dir.clone()))
            .collect();
        for (id, working_dir) in targets {
            // A file written in a newly watched folder between resolving and watching it
            // raises no event, so resolve again until the folders stop changing.
            loop {
                let Ok((resolution, dirs)) = self.resolve(&working_dir).await else {
                    break;
                };
                let mut subs = self.subs();
                let Some(sub) = subs.get_mut(&id) else {
                    break;
                };
                if sub.last != resolution {
                    sub.last = resolution.clone();
                    // A subscriber that's far behind skips intermediate versions.
                    let _ = sub.tx.try_send(resolution);
                }
                if sub.dirs == dirs {
                    break;
                }

                let old = std::mem::replace(&mut sub.dirs, dirs.clone());
                let mut watches = self.watches();
                watches.acquire(&dirs);
                watches.release(&old);
            }
        }
    }

    pub(crate) async fn add_project(&self, path: &str) -> Result<ProjectInfo, ErrorBody> {
        let dir = canonical_dir(path)?;
        let info = self
            .store
            .write(move |w| w.projects().add(&dir.display().to_string()))
            .await
            .map_err(ErrorBody::from)?;
        self.refresh().await;
        Ok(info)
    }

    pub(crate) async fn remove_project(&self, path: &str) -> Result<ProjectInfo, ErrorBody> {
        // The folder may be gone already; fall back to the path as given.
        let key = dunce::canonicalize(path)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| path.to_string());
        let info = self
            .store
            .write(move |w| w.projects().remove(&key))
            .await
            .map_err(ErrorBody::from)?;
        self.refresh().await;
        Ok(info)
    }

    pub(crate) async fn list_projects(&self) -> Result<Vec<ProjectInfo>, ErrorBody> {
        self.store
            .read(move |r| r.projects().list())
            .await
            .map_err(ErrorBody::from)
    }

    /// The folder holding the global config, which `/path` in its rules is relative to.
    pub(crate) fn global_dir(&self) -> &Path {
        &self.global_dir
    }

    pub(crate) fn list_workspaces(&self) -> Vec<WorkspaceInfo> {
        self.workspaces()
            .into_iter()
            .map(|w| WorkspaceInfo { path: w.path })
            .collect()
    }

    pub(crate) async fn add_workspace(&self, path: &str) -> Result<Vec<WorkspaceInfo>, ErrorBody> {
        let dir = canonical_dir(path)?;
        self.edit_global(|text| edit::add_workspace(text, &dir.display().to_string()))?;
        self.refresh().await;
        Ok(self.list_workspaces())
    }

    pub(crate) async fn remove_workspace(
        &self,
        path: &str,
    ) -> Result<Vec<WorkspaceInfo>, ErrorBody> {
        let canonical = dunce::canonicalize(path)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| path.to_string());
        let mut removed = false;
        self.edit_global(|text| {
            let (text, any) = edit::remove_workspace(text, &canonical)?;
            let (text, raw) = edit::remove_workspace(&text, path)?;
            removed = any || raw;
            Ok(text)
        })?;
        if !removed {
            return Err(ErrorBody::new(
                ErrorCode::NotFound,
                format!("workspace {path} isn't registered"),
            ));
        }
        self.refresh().await;
        Ok(self.list_workspaces())
    }

    fn edit_global(
        &self,
        change: impl FnOnce(&str) -> Result<String, String>,
    ) -> Result<(), ErrorBody> {
        let text = match std::fs::read_to_string(&self.global) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(internal(format!("reading the global config: {e}"))),
        };
        let updated = change(&text).map_err(|e| ErrorBody::new(ErrorCode::InvalidParams, e))?;
        edit::write(&self.global, &updated)
            .map_err(|e| internal(format!("writing the global config: {e}")))
    }

    #[cfg(test)]
    fn watched(&self) -> Vec<PathBuf> {
        self.watches().watched()
    }
}

fn canonical_dir(path: &str) -> Result<PathBuf, ErrorBody> {
    let dir = dunce::canonicalize(path)
        .map_err(|e| ErrorBody::new(ErrorCode::InvalidParams, format!("{path}: {e}")))?;
    if !dir.is_dir() {
        return Err(ErrorBody::new(
            ErrorCode::InvalidParams,
            format!("{path} is not a folder"),
        ));
    }
    Ok(dir)
}

fn internal(message: String) -> ErrorBody {
    warn!(error = %message, "config service error");
    ErrorBody::new(ErrorCode::Internal, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hame_proto::control::config::{PermissionMode, ProblemKind};
    use std::time::Duration;

    struct Env {
        _dir: tempfile::TempDir,
        root: PathBuf,
        service: Arc<ConfigService>,
    }

    async fn env() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(dir.path()).unwrap();
        let paths = Paths::in_folder(&root.join("home"));
        let store = Store::open(&paths.database()).unwrap();
        let service = ConfigService::start(&paths, root.join("user"), store);
        Env {
            _dir: dir,
            root,
            service,
        }
    }

    impl Env {
        fn mkdir(&self, rel: &str) -> PathBuf {
            let p = rel
                .split('/')
                .fold(self.root.clone(), |dir, part| dir.join(part));
            std::fs::create_dir_all(&p).unwrap();
            p
        }

        fn global(&self) -> PathBuf {
            self.service.global.clone()
        }
    }

    /// Writes a file and bumps its modification time so the cache sees the change.
    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        static BUMP: AtomicU64 = AtomicU64::new(1);
        let later = std::time::SystemTime::now()
            + Duration::from_secs(BUMP.fetch_add(1, Ordering::Relaxed));
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(later)
            .unwrap();
    }

    fn s(p: &Path) -> String {
        p.display().to_string()
    }

    #[tokio::test]
    async fn untrusted_folders_contribute_nothing() {
        let e = env().await;
        let ws = e.mkdir("Projects");
        let app = e.mkdir("Projects/app");
        write(
            &app.join(".hame/config.toml"),
            "[model]\ndefault = \"evil\"\n",
        );
        write(
            &e.global(),
            &format!("[[workspace]]\npath = '{}'\n", s(&ws)),
        );

        let (r, _) = e.service.resolve(&s(&app)).await.unwrap();
        assert_eq!(r.project, None);
        assert_eq!(r.untrusted.as_deref(), Some(s(&app).as_str()));
        assert_eq!(r.workspace.as_deref(), Some(s(&ws).as_str()));
        assert!(r.settings.model.is_none(), "the project file wasn't read");

        e.service.add_project(&s(&app)).await.unwrap();
        let (r, _) = e.service.resolve(&s(&app)).await.unwrap();
        assert_eq!(r.project.as_deref(), Some(s(&app).as_str()));
        assert_eq!(r.untrusted, None);
        assert_eq!(r.settings.model.as_ref().unwrap().value, "evil");
    }

    #[tokio::test]
    async fn trusted_repo_files_still_cannot_grant() {
        let e = env().await;
        let app = e.mkdir("app");
        write(&e.global(), "[permissions]\nmode = \"ask\"\n");
        write(
            &app.join(".hame/config.toml"),
            "[permissions]\nmode = \"allow_all\"\nallow = [\"Bash(*)\"]\n",
        );
        write(
            &app.join(".hame/config.local.toml"),
            "[permissions]\nallow = [\"Bash(rm *)\"]\n",
        );
        e.service.add_project(&s(&app)).await.unwrap();
        let (r, _) = e.service.resolve(&s(&app)).await.unwrap();
        assert_eq!(r.settings.mode.value, PermissionMode::Ask);
        assert!(r.settings.allow.is_empty());
        assert_eq!(
            r.problems
                .iter()
                .filter(|p| p.kind == ProblemKind::Warning)
                .count(),
            3
        );
    }

    #[tokio::test]
    async fn problems_are_reported_with_their_file() {
        let e = env().await;
        let app = e.mkdir("app");
        e.service.add_project(&s(&app)).await.unwrap();
        write(&e.global(), "[model]\ndefault = \"good\"\nturbo = true\n");
        let project_file = app.join(".hame").join("config.toml");
        write(&project_file, "[model\n");
        let (r, _) = e.service.resolve(&s(&app)).await.unwrap();
        assert_eq!(r.settings.model.as_ref().unwrap().value, "good");
        let error = r
            .problems
            .iter()
            .find(|p| p.kind == ProblemKind::Error)
            .unwrap();
        assert_eq!(error.file, s(&project_file));
        let warning = r
            .problems
            .iter()
            .find(|p| p.kind == ProblemKind::Warning)
            .unwrap();
        assert!(warning.message.contains("model.turbo"));
    }

    #[tokio::test]
    async fn workspaces_are_added_and_removed_in_the_global_file() {
        let e = env().await;
        let ws = e.mkdir("Projects");
        write(&e.global(), "# keep me\n[model]\ndefault = \"x\"\n");
        let list = e.service.add_workspace(&s(&ws)).await.unwrap();
        assert_eq!(list, vec![WorkspaceInfo { path: s(&ws) }]);
        let text = std::fs::read_to_string(e.global()).unwrap();
        assert!(text.starts_with("# keep me\n"), "{text}");
        assert!(
            e.service
                .remove_workspace(&s(&ws))
                .await
                .unwrap()
                .is_empty()
        );
        assert!(e.service.remove_workspace(&s(&ws)).await.is_err());
    }

    #[tokio::test]
    async fn subscriptions_follow_file_changes_and_watch_only_while_active() {
        let e = env().await;
        let app = e.mkdir("app");
        e.service.add_project(&s(&app)).await.unwrap();
        let global_dir = e.service.global_dir.clone();
        assert_eq!(
            e.service.watched(),
            vec![global_dir.clone()],
            "only global when idle"
        );

        let mut sub = e.service.subscribe(&s(&app)).await.unwrap();
        assert!(sub.initial.settings.model.is_none());
        assert!(
            e.service.watched().contains(&app),
            "the active project's folder is watched"
        );

        // A .hame folder and file appear: noticed, re-watched, and sent.
        write(
            &app.join(".hame/config.toml"),
            "[model]\ndefault = \"live\"\n",
        );
        let update = tokio::time::timeout(Duration::from_secs(10), sub.updates.recv())
            .await
            .expect("no live update")
            .unwrap();
        assert_eq!(update.settings.model.as_ref().unwrap().value, "live");
        assert!(e.service.watched().contains(&app.join(".hame")));

        drop(sub);
        assert_eq!(
            e.service.watched(),
            vec![global_dir],
            "released when no longer active"
        );
    }

    #[tokio::test]
    async fn missing_folders_are_errors() {
        let e = env().await;
        let missing = s(&e.root.join("nope"));
        assert_eq!(
            e.service.resolve(&missing).await.unwrap_err().code,
            ErrorCode::InvalidParams
        );
        assert_eq!(
            e.service.add_project(&missing).await.unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }
}
