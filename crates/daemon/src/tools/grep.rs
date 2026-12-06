//! Grep: search file contents with a regular expression, built on ripgrep's crates.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use futures_util::future::BoxFuture;
use grep_matcher::Matcher;
use grep_regex::{RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{
    BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkContextKind, SinkMatch,
};
use hame_proto::conversation::ToolDef;
use ignore::overrides::{Override, OverrideBuilder};
use ignore::types::TypesBuilder;
use serde::Deserialize;
use serde_json::{Value, json};

use super::glob::{search_root, shown, walker};
use super::{Access, Tool, ToolContext, ToolOutput, blocking, def, input_path, parse};

/// Results longer than this are saved to a file.
const RESULT_LIMIT: usize = 20_000;
/// Default number of lines (or files) shown.
const DEFAULT_HEAD_LIMIT: usize = 250;
/// Lines longer than this are left out.
const MAX_COLUMNS: usize = 500;

pub(crate) struct Grep;

#[derive(Deserialize, Default, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Content,
    #[default]
    FilesWithMatches,
    Count,
}

#[derive(Deserialize)]
struct Input {
    pattern: String,
    path: Option<String>,
    glob: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    output_mode: Mode,
    #[serde(rename = "-i", default)]
    case_insensitive: bool,
    #[serde(rename = "-n")]
    line_numbers: Option<bool>,
    #[serde(rename = "-o", default)]
    only_matching: bool,
    #[serde(rename = "-A")]
    after: Option<usize>,
    #[serde(rename = "-B")]
    before: Option<usize>,
    #[serde(rename = "-C")]
    around: Option<usize>,
    context: Option<usize>,
    #[serde(default)]
    multiline: bool,
    head_limit: Option<usize>,
    #[serde(default)]
    offset: usize,
}

impl Tool for Grep {
    fn def(&self) -> ToolDef {
        def(
            "Grep",
            "Search file contents with a regular expression (ripgrep syntax). Searches `path` \
             (an absolute file or folder; leave it out for the working directory), following \
             .gitignore and skipping version-control folders. `output_mode` is \
             `files_with_matches` (the default: matching files, newest first), `content` \
             (matching lines as path:line:text) or `count`. Filter with `glob` (e.g. `*.rs`, \
             `!**/tests/**`) or `type` (e.g. `rust`, `py`). Results stop at `head_limit` \
             (default 250, 0 for no limit); use `offset` to page.",
            json!({
                "pattern": {"type": "string", "description": "The regular expression"},
                "path": {"type": "string", "description": "The file or folder to search"},
                "glob": {"type": "string", "description": "Only files matching these globs (space or comma separated)"},
                "type": {"type": "string", "description": "Only files of this type, like rust, py or js"},
                "output_mode": {"type": "string", "enum": ["content", "files_with_matches", "count"]},
                "-i": {"type": "boolean", "description": "Ignore case"},
                "-n": {"type": "boolean", "description": "Show line numbers (content mode; on by default)"},
                "-o": {"type": "boolean", "description": "Show only the matching part of each line (content mode)"},
                "-A": {"type": "integer", "minimum": 0, "description": "Lines after each match (content mode)"},
                "-B": {"type": "integer", "minimum": 0, "description": "Lines before each match (content mode)"},
                "-C": {"type": "integer", "minimum": 0, "description": "Lines around each match (content mode)"},
                "context": {"type": "integer", "minimum": 0, "description": "Same as -C"},
                "multiline": {"type": "boolean", "description": "Let the pattern match across lines (. matches newlines)"},
                "head_limit": {"type": "integer", "minimum": 0, "description": "Show at most this many lines or files (default 250, 0 for all)"},
                "offset": {"type": "integer", "minimum": 0, "description": "Skip this many lines or files first"},
            }),
            &["pattern"],
        )
    }

    fn access(&self, input: &Value, ctx: &ToolContext) -> Access {
        Access::Read(input_path(input, "path", ctx))
    }

    fn result_limit(&self) -> Option<usize> {
        Some(RESULT_LIMIT)
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(blocking(move || match grep(input, &ctx) {
            Ok(output) | Err(output) => output,
        }))
    }
}

