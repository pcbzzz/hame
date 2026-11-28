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

impl Location {
    /// Finds where `working_dir` belongs.
    ///
    /// Without a trusted project, the candidate is: inside a workspace, the workspace's
    /// direct subfolder containing the working directory (or the workspace root itself, if
    /// that's where it is); outside any workspace, the working directory itself.
    pub fn find(working_dir: &Path, workspaces: &[PathBuf], projects: &[PathBuf]) -> Self {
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

        Self {
            workspace,
            project,
            untrusted,
        }
    }

    /// The config files that apply here, least specific first. Nothing inside an untrusted
    /// folder is included (D57). When a project is the workspace root itself, its file
    /// counts once, at project level.
    pub fn files(&self, global: &Path) -> Vec<(Level, PathBuf)> {
        let harness = |dir: &Path, name: &str| dir.join(".harness").join(name);
        let mut files = vec![(Level::Global, global.to_path_buf())];
        if let Some(workspace) = &self.workspace
            && self.project.as_ref() != Some(workspace)
        {
            files.push((Level::Workspace, harness(workspace, "config.toml")));
        }
        if let Some(project) = &self.project {
            files.push((Level::Project, harness(project, "config.toml")));
            files.push((Level::ProjectLocal, harness(project, "config.local.toml")));
        }

        files
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn a_folder_in_a_trusted_project_belongs_to_it_and_its_workspace() {
        let loc = Location::find(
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
        let loc = Location::find(&p("/h/Projects/cloned/deep/dir"), &[p("/h/Projects")], &[]);
        assert_eq!(loc.project, None);
        assert_eq!(loc.untrusted, Some(p("/h/Projects/cloned")));
        let at_root = Location::find(&p("/h/Projects"), &[p("/h/Projects")], &[]);
        assert_eq!(at_root.untrusted, Some(p("/h/Projects")));
    }

    #[test]
    fn folders_outside_any_workspace_still_find_their_project() {
        let loc = Location::find(&p("/srv/tool/x"), &[p("/h/Projects")], &[p("/srv/tool")]);
        assert_eq!(loc.workspace, None);
        assert_eq!(loc.project, Some(p("/srv/tool")));
        let unknown = Location::find(&p("/srv/other"), &[p("/h/Projects")], &[p("/srv/tool")]);
        assert_eq!(unknown.untrusted, Some(p("/srv/other")));
    }

    #[test]
    fn the_deepest_workspace_and_project_win() {
        let loc = Location::find(
            &p("/h/a/b/c/d"),
            &[p("/h/a"), p("/h/a/b")],
            &[p("/h/a/b/c"), p("/h/a/b/c/d")],
        );
        assert_eq!(loc.workspace, Some(p("/h/a/b")));
        assert_eq!(loc.project, Some(p("/h/a/b/c/d")));
    }

    #[test]
    fn prefixes_match_whole_components_only() {
        let loc = Location::find(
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
    fn an_untrusted_folders_files_are_never_read_and_a_root_project_counts_once() {
        let g = p("/cfg/config.toml");
        let untrusted = Location::find(&p("/h/P/new"), &[p("/h/P")], &[]);
        assert_eq!(
            untrusted.files(&g),
            vec![
                (Level::Global, g.clone()),
                (Level::Workspace, p("/h/P/.harness/config.toml"))
            ]
        );
        let root_project = Location::find(&p("/h/P"), &[p("/h/P")], &[p("/h/P")]);
        assert_eq!(
            root_project.files(&g),
            vec![
                (Level::Global, g.clone()),
                (Level::Project, p("/h/P/.harness/config.toml")),
                (Level::ProjectLocal, p("/h/P/.harness/config.local.toml")),
            ]
        );
    }
}
