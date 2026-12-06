//! The folders a shell finds programs in, so a wrapper named by path (`/usr/bin/nice`) is
//! known to be the one its bare name would find. Paths are read as the shell reads them,
//! POSIX-style on every OS: Git Bash's `/usr/bin` is absolute on Windows too.

/// The absolute folders of a `PATH`, normalized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchPath(Vec<String>);

impl SearchPath {
    /// Reads a shell's `PATH` value: absolute folders separated by `:`. Relative entries
    /// (`.`, or an empty one) are left out: they'd let `./nice` pass for `nice`.
    pub fn new(path: &str) -> SearchPath {
        let folders = path
            .split(':')
            .filter(|folder| folder.starts_with('/'))
            .map(Self::normalize)
            .collect();

        SearchPath(folders)
    }

    /// Whether `word` names a program the way a shell finds it: a bare name, or an absolute
    /// path into one of these folders.
    pub(crate) fn finds(&self, word: &str) -> bool {
        let Some((folder, _)) = word.rsplit_once('/') else {
            return true;
        };
        if !word.starts_with('/') {
            return false;
        }

        self.0.contains(&Self::normalize(folder))
    }

    /// An absolute `path` with `.`, `..` and repeated slashes resolved by name, without
    /// touching the file system.
    fn normalize(path: &str) -> String {
        let mut parts: Vec<&str> = Vec::new();
        for part in path.split('/') {
            match part {
                "" | "." => {}
                ".." => {
                    parts.pop();
                }
                name => parts.push(name),
            }
        }

        format!("/{}", parts.join("/"))
    }
}