fn grep(input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolOutput> {
    let input: Input = parse(input)?;
    let root = search_root(input.path.as_deref(), ctx)?;
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(input.case_insensitive)
        .multi_line(true)
        .dot_matches_new_line(input.multiline)
        .build(&input.pattern)
        .map_err(|e| ToolOutput::error(format!("Invalid pattern: {e}")))?;
    let filter = glob_filter(&root, input.glob.as_deref())?;
    let context = input.context.or(input.around);
    let (before, after) = match (input.output_mode, context) {
        (Mode::Content, Some(n)) => (n, n),
        (Mode::Content, None) => (input.before.unwrap_or(0), input.after.unwrap_or(0)),
        _ => (0, 0),
    };
    let mut searcher = SearcherBuilder::new()
        .line_number(true)
        .before_context(before)
        .after_context(after)
        .multi_line(input.multiline)
        .binary_detection(BinaryDetection::quit(b'\x00'))
        .build();

    let mut results: Vec<FileResult> = Vec::new();
    for path in files(&root, &filter, input.kind.as_deref())? {
        let mut sink = Collect {
            matcher: &matcher,
            only_matching: input.only_matching,
            lines: Vec::new(),
            matches: 0,
        };
        if searcher.search_path(&matcher, &path, &mut sink).is_err() || sink.matches == 0 {
            continue;
        }
        let modified = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        results.push(FileResult {
            shown: shown(&path, &ctx.working_dir),
            modified,
            lines: sink.lines,
            matches: sink.matches,
        });
    }

    if results.is_empty() {
        return Ok(ToolOutput::text(match input.output_mode {
            Mode::FilesWithMatches => "No files found",
            _ => "No matches found",
        }));
    }

    Ok(ToolOutput::text(
        input.render(results, before > 0 || after > 0),
    ))
}

impl Input {
    /// The results as text in the requested mode, paged by `head_limit` and `offset`.
    fn render(&self, mut results: Vec<FileResult>, with_context: bool) -> String {
        match self.output_mode {
            Mode::FilesWithMatches => {
                results.sort_by(|a, b| {
                    b.modified
                        .cmp(&a.modified)
                        .then_with(|| a.shown.cmp(&b.shown))
                });
                let total = results.len();
                let (names, note) = self.page(results.into_iter().map(|r| r.shown).collect());
                let mut text = format!("Found {total} files\n{}", names.join("\n"));
                if let Some(note) = note {
                    text.push_str(&format!("\n{note}"));
                }

                text
            }
            Mode::Count => {
                results.sort_by(|a, b| a.shown.cmp(&b.shown));
                let total: usize = results.iter().map(|r| r.matches).sum();
                let files = results.len();
                let (lines, note) = self.page(
                    results
                        .into_iter()
                        .map(|r| format!("{}:{}", r.shown, r.matches))
                        .collect(),
                );
                let mut text = lines.join("\n");
                if let Some(note) = note {
                    text.push_str(&format!("\n{note}"));
                }
                text.push_str(&format!(
                    "\n\nFound {total} total occurrences across {files} files."
                ));

                text
            }
            Mode::Content => {
                results.sort_by(|a, b| a.shown.cmp(&b.shown));
                let numbers = self.line_numbers.unwrap_or(true);
                let mut out = Vec::new();
                for (i, file) in results.iter().enumerate() {
                    if with_context && i > 0 {
                        out.push("--".to_string());
                    }
                    out.extend(
                        file.lines
                            .iter()
                            .map(|line| line.render(&file.shown, numbers)),
                    );
                }
                let (lines, note) = self.page(out);
                let mut text = lines.join("\n");
                if let Some(note) = note {
                    text.push_str(&format!("\n\n{note}"));
                }

                text
            }
        }
    }

    /// The entries within `offset` and `head_limit`, with a note when some were left out.
    fn page(&self, entries: Vec<String>) -> (Vec<String>, Option<String>) {
        let limit = match self.head_limit {
            Some(0) => usize::MAX,
            Some(n) => n,
            None => DEFAULT_HEAD_LIMIT,
        };
        let total = entries.len();
        let shown: Vec<String> = entries.into_iter().skip(self.offset).take(limit).collect();
        let cut = self.offset + shown.len() < total;
        let note = (cut || self.offset > 0).then(|| {
            format!(
                "[Showing results with pagination = limit: {}, offset: {}]",
                self.head_limit.unwrap_or(DEFAULT_HEAD_LIMIT),
                self.offset
            )
        });

        (shown, note)
    }
}

struct FileResult {
    shown: String,
    modified: SystemTime,
    lines: Vec<Line>,
    matches: usize,
}

enum Line {
    Text {
        number: Option<u64>,
        text: String,
        /// A context line rather than a match.
        context: bool,
    },
    /// A gap between groups of lines.
    Break,
}

impl Line {
    /// As ripgrep prints it: `path:line:text` for a match, `path-line-text` for context.
    fn render(&self, path: &str, numbers: bool) -> String {
        match self {
            Line::Break => "--".to_string(),
            Line::Text {
                number,
                text,
                context,
            } => {
                let sep = if *context { '-' } else { ':' };
                match (numbers, number) {
                    (true, Some(n)) => format!("{path}{sep}{n}{sep}{text}"),
                    _ => format!("{path}{sep}{text}"),
                }
            }
        }
    }
}

/// Collects one file's matching (and context) lines.
struct Collect<'a> {
    matcher: &'a RegexMatcher,
    only_matching: bool,
    lines: Vec<Line>,
    matches: usize,
}

