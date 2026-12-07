//! Glob: files matching a pattern, newest first.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use futures_util::future::BoxFuture;
use hame_proto::conversation::ToolDef;
use ignore::overrides::OverrideBuilder;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Access, Tool, ToolContext, ToolOutput, absolute, blocking, def, input_path, parse};

/// At most this many paths are listed.
const MAX_FILES: usize = 100;

/// Version-control folders: never searched.
pub(super) const VCS_DIRS: &[&str] = &[".git", ".svn", ".hg", ".bzr", ".jj", ".sl"];

pub(crate) struct Glob;

#[derive(Deserialize)]
struct Input {
    pattern: String,
    path: Option<String>,
}

impl Tool for Glob {
    fn def(&self) -> ToolDef {
        def(
            "Glob",
            "Find files by name with a glob pattern like `**/*.rs` or `src/**/*.ts`. Searches \
             `path` (an absolute folder; leave it out for the working directory), including \
             hidden and ignored files. Lists matching paths, most recently modified first, at \
             most 100.",
            json!({
                "pattern": {"type": "string", "description": "The glob pattern"},
                "path": {"type": "string", "description": "The folder to search; leave out for the working directory"},
            }),
            &["pattern"],
        )
    }

    fn access(&self, input: &Value, ctx: &ToolContext) -> Access {
        Access::Read(input_path(input, "path", ctx))
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(blocking(move || match glob(input, &ctx) {
            Ok(output) | Err(output) => output,
        }))
    }
}

fn glob(input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolOutput> {
    let input: Input = parse(input)?;
    let root = search_root(input.path.as_deref(), ctx)?;
    let mut overrides = OverrideBuilder::new(&root);
    overrides
        .add(&input.pattern)
        .map_err(|e| ToolOutput::error(format!("Invalid pattern: {e}")))?;
    let overrides = overrides
        .build()
        .map_err(|e| ToolOutput::error(format!("Invalid pattern: {e}")))?;

    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in walker(&root, false).build().flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let path = entry.path();
        let relative = path.strip_prefix(&root).unwrap_or(path);
        if overrides.matched(relative, false).is_whitelist() {
            let modified = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            found.push((modified, path.to_path_buf()));
        }
    }
    if found.is_empty() {
        return Ok(ToolOutput::text("No files found"));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let total = found.len();
    let mut lines: Vec<String> = found
        .iter()
        .take(MAX_FILES)
        .map(|(_, path)| shown(path, &ctx.working_dir))
        .collect();
    if total > MAX_FILES {
        lines.push(format!(
            "(Showing {MAX_FILES} of {total} matching files. Narrow the pattern or path to see \
             the rest.)"
        ));
    }
    Ok(ToolOutput::text(lines.join("\n")))
}

/// The folder to search: `path` if given (absolute, an existing folder), else the working
/// directory.
pub(super) fn search_root(path: Option<&str>, ctx: &ToolContext) -> Result<PathBuf, ToolOutput> {
    let Some(path) = path.filter(|p| !p.is_empty()) else {
        return Ok(ctx.working_dir.clone());
    };
    let path = absolute(path)?;
    if !path.exists() {
        return Err(ToolOutput::error(format!(
            "Directory does not exist: {}",
            path.display()
        )));
    }
    Ok(path)
}

/// A walk over `root`, skipping version-control folders. `respect_ignores` follows
/// `.gitignore` and friends (Grep does, Glob doesn't); hidden files are always included.
pub(crate) fn walker(root: &Path, respect_ignores: bool) -> ignore::WalkBuilder {
    let mut walk = ignore::WalkBuilder::new(root);
    walk.hidden(false)
        .parents(respect_ignores)
        .ignore(respect_ignores)
        .git_ignore(respect_ignores)
        .git_global(respect_ignores)
        .git_exclude(respect_ignores)
        .require_git(false)
        .filter_entry(|entry| {
            let name = entry.file_name().to_string_lossy();
            !VCS_DIRS.contains(&name.as_ref())
        });
    walk
}

/// A path as shown to the agent: relative to the working directory when it's inside it.
pub(super) fn shown(path: &Path, working_dir: &Path) -> String {
    path.strip_prefix(working_dir)
        .map_or_else(|_| path.display().to_string(), |p| p.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::super::read::tests::{ctx, text};
    use super::*;

    fn touch(dir: &Path, rel: &str, age_secs: u64) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "x").unwrap();
        let when = SystemTime::now() - std::time::Duration::from_secs(age_secs);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    fn run(dir: &Path, input: Value) -> ToolOutput {
        match glob(input, &ctx(dir)) {
            Ok(o) | Err(o) => o,
        }
    }

    #[test]
    fn matches_newest_first_including_hidden_and_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        touch(root, "src/old.rs", 300);
        touch(root, "src/new.rs", 10);
        touch(root, "target/debug/gen.rs", 100);
        touch(root, ".hidden/h.rs", 200);
        touch(root, ".git/objects/x.rs", 1);
        touch(root, "README.md", 1);
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        let out = run(root, json!({"pattern": "**/*.rs"}));
        // Paths print with the OS's own separator.
        assert_eq!(
            text(&out).replace(std::path::MAIN_SEPARATOR, "/"),
            "src/new.rs\ntarget/debug/gen.rs\n.hidden/h.rs\nsrc/old.rs"
        );
        let scoped = run(
            root,
            json!({"pattern": "*.rs", "path": root.join("src").display().to_string()}),
        );
        assert_eq!(
            text(&scoped).replace(std::path::MAIN_SEPARATOR, "/"),
            "src/new.rs\nsrc/old.rs"
        );
        assert_eq!(
            text(&run(root, json!({"pattern": "*.py"}))),
            "No files found"
        );
        let missing = run(
            root,
            json!({"pattern": "*", "path": root.join("nope").display().to_string()}),
        );
        assert!(missing.is_error);
    }

    #[test]
    fn long_lists_are_cut_with_a_note() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..105 {
            touch(dir.path(), &format!("f{i}.txt"), i);
        }
        let out = text(&run(dir.path(), json!({"pattern": "*.txt"})));
        assert_eq!(out.lines().count(), 101);
        assert!(out.ends_with(
            "(Showing 100 of 105 matching files. Narrow the pattern or path to see the rest.)"
        ));
    }
}
