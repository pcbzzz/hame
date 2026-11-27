//! What's known about individual commands: harmless environment variables and wrappers
//! to look past, commands that only read, commands Accept-edits mode allows, and the rule
//! to suggest when one needs approval. Modelled on Claude Code's lists
//! (docs/architecture/tools.md), deliberately narrower where flags would need a full
//! per-flag table: anything not recognized asks.

/// Environment variables that don't change what a command does in a way that matters for
/// permissions. Any other assignment in front of a command stops allow rules matching it.
const SAFE_ENV: &[&str] = &[
    "GOEXPERIMENT",
    "GOOS",
    "GOARCH",
    "CGO_ENABLED",
    "GO111MODULE",
    "RUST_BACKTRACE",
    "RUST_LOG",
    "NODE_ENV",
    "PYTHONUNBUFFERED",
    "PYTHONDONTWRITEBYTECODE",
    "PYTEST_DISABLE_PLUGIN_AUTOLOAD",
    "PYTEST_DEBUG",
    "LANG",
    "LANGUAGE",
    "LC_ALL",
    "LC_CTYPE",
    "LC_TIME",
    "CHARSET",
    "TERM",
    "COLORTERM",
    "NO_COLOR",
    "FORCE_COLOR",
    "TZ",
    "LS_COLORS",
    "LSCOLORS",
    "GREP_COLOR",
    "GREP_COLORS",
    "GCC_COLORS",
    "TIME_STYLE",
    "BLOCK_SIZE",
    "BLOCKSIZE",
    "COLUMNS",
    "LINES",
    "CLICOLOR",
    "CLICOLOR_FORCE",
    "CI",
    "DEBIAN_FRONTEND",
    "GIT_TERMINAL_PROMPT",
];

/// Commands that run another command in ways a prefix rule can't vouch for. A part
/// starting with one of these is never allowed by a rule or as read-only.
const EXEC_WRAPPERS: &[&str] = &[
    "watch",
    "ionice",
    "chrt",
    "setsid",
    "taskset",
    "strace",
    "ltrace",
    "script",
    "flock",
    "unshare",
    "nsenter",
    "sandbox-exec",
    "sudo",
    "doas",
    "pkexec",
    "su",
    "runuser",
    "env",
    "xargs",
    "eval",
    "exec",
    "source",
    ".",
];

/// Shells: never suggested as the start of a rule.
const SHELLS: &[&str] = &[
    "sh", "bash", "zsh", "fish", "csh", "tcsh", "ksh", "mksh", "dash", "ash", "busybox",
];

/// The command as rules see it: harmless variables and plain wrappers removed. `None`
/// when it can't be vouched for (another variable, an exec wrapper, an unknown wrapper
/// flag).
pub fn effective(env: &[(String, String)], words: &[String]) -> Option<Vec<String>> {
    if env
        .iter()
        .any(|(name, _)| !SAFE_ENV.contains(&name.as_str()))
    {
        return None;
    }
    let mut words = words;
    loop {
        let first = words.first()?.as_str();
        if EXEC_WRAPPERS.contains(&first) {
            return None;
        }
        let skip = match first {
            "nohup" | "noglob" => 1,
            "time" => 1 + usize::from(words.get(1).is_some_and(|w| w == "-p")),
            "command" => {
                // `command -v x` asks about x; it doesn't run it.
                if words.get(1).is_some_and(|w| w.starts_with('-')) {
                    return Some(words.to_vec());
                }
                1
            }
            "nice" => match words.get(1).map(String::as_str) {
                Some("-n") => 3,
                Some(w) if w.starts_with('-') && w[1..].parse::<i32>().is_ok() => 2,
                Some(w) if w.starts_with('-') => return None,
                _ => 1,
            },
            "timeout" => {
                let mut i = 1;
                loop {
                    match words.get(i).map(String::as_str) {
                        Some("--foreground" | "--preserve-status" | "-v" | "--verbose") => i += 1,
                        Some("-k" | "-s" | "--kill-after" | "--signal") => i += 2,
                        Some(w) if w.starts_with("--kill-after=") || w.starts_with("--signal=") => {
                            i += 1;
                        }
                        Some(w) if w.starts_with('-') => return None,
                        Some(_) => break,
                        None => return None,
                    }
                }
                // The duration.
                i + 1
            }
            "stdbuf" => {
                let mut i = 1;
                while let Some(w) = words.get(i) {
                    if matches!(w.as_str(), "-i" | "-o" | "-e") {
                        i += 2;
                    } else if w.starts_with("-i") || w.starts_with("-o") || w.starts_with("-e") {
                        i += 1;
                    } else if w.starts_with('-') {
                        return None;
                    } else {
                        break;
                    }
                }
                i
            }
            _ => return Some(words.to_vec()),
        };
        words = words.get(skip..)?;
    }
}