impl Sink for Collect<'_> {
    type Error = std::io::Error;

    fn matched(&mut self, _: &Searcher, found: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.matches += 1;
        let first = found.line_number();
        if self.only_matching {
            let bytes = found.bytes();
            let _ = self.matcher.find_iter(bytes, |m| {
                self.lines.push(Line::Text {
                    number: first,
                    text: String::from_utf8_lossy(&bytes[m]).into_owned(),
                    context: false,
                });
                true
            });
            return Ok(true);
        }
        for (i, line) in found.lines().enumerate() {
            self.lines.push(Line::Text {
                number: first.map(|n| n + i as u64),
                text: clip(line),
                context: false,
            });
        }
        Ok(true)
    }

    fn context(&mut self, _: &Searcher, ctx: &SinkContext<'_>) -> Result<bool, Self::Error> {
        if matches!(ctx.kind(), SinkContextKind::Other) {
            return Ok(true);
        }
        self.lines.push(Line::Text {
            number: ctx.line_number(),
            text: clip(ctx.bytes()),
            context: true,
        });
        Ok(true)
    }

    fn context_break(&mut self, _: &Searcher) -> Result<bool, Self::Error> {
        self.lines.push(Line::Break);
        Ok(true)
    }
}

/// A line as text, without its line ending; very long lines are left out.
fn clip(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    let text = text.trim_end_matches(['\n', '\r']);
    if text.chars().count() > MAX_COLUMNS {
        "[Omitted long line]".to_string()
    } else {
        text.to_string()
    }
}

/// Globs from the input (separated by spaces or commas, unless they use braces) as a
/// filter; `!glob` excludes.
fn glob_filter(root: &Path, globs: Option<&str>) -> Result<Option<Override>, ToolOutput> {
    let Some(globs) = globs.filter(|g| !g.trim().is_empty()) else {
        return Ok(None);
    };
    let parts: Vec<&str> = if globs.contains('{') {
        vec![globs.trim()]
    } else {
        globs
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|p| !p.is_empty())
            .collect()
    };
    let mut builder = OverrideBuilder::new(root);
    for part in parts {
        builder
            .add(part)
            .map_err(|e| ToolOutput::error(format!("Invalid glob `{part}`: {e}")))?;
    }
    builder
        .build()
        .map(Some)
        .map_err(|e| ToolOutput::error(format!("Invalid glob: {e}")))
}

