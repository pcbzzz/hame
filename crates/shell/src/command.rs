//! One plain command read into its parts: assignments in front, the plain wrappers it runs
//! under, and the command they run.

use std::time::Duration;

/// Commands that run another command in a way we don't read through, like `sudo`,
/// `watch`, `xargs` or `eval`.
const LAUNCHERS: &[&str] = &[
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

/// A plain wrapper in front of a command: it changes how the command runs, not what runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wrapper {
    /// `timeout` or Homebrew's `gtimeout`. `duration` is `None` when it can't be read, and
    /// zero means no limit.
    Timeout {
        duration: Option<Duration>,
        kill_after: Option<Duration>,
        signal: Option<String>,
    },
    Nice {
        adjustment: i32,
    },
    Nohup,
    Time,
    Stdbuf,
    /// The `command` builtin, which skips shell functions and aliases.
    Command,
    Noglob,
}

/// A plain command read into its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// Variable assignments in front, like `RUST_LOG=debug`.
    pub env: Vec<(String, String)>,
    /// Plain wrappers, outermost first.
    pub wrappers: Vec<Wrapper>,
    /// The command the wrappers run. Never empty.
    pub words: Vec<String>,
    /// False when a wrapper's options weren't recognized: `words` then starts at that
    /// wrapper, since where its command begins is unknown.
    pub complete: bool,
}

impl Command {
    /// Reads `words` (never empty) into wrappers and the command they run.
    pub fn read(env: Vec<(String, String)>, words: Vec<String>) -> Command {
        let mut wrappers = Vec::new();
        let mut rest = &words[..];
        let complete = loop {
            let Some((wrapper, skip)) = Self::wrapper(rest) else {
                break true;
            };
            let Some(wrapper) = wrapper else {
                break false;
            };
            // A wrapper with nothing after it is just a command.
            if skip >= rest.len() {
                break true;
            }

            wrappers.push(wrapper);
            rest = &rest[skip..];
        };

        Command {
            env,
            wrappers,
            words: rest.to_vec(),
            complete,
        }
    }

    /// The wrapper at the start of `words` and how many words it takes. `None` when the
    /// first word isn't a wrapper; `Some((None, _))` when it is but its options aren't
    /// recognized.
    fn wrapper(words: &[String]) -> Option<(Option<Wrapper>, usize)> {
        let unread = Some((None, 0));
        let first = words.first()?.as_str();
        let second = words.get(1).map(String::as_str);

        match (first, second) {
            ("nohup", _) => Some((Some(Wrapper::Nohup), 1)),
            ("noglob", _) => Some((Some(Wrapper::Noglob), 1)),
            ("time", Some("-p")) => Some((Some(Wrapper::Time), 2)),
            ("time", _) => Some((Some(Wrapper::Time), 1)),
            // `command -v x` asks about x; it doesn't run it.
            ("command", Some(option)) if option.starts_with('-') => None,
            ("command", _) => Some((Some(Wrapper::Command), 1)),
            ("nice", _) => Self::nice(words).map_or(unread, |(w, n)| Some((Some(w), n))),
            ("timeout" | "gtimeout", _) => {
                Self::timeout(words).map_or(unread, |(w, n)| Some((Some(w), n)))
            }
            ("stdbuf", _) => {
                Self::stdbuf_skip(words).map_or(unread, |n| Some((Some(Wrapper::Stdbuf), n)))
            }
            _ => None,
        }
    }

    /// `nice` and how many words it takes. Without an adjustment it lowers priority by 10.
    fn nice(words: &[String]) -> Option<(Wrapper, usize)> {
        match words.get(1).map(String::as_str) {
            Some("-n") => {
                let adjustment = words.get(2)?.parse().ok()?;
                Some((Wrapper::Nice { adjustment }, 3))
            }
            Some(option) if option.starts_with('-') => {
                let adjustment = option[1..].parse().ok()?;
                Some((Wrapper::Nice { adjustment }, 2))
            }
            _ => Some((Wrapper::Nice { adjustment: 10 }, 1)),
        }
    }

    /// `timeout`, its options and its duration, and how many words they take.
    fn timeout(words: &[String]) -> Option<(Wrapper, usize)> {
        let mut kill_after = None;
        let mut signal = None;
        let mut i = 1;
        loop {
            let word = words.get(i)?.as_str();
            match word {
                "--foreground" | "--preserve-status" | "-v" | "--verbose" => i += 1,
                "-k" | "--kill-after" => {
                    kill_after = Self::duration(words.get(i + 1)?);
                    i += 2;
                }
                "-s" | "--signal" => {
                    signal = Some(words.get(i + 1)?.clone());
                    i += 2;
                }
                _ if word.starts_with("--kill-after=") => {
                    kill_after = Self::duration(&word["--kill-after=".len()..]);
                    i += 1;
                }
                _ if word.starts_with("--signal=") => {
                    signal = Some(word["--signal=".len()..].to_string());
                    i += 1;
                }
                _ if word.starts_with('-') => return None,
                _ => {
                    let timeout = Wrapper::Timeout {
                        duration: Self::duration(word),
                        kill_after,
                        signal,
                    };

                    return Some((timeout, i + 1));
                }
            }
        }
    }

    /// A duration as GNU `timeout` reads it: a number of seconds, or with an `s`, `m`, `h`
    /// or `d` suffix; fractions allowed.
    fn duration(text: &str) -> Option<Duration> {
        let (number, unit) = match text.char_indices().last()? {
            (at, 's') => (&text[..at], 1.0),
            (at, 'm') => (&text[..at], 60.0),
            (at, 'h') => (&text[..at], 3600.0),
            (at, 'd') => (&text[..at], 86_400.0),
            _ => (text, 1.0),
        };
        let seconds: f64 = number.parse().ok()?;

        Duration::try_from_secs_f64(seconds * unit).ok()
    }

    /// How many words `stdbuf` and its options take.
    fn stdbuf_skip(words: &[String]) -> Option<usize> {
        let mut i = 1;
        while let Some(word) = words.get(i) {
            if matches!(word.as_str(), "-i" | "-o" | "-e") {
                i += 2;
            } else if word.starts_with("-i") || word.starts_with("-o") || word.starts_with("-e") {
                i += 1;
            } else if word.starts_with('-') {
                return None;
            } else {
                break;
            }
        }

        Some(i)
    }

    /// The command's name: its first word after the wrappers.
    pub fn name(&self) -> &str {
        &self.words[0]
    }

    /// The words after the name.
    pub fn args(&self) -> &[String] {
        &self.words[1..]
    }

    /// The command the wrappers run, as one line.
    pub fn text(&self) -> String {
        self.words.join(" ")
    }

    /// Whether the command launches another command we don't read through (`sudo make`,
    /// `watch ls`, `xargs rm`).
    pub fn runs_another_command(&self) -> bool {
        LAUNCHERS.contains(&self.name())
    }
}
