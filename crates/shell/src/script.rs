//! Scripts a command runs that are given as a string or as words: `sh -c`, `su -c`, `eval`,
//! `trap`, `alias`, `watch`, `ssh`, `flock`, `script -c` and `find -exec`.

use crate::SearchPath;
use crate::command::Command;
use crate::options::{Opt, Spec};

/// A script one command runs.
pub(crate) enum Script {
    /// Source for a shell, like `sh -c`'s string.
    Text(String),
    /// A command's words, like `watch -x`'s.
    Words(Vec<String>),
}

impl Command {
    /// The scripts it runs. When it couldn't be read or launches another command, those of
    /// the first of its tails that runs any, so `xargs sh -c '...'` is still seen.
    pub(crate) fn scripts(&self, path: &SearchPath) -> Vec<Script> {
        let own = self.own_scripts();
        if !own.is_empty() || (self.complete && !self.is_launcher()) {
            return own;
        }

        self.tails()
            .map(|tail| Command::read(Vec::new(), tail.to_vec(), path).own_scripts())
            .find(|scripts| !scripts.is_empty())
            .unwrap_or_default()
    }

    fn own_scripts(&self) -> Vec<Script> {
        if self.is_shell() {
            return Self::shell_scripts(self.args(), self.program() == "fish");
        }

        match self.program() {
            "find" => Self::find_commands(self.args()),
            "ssh" => Self::ssh_scripts(self.args()),
            // A later line runs an alias's value in place of its name.
            "alias" => self
                .args()
                .iter()
                .filter_map(|arg| arg.split_once('='))
                .map(|(_, value)| Script::Text(value.to_string()))
                .collect(),
            _ => self.own_script().into_iter().collect(),
        }
    }

    fn own_script(&self) -> Option<Script> {
        let args = self.args();

        match self.program() {
            "su" | "runuser" => Self::option_value(args, "sgGw", "command").map(Script::Text),
            "script" => Self::option_value(args, "EBIOTmo", "command").map(Script::Text),
            "eval" => (!args.is_empty()).then(|| Script::Text(args.join(" "))),
            // `trap -l`, `trap -p` and `trap - SIGNAL` run nothing.
            "trap" => {
                let args = args
                    .strip_prefix(["--".to_string()].as_slice())
                    .unwrap_or(args);
                let action = args.first().filter(|action| !action.starts_with('-'))?;

                Some(Script::Text(action.clone()))
            }
            "watch" => {
                let matches = WATCH.parse(args)?;
                if matches.free.is_empty() {
                    return None;
                }

                Some(if matches.opt_present("exec") {
                    Script::Words(matches.free)
                } else {
                    Script::Text(matches.free.join(" "))
                })
            }
            "flock" => match FLOCK.parse(args)?.free.as_slice() {
                [_, flag, script, ..] if flag == "-c" || flag == "--command" => {
                    Some(Script::Text(script.clone()))
                }
                [_, command @ ..] if !command.is_empty() => Some(Script::Words(command.to_vec())),
                _ => None,
            },
            _ => None,
        }
    }

    /// The commands `find` runs: the words after each `-exec`, `-execdir`, `-ok` or `-okdir`,
    /// up to its `;`, or its `+` right after `{}`.
    fn find_commands(args: &[String]) -> Vec<Script> {
        let mut found = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if !matches!(arg.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") {
                continue;
            }
            let mut command: Vec<String> = Vec::new();
            for word in args.by_ref() {
                let after_braces = command.last().is_some_and(|last| last == "{}");
                if matches!(word.as_str(), ";" | "\\;") || (word == "+" && after_braces) {
                    break;
                }
                command.push(word.clone());
            }
            if !command.is_empty() {
                found.push(Script::Words(command));
            }
        }

