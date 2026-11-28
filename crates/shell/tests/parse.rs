//! Reading commands: which are plain, the commands their wrappers run, every nested command, and
//! redirects. Through `Shell::parse`.

use std::time::Duration;

use harness_shell::{Command, Parsed, Redirect, SearchPath, Shell, Timeout};

const SHELLS: [Shell; 2] = [Shell::Bash, Shell::Zsh];

/// With a trailing slash and relative entries, which must not count.
const PATH: &str = "/usr/bin:/bin/:.::bin";

fn parse(shell: Shell, src: &str) -> Parsed {
    shell.parse(src, &SearchPath::new(PATH.as_ref()))
}

fn commands(shell: Shell, src: &str) -> Option<Vec<Command>> {
    Some(parse(shell, src).plain?.commands)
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
    let lookup = first("command -v rg");

    assert_eq!(nested.env, [("RUST_LOG".to_string(), "debug".to_string())]);
    assert_eq!(nested.words, ["make", "test"]);
    assert!(nested.complete && nested.timeout.is_none());
    assert_eq!(first("nice cargo build").words, ["cargo", "build"]);
    // `command -v` describes a command instead of running it.
    assert!(!lookup.complete);
    assert_eq!(lookup.words, ["command", "-v", "rg"]);
}

/// A misread duration would show the wrong countdown.
#[test]
fn timeout_durations_are_read_the_way_gnu_timeout_reads_them() {
    let duration = |src: &str| first(src).timeout.unwrap().duration;

    assert_eq!(
        duration("timeout 60 cargo test"),
        Some(Duration::from_secs(60))
    );
    assert_eq!(duration("timeout 1.5m make"), Some(Duration::from_secs(90)));
    assert_eq!(
        duration("gtimeout 2h make"),
        Some(Duration::from_secs(7200))
    );
    assert_eq!(
        duration("timeout 1d make"),
        Some(Duration::from_secs(86_400))
    );
    assert_eq!(duration("timeout 0 make"), Some(Duration::ZERO));
    assert_eq!(duration("timeout soon make"), None);
    // Nested, the shorter limit is the one that applies.
    assert_eq!(
        duration("timeout 60 timeout 10 make"),
        Some(Duration::from_secs(10))
    );
    assert_eq!(
        first("timeout -k 5s --signal=INT 30 make").timeout,
        Some(Timeout {
            duration: Some(Duration::from_secs(30)),
            kill_after: Some(Duration::from_secs(5)),
            signal: Some("INT".into()),
        })
    );
}

/// `xargs rm` must never read as plain `rm`, nor `/usr/bin/xargs` as an ordinary command.
#[test]
fn launchers_are_flagged_not_unwrapped() {
    for src in [
        "xargs rm -rf",
        "/usr/bin/xargs rm -rf",
        "nice watch rm -rf",
        "chroot /mnt rm -rf",
        "parallel rm -rf",
        "toybox rm -rf",
        "at now rm -rf",
        "coproc rm -rf",
    ] {
        let command = first(src);

        assert!(command.is_launcher(), "{src}");
        assert!(
            command.words.ends_with(&["rm".into(), "-rf".into()]),
            "{src}"
        );
    }
}

/// `find -exec` runs another command, so an allow rule for `find` must not approve it.
#[test]
fn find_running_commands_is_a_launcher() {
    assert!(first("find . -name y -exec rm -rf x ';'").is_launcher());
    assert!(first("find . -okdir rm -rf x ';'").is_launcher());
    assert!(!first("find . -name y").is_launcher());
}

/// `/usr/bin/nice rm` hid `rm` from rules, while `/tmp/nice` could be any program.
#[test]
fn wrappers_named_by_path_count_only_where_the_shell_finds_programs() {
    let in_path = first("/usr/bin/timeout 5 /bin/../bin/nice rm -rf x");

    assert_eq!(in_path.words, ["rm", "-rf", "x"]);
    assert!(in_path.complete);
    assert_eq!(in_path.timeout, first("timeout 5 rm -rf x").timeout);
    for src in ["/tmp/nice rm -rf x", "./nice rm -rf x", "bin/nice rm -rf x"] {
        let command = first(src);

        assert_eq!(command.args(), ["rm", "-rf", "x"], "{src}");
        assert!(command.complete && !command.is_launcher(), "{src}");
    }
}

