//! Reading commands: which are plain, their words and wrappers, every nested command, and
//! redirects. Through `Shell::parse`.

use std::time::Duration;

use harness_shell::{Command, Redirect, Shell, Wrapper};

const SHELLS: [Shell; 2] = [Shell::Bash, Shell::Zsh];

fn commands(shell: Shell, src: &str) -> Option<Vec<Command>> {
    Some(shell.parse(src).plain?.commands)
}

fn words(shell: Shell, src: &str) -> Option<Vec<Vec<String>>> {
    let commands = commands(shell, src)?;

    Some(commands.into_iter().map(|c| c.words).collect())
}

fn first(src: &str) -> Command {
    commands(Shell::Bash, src).unwrap().remove(0)
}

fn owned(list: &[&[&str]]) -> Vec<Vec<String>> {
    list.iter()
        .map(|w| w.iter().map(|s| s.to_string()).collect())
        .collect()
}

/// Cases from Codex's shell parsing tests, plus a few of our own.
#[test]
fn literal_commands_split_into_the_same_words_in_bash_and_zsh() {
    let accepted: &[(&str, &[&[&str]])] = &[
        ("ls -1", &[&["ls", "-1"]]),
        (
            "ls && pwd; echo 'hi there' | wc -l",
            &[&["ls"], &["pwd"], &["echo", "hi there"], &["wc", "-l"]],
        ),
        ("echo \"hello world\"", &[&["echo", "hello world"]]),
        (
            "git commit -m \"line1\nline2\"",
            &[&["git", "commit", "-m", "line1\nline2"]],
        ),
        (
            r#"echo "/usr"'/'"local"/bin"#,
            &[&["echo", "/usr/local/bin"]],
        ),
        (r#"rg -g"*.py" pattern"#, &[&["rg", "-g*.py", "pattern"]]),
        (
            "cargo test --features=x",
            &[&["cargo", "test", "--features=x"]],
        ),
        (
            r#"echo "~HOME" 'HEAD~1' "HEAD^" 'foo#bar' "=sh" 'file~'"#,
            &[&[
                "echo", "~HOME", "HEAD~1", "HEAD^", "foo#bar", "=sh", "file~",
            ]],
        ),
        ("ls\npwd # a comment", &[&["ls"], &["pwd"]]),
    ];

    for shell in SHELLS {
        for (src, expected) in accepted {
            assert_eq!(
                words(shell, src),
                Some(owned(expected)),
                "{shell:?} {src:?}"
            );
        }
    }
}

/// Anything a shell could expand, run or glob differently from how it's spelled.
#[test]
fn expansions_globs_and_control_flow_are_never_plain() {
    let long = format!("echo {}", "a".repeat(10_000));
    let rejected = [
        "echo \"hi ${USER}\"",
        "echo $HOME",
        "(ls)",
        "ls || (pwd && echo hi)",
        "echo hi & echo bye",
        "echo $(pwd)",
        "echo `pwd`",
        "find . -{delete,print}",
        "rg --pre{=,=sh} pattern payload.sh",
        "find . -del*",
        "find . -delet[e]",
        r"find . -de\lete",
        "echo ~",
        "echo HEAD~1",
        "echo =sh",
        "echo foo^bar",
        "echo foo#bar",
        r#"echo "\$HOME""#,
        "find . \"-de\\\nlete\"",
        "ls &&",
        "ls ;; pwd",
        "rg -g\"$(pwd)\" pattern",
        "cat <<EOF\nhi\nEOF",
        "echo 'unterminated",
        "ls <(rm x)",
        "for f in a b; do echo $f; done",
        "ls *(e:'rm -rf x':)",
        "print ${(e)cmd}",
        long.as_str(),
    ];

    for shell in SHELLS {
        for src in rejected {
            assert_eq!(words(shell, src), None, "{shell:?} {src:?}");
        }
    }
}

#[test]
fn wrappers_and_assignments_are_kept_apart_from_the_command_they_run() {
    let nested = first("RUST_LOG=debug nohup nice -n 5 time -p make test");

    assert_eq!(nested.env, [("RUST_LOG".to_string(), "debug".to_string())]);
    assert_eq!(
        nested.wrappers,
        [
            Wrapper::Nohup,
            Wrapper::Nice { adjustment: 5 },
            Wrapper::Time
        ]
    );
    assert_eq!(nested.words, ["make", "test"]);
    assert_eq!(
        first("nice cargo build").wrappers,
        [Wrapper::Nice { adjustment: 10 }]
    );
    assert!(first("command -v rg").wrappers.is_empty());
}

/// A misread duration would show the wrong countdown.
#[test]
fn timeout_durations_are_read_the_way_gnu_timeout_reads_them() {
    let timeout = |src: &str| match &first(src).wrappers[..] {
        [Wrapper::Timeout { duration, .. }] => *duration,
        other => panic!("{src}: {other:?}"),
    };

    assert_eq!(
        timeout("timeout 60 cargo test"),
        Some(Duration::from_secs(60))
    );
    assert_eq!(timeout("timeout 1.5m make"), Some(Duration::from_secs(90)));
    assert_eq!(timeout("gtimeout 2h make"), Some(Duration::from_secs(7200)));
    assert_eq!(
        timeout("timeout 1d make"),
        Some(Duration::from_secs(86_400))
    );
    assert_eq!(timeout("timeout 0 make"), Some(Duration::ZERO));
    assert_eq!(timeout("timeout soon make"), None);
    assert_eq!(
        first("timeout -k 5s --signal=INT 30 make").wrappers,
        [Wrapper::Timeout {
            duration: Some(Duration::from_secs(30)),
            kill_after: Some(Duration::from_secs(5)),
            signal: Some("INT".into()),
        }]
    );
}

/// `sudo make` must never read as plain `make`.
#[test]
fn launchers_are_flagged_not_unwrapped() {
    let sudo = first("sudo make install");

    assert!(sudo.runs_another_command());
    assert_eq!(sudo.words, ["sudo", "make", "install"]);
}

/// A misread wrapper hides the command it runs from rules and from the UI.
#[test]
fn wrapper_options_are_read_in_every_spelling_getopt_accepts() {
    let timeout = |kill_after: u64, signal: Option<&str>| Wrapper::Timeout {
        duration: Some(Duration::from_secs(10)),
        kill_after: Some(Duration::from_secs(kill_after)),
        signal: signal.map(String::from),
    };
    let cases: &[(&str, Wrapper)] = &[
        ("timeout -k 5 10 rm -rf x", timeout(5, None)),
        ("timeout -k5 10 rm -rf x", timeout(5, None)),
        ("timeout --kill-after=5 10 rm -rf x", timeout(5, None)),
        ("timeout --kill-after 5 10 rm -rf x", timeout(5, None)),
        ("timeout -vk5 -sKILL 10 rm -rf x", timeout(5, Some("KILL"))),
        ("timeout -k5 -- 10 rm -rf x", timeout(5, None)),
        ("nice -n 5 rm -rf x", Wrapper::Nice { adjustment: 5 }),
        ("nice -n5 rm -rf x", Wrapper::Nice { adjustment: 5 }),
        (
            "nice --adjustment=-5 rm -rf x",
            Wrapper::Nice { adjustment: -5 },
        ),
        ("nice -10 rm -rf x", Wrapper::Nice { adjustment: 10 }),
        ("nice --10 rm -rf x", Wrapper::Nice { adjustment: -10 }),
        ("stdbuf --output=L -eL rm -rf x", Wrapper::Stdbuf),
        ("time -p rm -rf x", Wrapper::Time),
        ("command -p rm -rf x", Wrapper::Command),
    ];

    for (src, wrapper) in cases {
        let command = first(src);
        assert!(command.complete, "{src}");
        assert_eq!(command.wrappers, std::slice::from_ref(wrapper), "{src}");
        assert_eq!(command.words, ["rm", "-rf", "x"], "{src}");
    }
}

/// Guessing where an unknown option's value ends could hide the command.
#[test]
fn unknown_wrapper_options_leave_the_reading_incomplete() {
    // getopts doesn't take abbreviated long options (`--kill` for `--kill-after`).
    for src in [
        "timeout --weird 5 ls",
        "timeout --kill=5 10 ls",
        "nice -x ls",
        "time -o out ls",
        "stdbuf --bogus ls",
    ] {
        let command = first(src);

        assert!(!command.complete, "{src}");
        assert!(command.wrappers.is_empty(), "{src}");
        assert_eq!(command.words.last().unwrap(), "ls", "{src}");
    }
}

#[test]
fn every_command_is_found_however_nested() {
    let cases: &[(&str, &[&[&str]])] = &[
        (
            "echo $(rm -rf /tmp/x)",
            &[&["echo", "$(rm -rf /tmp/x)"], &["rm", "-rf", "/tmp/x"]],
        ),
        ("(cd x && rm -rf y)", &[&["cd", "x"], &["rm", "-rf", "y"]]),
        ("for f in *; do rm \"$f\"; done", &[&["rm", "\"$f\""]]),
        (
            "cat <(curl x) > out",
            &[&["cat", "<(curl x)"], &["curl", "x"]],
        ),
        ("f() { rm -rf /; }; f", &[&["rm", "-rf", "/"], &["f"]]),
    ];

    for shell in SHELLS {
        for (src, expected) in cases {
            assert_eq!(shell.parse(src).all, owned(expected), "{shell:?} {src:?}");
        }
    }
}

#[test]
fn redirect_targets_are_found_in_plain_and_other_commands() {
    let plain = Shell::Bash
        .parse("cargo test > out.txt 2>&1 && cat < in.txt 2>/dev/null")
        .plain
        .unwrap();
    let nested = Shell::Bash.parse("echo $(date) > ~/log");

    assert_eq!(
        plain.redirects,
        [
            Redirect {
                target: "out.txt".into(),
                write: true
            },
            Redirect {
                target: "in.txt".into(),
                write: false
            },
        ]
    );
    assert_eq!(
        nested.all_redirects,
        [Redirect {
            target: "~/log".into(),
            write: true
        }]
    );
}

#[test]
fn login_shells_without_a_grammar_get_none() {
    assert_eq!(Shell::from_path("/bin/zsh"), Some(Shell::Zsh));
    assert_eq!(Shell::from_path("/bin/sh"), Some(Shell::Bash));
    assert_eq!(Shell::from_path("/usr/bin/fish"), None);
}