        found
    }

    /// A shell's scripts: with `-c` among its options, the first operand. fish also takes
    /// `--command`, and runs `-C`/`--init-command` first (in other shells `-C` is a flag).
    fn shell_scripts(args: &[String], fish: bool) -> Vec<Script> {
        let mut found = Vec::new();
        let mut command_flag = false;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file" => {
                    args.next();
                }
                "--command" => found.extend(args.next().map(|s| Script::Text(s.clone()))),
                "-C" | "--init-command" if fish => {
                    found.extend(args.next().map(|s| Script::Text(s.clone())));
                }
                "--" | "-" => {
                    let operand = args.next().filter(|_| command_flag);
                    found.extend(operand.map(|s| Script::Text(s.clone())));
                    break;
                }
                long if long.starts_with("--") => {
                    let init = long.strip_prefix("--init-command=").filter(|_| fish);
                    let script = long.strip_prefix("--command=").or(init);
                    found.extend(script.map(|s| Script::Text(s.to_string())));
                }
                short if short.starts_with('-') => command_flag |= short.contains('c'),
                set if set.starts_with('+') => {}
                operand => {
                    if command_flag {
                        found.push(Script::Text(operand.to_string()));
                    }
                    break;
                }
            }
        }

        found
    }

    /// What `ssh` runs: the remote command, and the commands its `-o` options run, here or
    /// there. It reads options again after the host.
    fn ssh_scripts(args: &[String]) -> Vec<Script> {
        let Some(before_host) = SSH.parse(args) else {
            return Vec::new();
        };
        let after_host = before_host.free.get(1..).and_then(|rest| SSH.parse(rest));

        let mut options = before_host.opt_strs("o");
        let mut command = Vec::new();
        if let Some(after_host) = after_host {
            options.extend(after_host.opt_strs("o"));
            command = after_host.free;
        }
        let mut found: Vec<Script> = options
            .iter()
            .filter_map(|option| Self::ssh_command_option(option))
            .map(Script::Text)
            .collect();
        if !command.is_empty() {
            found.push(Script::Text(command.join(" ")));
        }

        found
    }

    /// The command an `ssh -o` option runs, as `Key=Value` or `Key Value`.
    fn ssh_command_option(option: &str) -> Option<String> {
        const RUN: &[&str] = &[
            "proxycommand",
            "localcommand",
            "knownhostscommand",
            "remotecommand",
        ];
        let (key, value) = option.split_once(['=', ' ', '\t'])?;

        RUN.contains(&key.to_ascii_lowercase().as_str())
            .then(|| value.trim_start_matches(['=', ' ', '\t']).to_string())
    }

    /// The value of a `-c` or `--<long>` option anywhere in `args`, as getopt reads it when it
    /// permutes arguments. `with_values` are the other short options that take a value, so a
    /// `c` inside one's value isn't taken for the option.
    fn option_value(args: &[String], with_values: &str, long: &str) -> Option<String> {
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if let Some(name) = arg.strip_prefix("--") {
                match name.split_once('=') {
                    Some((name, value)) if name == long => return Some(value.to_string()),
                    None if name == long => return args.next().cloned(),
                    _ => continue,
                }
            }
            let Some(group) = arg.strip_prefix('-') else {
                continue;
            };
            for (at, option) in group.char_indices() {
                let value = &group[at + option.len_utf8()..];
                if option == 'c' {
                    return if value.is_empty() {
                        args.next().cloned()
                    } else {
                        Some(value.to_string())
                    };
                }
                if with_values.contains(option) {
                    if value.is_empty() {
                        args.next();
                    }
                    break;
                }
            }
        }

        None
    }
}

/// procps `watch`. `-d` takes an optional value only attached, so it's read as a flag.
const WATCH: Spec = Spec(&[
    Opt::flag("b", "beep"),
    Opt::flag("c", "color"),
    Opt::flag("C", "no-color"),
    Opt::flag("d", ""),
    Opt::optional("differences"),
    Opt::flag("e", "errexit"),
    Opt::flag("g", "chgexit"),
    Opt::value("n", "interval"),
    Opt::flag("p", "precise"),
    Opt::value("q", "equexit"),
    Opt::flag("r", "no-rerun"),
    Opt::value("s", "shotsfile"),
    Opt::flag("t", "no-title"),
    Opt::flag("w", "no-wrap"),
    Opt::flag("x", "exec"),
]);

/// OpenSSH `ssh`.
const SSH: Spec = Spec(&[
    Opt::flag("4", ""),
    Opt::flag("6", ""),
    Opt::flag("A", ""),
    Opt::flag("a", ""),
    Opt::flag("C", ""),
    Opt::flag("f", ""),
    Opt::flag("G", ""),
    Opt::flag("g", ""),
    Opt::flag("K", ""),
    Opt::flag("k", ""),
    Opt::flag("M", ""),
    Opt::flag("N", ""),
    Opt::flag("n", ""),
    Opt::flag("q", ""),
    Opt::flag("s", ""),
    Opt::flag("T", ""),
    Opt::flag("t", ""),
    Opt::flag("V", ""),
    Opt::flag("v", ""),
    Opt::flag("X", ""),
    Opt::flag("x", ""),
    Opt::flag("Y", ""),
    Opt::flag("y", ""),
    Opt::value("B", ""),
    Opt::value("b", ""),
    Opt::value("c", ""),
    Opt::value("D", ""),
    Opt::value("E", ""),
    Opt::value("e", ""),
    Opt::value("F", ""),
    Opt::value("I", ""),
    Opt::value("i", ""),
    Opt::value("J", ""),
    Opt::value("L", ""),
    Opt::value("l", ""),
    Opt::value("m", ""),
    Opt::value("O", ""),
    Opt::value("o", ""),
    Opt::value("P", ""),
    Opt::value("p", ""),
    Opt::value("Q", ""),
    Opt::value("R", ""),
    Opt::value("S", ""),
    Opt::value("W", ""),
    Opt::value("w", ""),
]);

/// util-linux `flock`. Its `-c` comes after the lock file, so it's read with the operands.
const FLOCK: Spec = Spec(&[
    Opt::flag("s", "shared"),
    Opt::flag("x", "exclusive"),
    Opt::flag("e", ""),
    Opt::flag("u", "unlock"),
    Opt::flag("n", "nonblock"),
    Opt::flag("", "nb"),
    Opt::value("w", "timeout"),
    Opt::value("", "wait"),
    Opt::flag("o", "close"),
    Opt::value("E", "conflict-exit-code"),
    Opt::flag("F", "no-fork"),
    Opt::flag("", "verbose"),
]);