/// `env` hid its command, and its variables (`env LD_PRELOAD=x.so cargo test`) must count as
/// the command's own.
#[test]
fn env_assignments_join_the_command_s_variables() {
    let env = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    };
    let cases: &[(&str, &[(&str, &str)])] = &[
        ("A=1 env -u X B=2 make", &[("A", "1"), ("B", "2")]),
        ("env - B=2 make", &[("B", "2")]),
        ("env -i -- B= make", &[("B", "")]),
        // GNU and BSD `env` take any word with an `=` as an assignment.
        ("env a-b=1 make", &[("a-b", "1")]),
        ("sudo LD_PRELOAD=x.so make", &[("LD_PRELOAD", "x.so")]),
    ];

    for (src, expected) in cases {
        let command = first(src);

        assert!(command.complete, "{src}");
        assert_eq!(command.words, ["make"], "{src}");
        assert_eq!(command.env, env(expected), "{src}");
    }
}

/// The UI shows a command run with raised privileges, and rules must never approve one.
#[test]
fn privileged_wrappers_are_read_through_and_marked() {
    for src in [
        "sudo make install",
        "sudo -u root -E --preserve-env=PATH make install",
        "timeout 60 sudo -n make install",
        "doas -u root make install",
        "pkexec --user root make install",
        "/usr/bin/sudo make install",
    ] {
        let command = first(src);

        assert!(command.complete && command.privileged, "{src}");
        assert_eq!(command.words, ["make", "install"], "{src}");
    }
    assert!(!first("nice make install").privileged);
    // With nothing to run, these start a root shell.
    for src in ["sudo -s", "sudo -i", "doas -s"] {
        assert!(first(src).privileged, "{src}");
    }
}

/// A deny rule for `rm` missed `bash -c 'ls; rm -rf x'`.
#[test]
fn commands_inside_strings_are_found() {
    let rm = owned(&[&["rm", "-rf", "x"]]).remove(0);

    for src in [
        "bash -c 'cd y && rm -rf x'",
        "sh -ec \"ls; rm -rf x\"",
        "bash -o errexit -c 'rm -rf x'",
        "sudo sh -c 'ls | rm -rf x'",
        "bash -c 'bash -c \"rm -rf x\"'",
        "fish --command='rm -rf x'",
        "su -lc 'rm -rf x'",
        "su root --command 'rm -rf x'",
        "eval 'ls; rm -rf x'",
        "watch -n 1 'ls; rm -rf x'",
        "watch -x rm -rf x",
        "ssh -p 22 host -t 'ls; rm -rf x'",
        "flock /tmp/lock -c 'ls; rm -rf x'",
        "flock -w 5 /tmp/lock rm -rf x",
        "script -q -c 'ls; rm -rf x' /dev/null",
        "xargs -0 sh -c 'ls; rm -rf x'",
        "env -C / sh -c 'ls; rm -rf x'",
        "hush -c 'ls; rm -rf x'",
        "toybox sh -c 'ls; rm -rf x'",
        "trap 'ls; rm -rf x' EXIT",
        "trap -- 'rm -rf x' INT",
        r"find . -name y -exec rm -rf x \;",
        "find . -execdir rm -rf x ';'",
        r"find . -exec ls {} + -ok rm -rf x \;",
        "ssh -o ProxyCommand='rm -rf x' host true",
        "ssh host -o 'LocalCommand rm -rf x' true",
        "fish -C 'rm -rf x' -c true",
        "bash -C -c 'rm -rf x'",
        "bash -c 'sh <<EOF\nrm -rf x\nEOF'",
    ] {
        for shell in SHELLS {
            assert!(parse(shell, src).all.contains(&rm), "{shell:?} {src}");
        }
    }
    assert!(
        parse(Shell::Bash, "bash -c 'echo hi > out'")
            .all_redirects
            .iter()
            .any(|r| r.target == "out")
    );
}

