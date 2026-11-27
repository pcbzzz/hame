//! Paths: resolving them without touching the filesystem, telling whether they're inside
//! a folder, and the protected paths whose writes always ask (docs/architecture/tools.md).

use std::path::{Component, Path, PathBuf};

/// Folders whose contents run code or configure tools: writes ask in Ask and Accept-edits
/// modes whatever the allow rules say.
const PROTECTED_DIRS: &[&str] = &[
    ".git",
    ".harness",
    ".vscode",
    ".idea",
    ".husky",
    ".cargo",
    ".devcontainer",
    ".yarn",
    ".mvn",
];

const PROTECTED_FILES: &[&str] = &[
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".bash_aliases",
    ".zshrc",
    ".zprofile",
    ".zshenv",
    ".zlogin",
    ".zlogout",
    ".profile",
    ".envrc",
    ".ripgreprc",
    ".npmrc",
    ".yarnrc",
    ".yarnrc.yml",
    ".pnp.cjs",
    ".pnp.loader.mjs",
    ".pnpmfile.cjs",
    "bunfig.toml",
    ".bunfig.toml",
    ".bazelrc",
    ".bazelversion",
    ".bazeliskrc",
    "pyrightconfig.json",
    ".pre-commit-config.yaml",
    "lefthook.yml",
    "lefthook.yaml",
    ".lefthook.yml",
    ".lefthook.yaml",
    "gradle-wrapper.properties",
    "maven-wrapper.properties",
    ".devcontainer.json",
    ".mcp.json",
];

/// Whether writing to `path` should always ask. Names compare case-insensitively, since
/// macOS and Windows filesystems usually don't care.
pub fn protected(path: &Path) -> bool {
    let name_is = |name: &std::ffi::OsStr, list: &[&str]| {
        let name = name.to_string_lossy();
        list.iter().any(|p| p.eq_ignore_ascii_case(&name))
    };
    if path
        .file_name()
        .is_some_and(|n| name_is(n, PROTECTED_FILES))
    {
        return true;
    }
    path.components().any(|c| match c {
        Component::Normal(name) => name_is(name, PROTECTED_DIRS),
        _ => false,
    })
}

/// `path` made absolute against `cwd` (`~` against `home`), with `.` and `..` removed
/// lexically. Symlinks aren't followed; tools that touch files canonicalize first.
pub fn resolve(path: &str, cwd: &Path, home: &Path) -> PathBuf {
    let joined = if let Some(rest) = path.strip_prefix("~/") {
        home.join(rest)
    } else if path == "~" {
        home.to_path_buf()
    } else {
        cwd.join(path)
    };
    normalize(&joined)
}

pub fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Whether `path` is `dir` or inside it.
pub fn inside(path: &Path, dir: &Path) -> bool {
    path.starts_with(dir)
}

pub fn inside_any(path: &Path, dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|d| inside(path, d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_paths() {
        for p in [
            "/w/.git/config",
            "/w/.harness/config.toml",
            "/home/me/.zshrc",
            "/w/.GITMODULES",
            "/w/.vscode/settings.json",
        ] {
            assert!(protected(Path::new(p)), "{p}");
        }
        for p in [
            "/w/src/main.rs",
            "/w/gitconfig.md",
            "/w/.github/workflows/ci.yml",
        ] {
            assert!(!protected(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn resolving() {
        let cwd = Path::new("/w/app");
        let home = Path::new("/home/me");
        assert_eq!(resolve("src/../x", cwd, home), PathBuf::from("/w/app/x"));
        assert_eq!(resolve("../other", cwd, home), PathBuf::from("/w/other"));
        assert_eq!(
            resolve("/etc/hosts", cwd, home),
            PathBuf::from("/etc/hosts")
        );
        assert_eq!(
            resolve("~/.ssh/id", cwd, home),
            PathBuf::from("/home/me/.ssh/id")
        );
        assert!(inside(&resolve("x/y", cwd, home), cwd));
        assert!(!inside(&resolve("../app2", cwd, home), cwd));
    }
}
