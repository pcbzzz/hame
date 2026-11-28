//! Resolving a working directory to its workspace and project, and listing which config
//! files apply there.
//!
//! Paths are expected to be absolute and already canonical (symlinks resolved); the
//! daemon canonicalizes before calling.

use std::path::{Path, PathBuf};

use harness_proto::control::config::Level;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// The deepest registered workspace containing the working directory.
    pub workspace: Option<PathBuf>,
    /// The deepest trusted project containing the working directory.
    pub project: Option<PathBuf>,
    /// If no trusted project contains it: the folder that would be added as its project.
    pub untrusted: Option<PathBuf>,
}

/// Finds where `working_dir` belongs.
///
/// Without a trusted project, the candidate is: inside a workspace, the workspace's direct
/// subfolder containing the working directory (or the workspace root itself, if that's
/// where it is); outside any workspace, the working directory itself.
pub fn locate(working_dir: &Path, workspaces: &[PathBuf], projects: &[PathBuf]) -> Location {
    let deepest = |candidates: &[PathBuf]| {
        candidates
            .iter()
            .filter(|c| working_dir.starts_with(c))
            .max_by_key(|c| c.components().count())
            .cloned()
    };
    let workspace = deepest(workspaces);
    let project = deepest(projects);
    let untrusted = match (&project, &workspace) {
        (Some(_), _) => None,
        (None, Some(root)) => Some(
            working_dir
                .strip_prefix(root)
                .ok()
                .and_then(|rest| rest.components().next())
                .map(|first| root.join(first))
                .unwrap_or_else(|| root.clone()),
        ),
        (None, None) => Some(working_dir.to_path_buf()),
    };
    Location {
        workspace,
        project,
        untrusted,
    }
}

/// The config files that apply at a location, least specific first. Nothing inside an
/// untrusted folder is included (D57). When a project is the workspace root itself, its
/// file counts once, at project level.
pub fn files(global: &Path, location: &Location) -> Vec<(Level, PathBuf)> {
    let mut files = vec![(Level::Global, global.to_path_buf())];
    let harness = |dir: &Path, name: &str| dir.join(".harness").join(name);
    if let Some(workspace) = &location.workspace
        && location.project.as_ref() != Some(workspace)
    {
        files.push((Level::Workspace, harness(workspace, "config.toml")));
    }
    if let Some(project) = &location.project {
        files.push((Level::Project, harness(project, "config.toml")));
        files.push((Level::ProjectLocal, harness(project, "config.local.toml")));
    }
    files
}

/// Expands a leading `~/` in a configured path.
pub fn expand_home(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if path == "~" => home.to_path_buf(),
        None => PathBuf::from(path),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn a_trusted_project_inside_a_workspace() {
        let loc = locate(
            &p("/h/Projects/app/src"),
            &[p("/h/Projects")],
            &[p("/h/Projects/app")],
        );
        assert_eq!(loc.workspace, Some(p("/h/Projects")));
        assert_eq!(loc.project, Some(p("/h/Projects/app")));
        assert_eq!(loc.untrusted, None);
    }

    #[test]
    fn an_untrusted_folder_inside_a_workspace_suggests_the_direct_subfolder() {
        let loc = locate(&p("/h/Projects/cloned/deep/dir"), &[p("/h/Projects")], &[]);
        assert_eq!(loc.project, None);
        assert_eq!(loc.untrusted, Some(p("/h/Projects/cloned")));
        let at_root = locate(&p("/h/Projects"), &[p("/h/Projects")], &[]);
        assert_eq!(at_root.untrusted, Some(p("/h/Projects")));
    }

    #[test]
    fn standalone_projects_and_folders_outside_workspaces() {
        let loc = locate(&p("/srv/tool/x"), &[p("/h/Projects")], &[p("/srv/tool")]);
        assert_eq!(loc.workspace, None);
        assert_eq!(loc.project, Some(p("/srv/tool")));
        let unknown = locate(&p("/srv/other"), &[p("/h/Projects")], &[p("/srv/tool")]);
        assert_eq!(unknown.untrusted, Some(p("/srv/other")));
    }

    #[test]
    fn the_deepest_workspace_and_project_win() {
        let loc = locate(
            &p("/h/a/b/c/d"),
            &[p("/h/a"), p("/h/a/b")],
            &[p("/h/a/b/c"), p("/h/a/b/c/d")],
        );
        assert_eq!(loc.workspace, Some(p("/h/a/b")));
        assert_eq!(loc.project, Some(p("/h/a/b/c/d")));
    }

    #[test]
    fn prefixes_match_whole_components_only() {
        let loc = locate(
            &p("/h/Projects-old/x"),
            &[p("/h/Projects")],
            &[p("/h/Projects-old/x/y")],
        );
        assert_eq!(
            loc.workspace, None,
            "/h/Projects-old is not inside /h/Projects"
        );
        assert_eq!(loc.project, None);
    }

    #[test]
    fn files_skip_untrusted_folders_and_dedupe_root_projects() {
        let g = p("/cfg/config.toml");
        let untrusted = locate(&p("/h/P/new"), &[p("/h/P")], &[]);
        assert_eq!(
            files(&g, &untrusted),
            vec![
                (Level::Global, g.clone()),
                (Level::Workspace, p("/h/P/.harness/config.toml"))
            ]
        );
        let root_project = locate(&p("/h/P"), &[p("/h/P")], &[p("/h/P")]);
        assert_eq!(
            files(&g, &root_project),
            vec![
                (Level::Global, g.clone()),
                (Level::Project, p("/h/P/.harness/config.toml")),
                (Level::ProjectLocal, p("/h/P/.harness/config.local.toml")),
            ]
        );
    }

    #[test]
    fn home_expansion() {
        let home = p("/Users/u");
        assert_eq!(expand_home("~/Projects", &home), p("/Users/u/Projects"));
        assert_eq!(expand_home("~", &home), home);
        assert_eq!(expand_home("/abs", &home), p("/abs"));
    }
}