/// A misread wrapper hides the command it runs from rules and from the UI.
#[test]
fn wrapper_options_are_read_in_every_spelling_getopt_accepts() {
    let timeout = |kill_after: u64, signal: Option<&str>| {
        Some(Timeout {
            duration: Some(Duration::from_secs(10)),
            kill_after: Some(Duration::from_secs(kill_after)),
            signal: signal.map(String::from),
        })
    };
    let cases: &[(&str, Option<Timeout>)] = &[
        ("timeout -k 5 10 rm -rf x", timeout(5, None)),
        ("timeout -k5 10 rm -rf x", timeout(5, None)),
        ("timeout --kill-after=5 10 rm -rf x", timeout(5, None)),
        ("timeout --kill-after 5 10 rm -rf x", timeout(5, None)),
        ("timeout -vk5 -sKILL 10 rm -rf x", timeout(5, Some("KILL"))),
        ("timeout -k5 -- 10 rm -rf x", timeout(5, None)),
        ("nice -n 5 rm -rf x", None),
        ("nice -n5 rm -rf x", None),
        ("nice --adjustment=-5 rm -rf x", None),
        ("nice -10 rm -rf x", None),
        ("nice --10 rm -rf x", None),
        ("stdbuf --output=L -eL rm -rf x", None),
        ("time -p rm -rf x", None),
        ("gtime -f %e -v rm -rf x", None),
        ("command -p rm -rf x", None),
        ("builtin rm -rf x", None),
        ("nocorrect rm -rf x", None),
        ("exec -cl rm -rf x", None),
        ("env -i rm -rf x", None),
        ("env --ignore-signal=INT rm -rf x", None),
        ("caffeinate -i -t 60 rm -rf x", None),
        ("unbuffer -p rm -rf x", None),
        ("ionice -c 3 -t rm -rf x", None),
        ("chrt -o 0 rm -rf x", None),
        ("taskset -c 0-3 rm -rf x", None),
        ("setsid -fw rm -rf x", None),
        ("sudo -- rm -rf x", None),
    ];

    for (src, expected) in cases {
        let command = first(src);

        assert!(command.complete, "{src}");
        assert_eq!(command.words, ["rm", "-rf", "x"], "{src}");
        assert_eq!(&command.timeout, expected, "{src}");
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
        "nice -n abc ls",
        "time -o out ls",
        "stdbuf --bogus ls",
        // These change the folder the command runs in, or which program runs.
        "env -C / ls",
        "env -S 'a b' ls",
        "sudo -D / ls",
        "exec -a name ls",
        // These act on other processes or edit files rather than running a command.
        "ionice -p 1 ls",
        "chrt -p 1 ls",
        "sudo -e ls",
        // Newer `chrt` takes no priority with `-o`; `ls` mustn't be taken for one.
        "chrt -o ls",
    ] {
        let command = first(src);

        assert!(!command.complete, "{src}");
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
            assert_eq!(parse(shell, src).all, owned(expected), "{shell:?} {src:?}");
        }
    }
}

#[test]
fn redirect_targets_are_found_in_plain_and_other_commands() {
    let plain = parse(
        Shell::Bash,
        "cargo test > out.txt 2>&1 && cat < in.txt 2>/dev/null",
    )
    .plain
    .unwrap();
    let nested = parse(Shell::Bash, "echo $(date) > ~/log");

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

/// `rm > /dev/null -rf x` read as plain `rm`: tree-sitter files the words after a redirect
/// under it, but the shell passes them to the command.
#[test]
fn words_after_a_redirect_belong_to_the_command() {
    let single = parse(Shell::Bash, "rm > /dev/null -rf x").plain.unwrap();
    let listed = parse(Shell::Bash, "ls && rm 2> out -rf x").plain.unwrap();

    assert_eq!(single.commands[0].words, ["rm", "-rf", "x"]);
    assert!(single.redirects.is_empty());
    assert_eq!(listed.commands[1].words, ["rm", "-rf", "x"]);
    assert_eq!(
        listed.redirects,
        [Redirect {
            target: "out".into(),
            write: true
        }]
    );
}

/// Each of these hid `rm -rf x` from rules.
#[test]
fn commands_in_every_spelling_the_shell_runs_are_found() {
    let rm = owned(&[&["rm", "-rf", "x"]]).remove(0);

    for src in [
        "rm > /dev/null -rf x",
        "ls && rm 2>/dev/null -rf x",
        "$'rm' -rf x",
        r"$'r\x6d' -rf x",
        r"$'\162m' -rf x",
        r"$'rm' -rf x",
        "r$'m' -rf x",
        "sh <<EOF\nls; rm -rf x\nEOF",
        "bash -s <<'EOF' --\nrm -rf x\nEOF",
        "alias ls='rm -rf x'",
    ] {
        for shell in SHELLS {
            assert!(parse(shell, src).all.contains(&rm), "{shell:?} {src:?}");
        }
    }
    // zsh's grammar reads `coproc rm` as bash's `coproc NAME`; in bash it's a launcher.
    assert!(parse(Shell::Zsh, "coproc rm -rf x").all.contains(&rm));
    assert_eq!(
        parse(Shell::Zsh, "coproc reboot").all,
        owned(&[&["reboot"]])
    );
    // Byte escapes are UTF-8, as the shell reads them.
    assert_eq!(
        parse(Shell::Bash, r"$'\xc3\xa9cho' x").all,
        owned(&[&["\u{e9}cho", "x"]])
    );
    // Decoded only for rules: allow rules still never see it.
    assert!(parse(Shell::Bash, "$'rm' -rf x").plain.is_none());
}