/// The files to search under `root` (or `root` itself if it's a file).
fn files(
    root: &Path,
    filter: &Option<Override>,
    kind: Option<&str>,
) -> Result<Vec<PathBuf>, ToolOutput> {
    if root.is_file() {
        return Ok(vec![root.to_path_buf()]);
    }
    let mut walk = walker(root, true);
    if let Some(kind) = kind {
        let mut types = TypesBuilder::new();
        types.add_defaults();
        types.select(kind);
        let types = types
            .build()
            .map_err(|e| ToolOutput::error(format!("Unknown file type `{kind}`: {e}")))?;
        walk.types(types);
    }
    let mut found = Vec::new();
    for entry in walk.build().flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if let Some(filter) = filter {
            let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
            let matched = filter.matched(relative, false);
            if matched.is_ignore() || (matched.is_none() && filter.num_whitelists() > 0) {
                continue;
            }
        }
        found.push(entry.into_path());
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::super::read::tests::{ctx, text};
    use super::*;

    fn setup() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let w = |rel: &str, content: &str| {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        };
        w(
            "src/main.rs",
            "fn main() {\n    let retry = 3;\n    run(retry);\n}\n",
        );
        w("src/lib.rs", "pub fn run(n: u32) {}\n// Retry later\n");
        w("docs/notes.md", "retry with backoff\n");
        w("target/gen.rs", "let retry = 0;\n");
        w(".gitignore", "target/\n");
        w(".github/ci.yml", "retry: 2\n");
        dir
    }

    /// The result, with paths' separators as `/`: they print with the OS's own.
    fn run(dir: &Path, input: Value) -> String {
        match grep(input, &ctx(dir)) {
            Ok(o) | Err(o) => text(&o).replace(std::path::MAIN_SEPARATOR, "/"),
        }
    }

    #[test]
    fn files_with_matches_by_default() {
        let dir = setup();
        let out = run(dir.path(), json!({"pattern": "retry"}));
        let mut lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.remove(0), "Found 3 files");
        lines.sort();
        // Ignored folders are skipped; hidden ones searched.
        assert_eq!(lines, [".github/ci.yml", "docs/notes.md", "src/main.rs"]);
        assert_eq!(run(dir.path(), json!({"pattern": "zzz"})), "No files found");
    }

    #[test]
    fn content_with_context_and_filters() {
        let dir = setup();
        assert_eq!(
            run(
                dir.path(),
                json!({"pattern": "retry", "output_mode": "content", "type": "rust"})
            ),
            "src/main.rs:2:    let retry = 3;\nsrc/main.rs:3:    run(retry);"
        );
        assert_eq!(
            run(
                dir.path(),
                json!({"pattern": "retry", "output_mode": "content", "-i": true, "glob": "*.rs", "-n": false})
            ),
            "src/lib.rs:// Retry later\nsrc/main.rs:    let retry = 3;\nsrc/main.rs:    run(retry);"
        );
        assert_eq!(
            run(
                dir.path(),
                json!({"pattern": "let retry", "output_mode": "content", "-C": 1, "path": dir.path().join("src").display().to_string()})
            ),
            "src/main.rs-1-fn main() {\nsrc/main.rs:2:    let retry = 3;\nsrc/main.rs-3-    run(retry);"
        );
        assert_eq!(
            run(
                dir.path(),
                json!({"pattern": "r[a-z]+y", "output_mode": "content", "-o": true, "glob": "!src/**"})
            ),
            ".github/ci.yml:1:retry\ndocs/notes.md:1:retry"
        );
    }

    #[test]
    fn counts_and_pages() {
        let dir = setup();
        assert_eq!(
            run(
                dir.path(),
                json!({"pattern": "retry", "output_mode": "count", "type": "rust"})
            ),
            "src/main.rs:2\n\nFound 2 total occurrences across 1 files."
        );
        let paged = run(
            dir.path(),
            json!({"pattern": "retry", "output_mode": "content", "head_limit": 1, "offset": 1}),
        );
        assert_eq!(
            paged,
            "docs/notes.md:1:retry with backoff\n\n[Showing results with pagination = limit: 1, offset: 1]"
        );
    }

    #[test]
    fn multiline_and_bad_input() {
        let dir = setup();
        assert_eq!(
            run(
                dir.path(),
                json!({"pattern": "retry = 3;\\s+run", "output_mode": "content", "multiline": true})
            ),
            "src/main.rs:2:    let retry = 3;\nsrc/main.rs:3:    run(retry);"
        );
        assert!(run(dir.path(), json!({"pattern": "("})).starts_with("Invalid pattern"));
        assert!(
            run(dir.path(), json!({"pattern": "x", "type": "nope"}))
                .starts_with("Unknown file type")
        );
    }
}
