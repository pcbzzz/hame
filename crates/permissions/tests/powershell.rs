//! Deciding PowerShell commands as PowerShell's own parser reads them, through
//! `Context::decide`. Needs PowerShell: Windows PowerShell on Windows, `pwsh` elsewhere.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use hame_permissions::{Anchors, Context, Decision, Request, Rule, RuleSet};
use hame_proto::control::config::PermissionMode::{self, AcceptEdits, AllowAll, Ask, ReadOnly};
use hame_shell::SearchPath;
use hame_shell::powershell::{Parser, SCRIPT};

const HAME_DATA: &str = "/home/me/.local/share/hame";

/// A parser for one test, stopped when the test ends: a static one would outlive the test
/// process, holding its output handles on Windows.
fn parser() -> Parser {
    // One script per test process, so no test reads a file another is still writing.
    let script =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("parse-{}.ps1", std::process::id()));
    std::fs::write(&script, SCRIPT).unwrap();
    let powershell = match cfg!(windows) {
        true => r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
        false => "pwsh",
    };

    Parser::start(Path::new(powershell), &script).unwrap()
}

struct Setup {
    parser: RefCell<Parser>,
    rules: RuleSet,
    search_path: SearchPath,
    roots: Vec<PathBuf>,
    forbidden: Vec<PathBuf>,
}

fn setup(allow: &[&str], ask: &[&str], deny: &[&str]) -> Setup {
    let anchors = Anchors {
        root: Path::new("/w/app"),
        cwd: Path::new("/w/app"),
        home: Path::new("/home/me"),
    };
    let parse = |list: &[&str]| -> Vec<Rule> {
        list.iter()
            .map(|r| Rule::parse(r, &anchors).unwrap())
            .collect()
    };

    Setup {
        parser: RefCell::new(parser()),
        rules: RuleSet {
            allow: parse(allow),
            ask: parse(ask),
            deny: parse(deny),
        },
        search_path: SearchPath::new(""),
        roots: vec![PathBuf::from("/w/app")],
        forbidden: vec![PathBuf::from(HAME_DATA)],
    }
}

impl Setup {
    fn run(&self, mode: PermissionMode, command: &str) -> Decision {
        let parsed = self.parser.borrow_mut().parse(command).unwrap();
        let ctx = Context {
            mode,
            rules: &self.rules,
            shell: None,
            search_path: &self.search_path,
            cwd: Path::new("/w/app"),
            home: Path::new("/home/me"),
            roots: &self.roots,
            forbidden: &self.forbidden,
            session_dirs: &[],
        };

        ctx.decide(Request::PowerShell(&parsed))
    }
}

fn asks(decision: &Decision) -> bool {
    matches!(decision, Decision::Ask { .. })
}

fn denies(decision: &Decision) -> bool {
    matches!(decision, Decision::Deny { .. })
}

#[test]
fn an_alias_abbreviation_or_other_case_does_not_slip_past_a_deny_rule() {
    let s = setup(&[], &[], &["PowerShell(Remove-Item *)"]);

    for command in [
        "del -r src",
        "Remove-Item -Rec src",
        "remove-item src",
        "ri src",
    ] {
        assert!(denies(&s.run(AllowAll, command)), "{command}");
    }
    assert_eq!(s.run(AllowAll, "Get-Item src"), Decision::Allow);
}

#[test]
fn a_deny_rule_sees_commands_inside_scripts_given_as_strings() {
    let s = setup(&[], &[], &["PowerShell(Remove-Item *)"]);

    assert!(denies(
        &s.run(AllowAll, "Invoke-Expression 'Remove-Item x'")
    ));
    assert!(denies(&s.run(AllowAll, "pwsh -Command 'Remove-Item x'")));
    assert!(denies(&s.run(
        AllowAll,
        "Get-ChildItem | ForEach-Object { Remove-Item $_ }"
    )));
}

#[test]
fn reading_cmdlets_run_inside_the_project_and_ask_outside_it() {
    let s = setup(&[], &[], &[]);

    assert_eq!(s.run(Ask, "Get-ChildItem src"), Decision::Allow);
    assert_eq!(
        s.run(
            Ask,
            "gci -Recurse | Where-Object { $_.Length -gt 1kb } | Sort-Object Length"
        ),
        Decision::Allow
    );
    assert!(asks(&s.run(Ask, "Get-Content /etc/hosts")));
    assert!(asks(&s.run(Ask, "Select-String secret ../other/*.txt")));
}

