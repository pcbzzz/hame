//! How commands are read: which ones are plain enough to vouch for, their words, and the
//! wrappers in front. Through `Shell::commands`.

use std::time::Duration;

use harness_permissions::{Shell, Wrapper};

const SHELLS: [Shell; 2] = [Shell::Bash, Shell::Zsh];

fn words(shell: Shell, src: &str) -> Option<Vec<Vec<String>>> {
    let commands = shell.commands(src)?;

    Some(commands.iter().map(|c| c.words().to_vec()).collect())
}

fn wrappers(src: &str) -> Vec<Wrapper> {
    let commands = Shell::Bash.commands(src).unwrap();

    commands[0].wrappers().to_vec()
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
            let expected: Vec<Vec<String>> = expected
                .iter()
                .map(|w| w.iter().map(|s| s.to_string()).collect())
                .collect();
            assert_eq!(words(shell, src), Some(expected), "{shell:?} {src:?}");
        }
    }
}

/// Anything a shell could expand, run or glob differently from how it's spelled.
#[test]
fn expansions_globs_and_control_flow_are_never_vouched_for() {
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
        "LD_PRELOAD=x.so ls",
        "sudo ls",
        "watch ls",
        "timeout --weird 5 ls",
        long.as_str(),
    ];

    for shell in SHELLS {
        for src in rejected {
            assert_eq!(words(shell, src), None, "{shell:?} {src:?}");
        }
    }
}

#[test]
fn wrappers_are_kept_apart_from_the_command_they_run() {
    let nested = Shell::Bash
        .commands("RUST_LOG=debug nohup nice -n 5 time -p make test")
        .unwrap();

    assert_eq!(nested[0].words(), ["make", "test"]);
    assert_eq!(
        nested[0].wrappers(),
        [
            Wrapper::Nohup,
            Wrapper::Nice { adjustment: 5 },
            Wrapper::Time
        ]
    );
    assert_eq!(
        wrappers("nice cargo build"),
        [Wrapper::Nice { adjustment: 10 }]
    );
    assert!(wrappers("command -v rg").is_empty());
}

/// A misread duration would show the wrong countdown.
#[test]
fn timeout_durations_are_read_the_way_gnu_timeout_reads_them() {
    let timeout = |src: &str| match &wrappers(src)[..] {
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
        wrappers("timeout -k 5s --signal=INT 30 make"),
        [Wrapper::Timeout {
            duration: Some(Duration::from_secs(30)),
            kill_after: Some(Duration::from_secs(5)),
            signal: Some("INT".into()),
        }]
    );
}

#[test]
fn login_shells_without_a_grammar_get_none() {
    assert_eq!(Shell::from_path("/bin/zsh"), Some(Shell::Zsh));
    assert_eq!(Shell::from_path("/bin/sh"), Some(Shell::Bash));
    assert_eq!(Shell::from_path("/usr/bin/fish"), None);
}