/// Whether a command only reads. `words` is the effective command.
pub fn read_only(words: &[String]) -> bool {
    let Some((first, args)) = words.split_first() else {
        return false;
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match first.as_str() {
        // Read with any arguments.
        "cat" | "head" | "tail" | "wc" | "stat" | "strings" | "hexdump" | "od" | "nl" | "id"
        | "uname" | "free" | "df" | "du" | "locale" | "groups" | "nproc" | "basename"
        | "dirname" | "realpath" | "cut" | "paste" | "tr" | "column" | "tac" | "rev" | "fold"
        | "expand" | "unexpand" | "fmt" | "comm" | "cmp" | "numfmt" | "readlink" | "diff"
        | "true" | "false" | "sleep" | "type" | "expr" | "seq" | "tsort" | "pr" | "cal"
        | "uptime" | "echo" | "printf" | "ls" | "pwd" | "whoami" | "uniq" | "arch" | "jq"
        | "which" | "file" | "tree" | "test" | "[" | "sha256sum" | "sha1sum" | "md5sum"
        | "shasum" | "pgrep" | "lsof" | "hostname" | "man" | "help" | "printenv" => {
            // Writing forms of these few.
            match first.as_str() {
                "uniq" => args.iter().filter(|a| !a.starts_with('-')).count() <= 1,
                "hostname" => args.is_empty(),
                "tree" => !args.iter().any(|a| a.starts_with("-o")),
                _ => true,
            }
        }
        "cd" => args.len() <= 1,
        "grep" | "egrep" | "fgrep" => true,
        // `--pre` runs a program on each file.
        "rg" => !args.iter().any(|a| a.starts_with("--pre")),
        "sort" => !args.iter().any(|a| {
            *a == "-o" || a.starts_with("--output") || (a.starts_with("-o") && a.len() > 2)
        }),
        "date" => !args
            .iter()
            .any(|a| a.starts_with("-s") || a.starts_with("--set")),
        "find" => !args.iter().any(|a| {
            matches!(
                *a,
                "-exec"
                    | "-execdir"
                    | "-ok"
                    | "-okdir"
                    | "-delete"
                    | "-fls"
                    | "-fprint"
                    | "-fprint0"
                    | "-fprintf"
                    | "-files0-from"
            )
        }),
        "ps" => !args.contains(&"e"),
        "git" => git_read_only(&args),
        "docker" => matches!(args.first(), Some(&("ps" | "images" | "logs" | "inspect"))),
        "node" | "python" | "python3" | "cargo" | "rustc" | "go" | "npm" => {
            matches!(
                args.as_slice(),
                ["--version"] | ["-v"] | ["-V"] | ["version"]
            )
        }
        _ => false,
    }
}

/// Git's reading subcommands, without options that write files or run programs.
fn git_read_only(args: &[&str]) -> bool {
    // Options before the subcommand can change config or where git runs programs from.
    let Some((sub, rest)) = args.split_first() else {
        return false;
    };
    let risky = |a: &&str| {
        a.starts_with("--output")
            || a.starts_with("--ext-diff")
            || a.starts_with("--textconv")
            || a.starts_with("--open-files-in-pager")
            || a.starts_with("-O")
            || a.starts_with("--exec")
            || a.starts_with("--upload-pack")
    };
    if rest.iter().any(risky) {
        return false;
    }
    match *sub {
        "status" | "diff" | "log" | "show" | "shortlog" | "blame" | "ls-files" | "rev-parse"
        | "rev-list" | "describe" | "cat-file" | "for-each-ref" | "merge-base" | "grep"
        | "ls-remote" => true,
        "reflog" => matches!(rest.first(), None | Some(&"show")),
        "stash" => matches!(rest.first(), Some(&("list" | "show"))),
        "worktree" => matches!(rest.first(), Some(&"list")),
        "config" => matches!(
            rest.first(),
            Some(&("--get" | "--get-all" | "--list" | "-l"))
        ),
        "remote" => rest.is_empty() || matches!(rest, ["-v"] | ["show", _] | ["get-url", _]),
        // Listing only: anything else creates, renames or deletes.
        "branch" => rest.iter().all(|a| {
            matches!(
                *a,
                "-a" | "-r"
                    | "-v"
                    | "-vv"
                    | "--list"
                    | "-l"
                    | "--all"
                    | "--remotes"
                    | "--show-current"
            ) || a.starts_with("--contains")
                || a.starts_with("--merged")
                || a.starts_with("--no-merged")
                || a.starts_with("--sort")
        }),
        "tag" => rest.iter().all(|a| {
            matches!(*a, "-l" | "--list" | "-n")
                || a.starts_with("--contains")
                || a.starts_with("--sort")
        }),
        _ => false,
    }
}

/// Commands Accept-edits mode allows on paths inside the project.
pub const ACCEPT_EDITS: &[&str] = &["mkdir", "touch", "rm", "rmdir", "mv", "cp", "sed"];

/// The path arguments of an Accept-edits command, or `None` if it isn't one (or uses a
/// form that asks anyway, like `touch` with options).
pub fn accept_edits_paths(words: &[String]) -> Option<Vec<&str>> {
    let (first, args) = words.split_first()?;
    if !ACCEPT_EDITS.contains(&first.as_str()) {
        return None;
    }
    if first == "touch" && args.iter().any(|a| a.starts_with('-')) {
        return None;
    }
    let mut paths = Vec::new();
    let mut args = args.iter().map(String::as_str);
    if first == "sed" {
        // The script isn't a path; the files after it are.
        let mut script_seen = false;
        for arg in args {
            if arg == "-e" || arg == "-f" || arg.starts_with("--expression") {
                return None;
            }
            if arg.starts_with('-') {
                continue;
            }
            if script_seen {
                paths.push(arg);
            } else {
                script_seen = true;
            }
        }
        return Some(paths);
    }
    for arg in args.by_ref() {
        if arg == "--" {
            break;
        }
        if !arg.starts_with('-') {
            paths.push(arg);
        }
    }
    paths.extend(args);
    Some(paths)
}

/// The rule to offer when a command needs approval: its first two words and ` *`, or the
/// exact command when that wouldn't be a sensible prefix.
pub fn suggested_rule(words: &[String]) -> String {
    let joined = words.join(" ");
    let first = words.first().map(String::as_str).unwrap_or_default();
    if SHELLS.contains(&first) || EXEC_WRAPPERS.contains(&first) {
        return joined;
    }
    match words.get(1) {
        Some(second) if is_subcommand(second) => format!("{first} {second} *"),
        _ => joined,
    }
}

/// Like `test`, `run-dev`: lowercase letters and digits, words joined by `-`.
fn is_subcommand(word: &str) -> bool {
    let mut chars = word.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && word.split('-').all(|piece| {
            !piece.is_empty()
                && piece
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn effective_commands() {
        assert_eq!(effective(&[], &w("cargo test")), Some(w("cargo test")));
        assert_eq!(
            effective(&env(&[("RUST_LOG", "debug")]), &w("cargo test")),
            Some(w("cargo test"))
        );
        assert_eq!(effective(&env(&[("LD_PRELOAD", "x.so")]), &w("ls")), None);
        assert_eq!(
            effective(&[], &w("timeout --foreground 5 nice -n 10 git status")),
            Some(w("git status"))
        );
        assert_eq!(effective(&[], &w("nohup time -p make")), Some(w("make")));
        assert_eq!(
            effective(&[], &w("stdbuf -oL tail -f log")),
            Some(w("tail -f log"))
        );
        assert_eq!(
            effective(&[], &w("command -v rg")),
            Some(w("command -v rg"))
        );
        assert_eq!(effective(&[], &w("timeout --weird 5 ls")), None);
        assert_eq!(effective(&[], &w("watch ls")), None);
        assert_eq!(effective(&[], &w("sudo ls")), None);
        assert_eq!(effective(&[], &w("xargs rm")), None);
        assert_eq!(effective(&[], &w("timeout")), None);
    }

    #[test]
    fn read_only_commands() {
        for yes in [
            "ls -la",
            "cat Cargo.toml",
            "git status",
            "git log --oneline -5",
            "git diff HEAD~1",
            "git branch -a",
            "git config --get user.name",
            "find . -name *.rs",
            "rg foo src",
            "sort -u names",
            "cargo --version",
            "uniq a",
        ] {
            assert!(read_only(&w(yes)), "{yes}");
        }
        for no in [
            "rm x",
            "git push",
            "git branch -D old",
            "git diff --output=x",
            "git log --ext-diff",
            "git tag v1",
            "git stash",
            "find . -delete",
            "find . -exec rm {} ;",
            "rg --pre=sh x",
            "sort -o out in",
            "date -s 2020",
            "uniq in out",
            "cargo build",
            "curl example.com",
            "tree -o out",
            "",
        ] {
            assert!(!read_only(&w(no)), "{no}");
        }
    }

    #[test]
    fn accept_edits_commands() {
        assert_eq!(accept_edits_paths(&w("mkdir -p a/b")), Some(vec!["a/b"]));
        assert_eq!(accept_edits_paths(&w("mv a b")), Some(vec!["a", "b"]));
        assert_eq!(
            accept_edits_paths(&w("rm -rf -- -weird")),
            Some(vec!["-weird"])
        );
        assert_eq!(
            accept_edits_paths(&w("sed -i s/a/b/ f.txt")),
            Some(vec!["f.txt"])
        );
        assert_eq!(accept_edits_paths(&w("touch -t 2020 f")), None);
        assert_eq!(accept_edits_paths(&w("chmod +x f")), None);
    }

    #[test]
    fn suggested_rules() {
        assert_eq!(suggested_rule(&w("npm test -- --watch")), "npm test *");
        assert_eq!(suggested_rule(&w("cargo run-dev x")), "cargo run-dev *");
        assert_eq!(suggested_rule(&w("make")), "make");
        assert_eq!(suggested_rule(&w("python script.py")), "python script.py");
        assert_eq!(suggested_rule(&w("bash -c ls")), "bash -c ls");
    }
}
