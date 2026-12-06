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
