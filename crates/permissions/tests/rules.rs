//! Rule syntax and matching, through `Rule::parse`.

use std::path::Path;

use harness_permissions::{Anchors, Rule, RuleError};

fn parse(text: &str) -> Result<Rule, RuleError> {
    let anchors = Anchors {
        root: Path::new("/w/app"),
        cwd: Path::new("/w/app/src"),
        home: Path::new("/home/me"),
    };
    Rule::parse(text, &anchors)
}

fn rule(text: &str) -> Rule {
    parse(text).unwrap()
}

#[test]
fn bash_rules_match_whole_words_and_take_regex_characters_literally() {
    let ls = rule("Bash(ls *)");
    let legacy = rule("Bash(npm test:*)");
    let middle = rule("Bash(git log * main)");
    let dotted = rule("Bash(echo a.b)");

    assert!(ls.matches_command("ls") && ls.matches_command("ls -la"));
    assert!(!ls.matches_command("lsof"));
    assert!(rule("Bash(ls*)").matches_command("lsof"));
    assert!(legacy.matches_command("npm test") && legacy.matches_command("npm test -- --watch"));
    assert!(!legacy.matches_command("npm testing"));
    assert!(!rule("Bash(git status)").matches_command("git status -s"));
    assert!(middle.matches_command("git log --oneline main"));
    assert!(!middle.matches_command("git log main --all"));
    assert!(rule("Bash(* --version)").matches_command("node --version"));
    assert!(dotted.matches_command("echo a.b") && !dotted.matches_command("echo axb"));
    assert!(rule("Bash").matches_command("anything") && rule("Bash(*)").matches_command("x"));
}

#[test]
fn path_rules_are_anchored_by_their_prefix_and_cover_folder_contents() {
    let env = rule("Read(.env)");
    let docs = rule("Edit(/docs/**)");
    let ssh = rule("Read(~/.ssh/**)");

    // A bare name matches at any depth under the working directory.
    assert!(env.matches_read(Path::new("/w/app/src/deep/.env")));
    assert!(!env.matches_read(Path::new("/w/app/.env")));
    assert!(docs.matches_write(Path::new("/w/app/docs/a/b.md")));
    assert!(!docs.matches_write(Path::new("/w/app/src/docs/a.md")));
    assert!(rule("Read(//etc/**)").matches_read(Path::new("/etc/hosts")));
    assert!(ssh.matches_read(Path::new("/home/me/.ssh/id_ed25519")));
    assert!(!ssh.matches_read(Path::new("/w/app/.ssh/x")));
    assert!(rule("Edit(target/)").matches_write(Path::new("/w/app/src/target/debug/x")));
    assert!(!env.matches_write(Path::new("/w/app/src/.env")));
    assert!(rule("Write(/x)").matches_write(Path::new("/w/app/x")));
}

#[test]
fn mcp_globs_without_a_server_can_deny_but_not_allow() {
    let any = rule("mcp__*");
    let github = rule("mcp__github__*");
    let server = rule("mcp__github");

    assert!(any.matches_tool("mcp__github__x") && !any.may_allow_tool("mcp__github__x"));
    assert!(github.matches_tool("mcp__github__list") && github.may_allow_tool("mcp__github__x"));
    assert!(server.matches_tool("mcp__github__create_issue"));
    assert!(!server.matches_tool("mcp__githubber__x"));
    assert!(!rule("TaskCreate").matches_tool("TaskList"));
}

#[test]
fn malformed_rules_are_refused() {
    assert!(matches!(parse("Bash(ls"), Err(RuleError::Unclosed(_))));
    assert!(matches!(parse("(ls)"), Err(RuleError::NoTool(_))));
    assert!(matches!(parse("Ba sh"), Err(RuleError::NoTool(_))));
}

#[test]
fn a_path_rule_with_an_invalid_glob_is_refused_rather_than_ignored() {
    let refused = parse("Edit(**/*.{rs)");

    assert!(matches!(refused, Err(RuleError::Pattern { .. })));
}
