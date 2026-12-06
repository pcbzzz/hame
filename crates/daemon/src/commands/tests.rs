use super::{OUTPUT_LIMIT, Output};

#[test]
fn a_long_output_is_cut_at_the_character_limit_and_counts_the_lines_left() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("c.output");
    // 3000 lines of 50 two-byte characters: past the first read, and a byte-based cut would
    // land mid-line.
    let line = format!("{}\n", "é".repeat(49));
    std::fs::write(&file, line.repeat(3000)).unwrap();

    let output = Output::read(&file);

    assert_eq!(output.text, line.repeat(OUTPUT_LIMIT / 50));
    assert_eq!(output.lines_left, 3000 - OUTPUT_LIMIT / 50);
}

/// An executable file named `name` in `dir`.
#[cfg(unix)]
fn program(dir: &std::path::Path, name: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let file = dir.join(name);
    std::fs::write(&file, "").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();

    file
}

#[cfg(unix)]
#[test]
fn a_login_shell_we_cannot_parse_gives_way_to_zsh_on_path() {
    let dir = tempfile::tempdir().unwrap();
    let zsh = program(dir.path(), "zsh");

    let found = super::shell::LoginShell::find(Some("/usr/bin/fish"), dir.path().as_os_str());

    assert_eq!(found.map(|shell| shell.path), Some(zsh));
}

#[cfg(unix)]
#[test]
fn the_users_own_bash_wins_over_a_zsh_on_path() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    program(&bin, "zsh");
    let bash = program(dir.path(), "bash");

    let found = super::shell::LoginShell::find(bash.to_str(), bin.as_os_str());

    assert_eq!(found.map(|shell| shell.path), Some(bash));
}