#[test]
fn code_a_static_check_cannot_see_asks_even_with_an_allow_rule() {
    let s = setup(
        &["PowerShell(Get-Process *)", "PowerShell(Get-Date *)"],
        &[],
        &[],
    );

    for command in [
        "Invoke-Expression 'Get-Date'",
        "'x'.ToUpper()",
        "[IO.File]::Delete('a')",
        "& $tool",
        "Get-Process | ForEach-Object Kill",
        "Start-Process notepad",
        "function Get-Date { Remove-Item x }; Get-Date",
        "$env:PATH = 'C:\\evil'; git status",
        "Get-Date | Sort-Object { Remove-Item x }",
        "Get-Date (",
    ] {
        assert!(asks(&s.run(Ask, command)), "{command}");
    }
}

#[test]
fn accept_edits_allows_file_cmdlets_only_on_paths_inside_the_project() {
    let s = setup(&[], &[], &[]);

    assert_eq!(
        s.run(AcceptEdits, "New-Item -ItemType File src/a.txt"),
        Decision::Allow
    );
    assert_eq!(s.run(AcceptEdits, "Copy-Item src/a src/b"), Decision::Allow);
    assert_eq!(
        s.run(AcceptEdits, "Rename-Item src/a.txt b.txt"),
        Decision::Allow
    );
    assert!(asks(&s.run(Ask, "New-Item -ItemType File src/a.txt")));
    assert!(asks(&s.run(AcceptEdits, "Remove-Item /etc/x")));
    assert!(asks(&s.run(AcceptEdits, "Copy-Item src/a /tmp/b")));
    assert!(asks(
        &s.run(AcceptEdits, "Move-Item src/a -Destination ../b")
    ));
    assert!(asks(&s.run(AcceptEdits, "Remove-Item -Recurse /w/app")));
    assert!(asks(&s.run(
        AcceptEdits,
        "New-Item -ItemType SymbolicLink -Path l -Target /etc"
    )));
    assert!(asks(&s.run(AcceptEdits, "Set-Content .git/config x")));
}

#[test]
fn paths_outside_the_file_system_ask() {
    let s = setup(&[], &[], &[]);

    assert!(asks(&s.run(AcceptEdits, "Remove-Item HKCU:\\Software\\x")));
    assert!(asks(&s.run(Ask, "Get-ChildItem Env:")));
}

#[test]
fn set_location_moves_where_later_paths_are_judged() {
    let s = setup(&[], &[], &[]);

    assert_eq!(
        s.run(Ask, "Set-Location src; Get-ChildItem"),
        Decision::Allow
    );
    assert!(asks(
        &s.run(AcceptEdits, "Set-Location /tmp; Remove-Item x")
    ));
    assert!(asks(&s.run(AcceptEdits, "Pop-Location; Remove-Item x")));
}

#[test]
fn redirects_are_checked_as_writes() {
    let s = setup(&[], &[], &[]);

    assert_eq!(s.run(AcceptEdits, "Get-Date > out.txt"), Decision::Allow);
    assert!(asks(&s.run(Ask, "Get-Date > out.txt")));
    assert!(asks(&s.run(AcceptEdits, "Get-Date > /etc/x")));
    assert_eq!(s.run(Ask, "Get-Date 2>$null"), Decision::Allow);
}

#[test]
fn hames_own_data_is_never_touched_even_with_allow_all() {
    let s = setup(&[], &[], &[]);

    assert!(denies(&s.run(
        AllowAll,
        &format!("Get-Content {HAME_DATA}/credentials.json")
    )));
    assert!(denies(
        &s.run(AllowAll, &format!("Remove-Item -Recurse {HAME_DATA}"))
    ));
}

#[test]
fn programs_use_the_read_only_list_and_rules_by_their_words() {
    let s = setup(&["PowerShell(npm test *)"], &[], &[]);

    assert_eq!(s.run(Ask, "git status"), Decision::Allow);
    assert_eq!(s.run(Ask, "npm test --watch"), Decision::Allow);
    assert_eq!(
        s.run(Ask, "git push origin main"),
        Decision::Ask {
            reason: "run `git push origin main`".into(),
            suggestions: vec!["PowerShell(git push *)".into()],
        }
    );
}

#[test]
fn read_only_mode_runs_only_what_reads() {
    let s = setup(&[], &[], &[]);

    assert_eq!(
        s.run(ReadOnly, "Get-ChildItem src | Measure-Object"),
        Decision::Allow
    );
    assert!(denies(
        &s.run(ReadOnly, "New-Item -ItemType File src/a.txt")
    ));
    assert!(denies(&s.run(ReadOnly, "Get-Date > out.txt")));
}
