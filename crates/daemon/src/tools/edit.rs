//! Edit: replace exact text in a file the session has read.

use futures_util::future::BoxFuture;
use std::path::Path;
use std::sync::Arc;

use hame_proto::conversation::ToolDef;
use serde::Deserialize;
use serde_json::{Value, json};

use super::files::{FileStates, Status};
use super::write::{KNOWN, changed, read_existing};
use super::{Access, Tool, ToolContext, ToolOutput, absolute, blocking, def, input_path, parse};

pub(crate) struct Edit {
    pub files: Arc<FileStates>,
}

#[derive(Deserialize)]
struct Input {
    file_path: String,
    old_string: String,
    new_string: String,
    #[serde(default)]
    replace_all: bool,
}

impl Tool for Edit {
    fn def(&self) -> ToolDef {
        def(
            "Edit",
            "Replace exact text in a file. `file_path` must be absolute, and the file must have \
             been read with Read first. `old_string` must match the file exactly (including \
             indentation) and only once, unless `replace_all` is set; add surrounding lines to \
             make it unique. An empty `old_string` creates a new file containing `new_string`.",
            json!({
                "file_path": {"type": "string", "description": "The absolute path of the file"},
                "old_string": {"type": "string", "description": "The exact text to replace"},
                "new_string": {"type": "string", "description": "The text to put in its place"},
                "replace_all": {"type": "boolean", "default": false, "description": "Replace every occurrence"},
            }),
            &["file_path", "old_string", "new_string"],
        )
    }

    fn access(&self, input: &Value, ctx: &ToolContext) -> Access {
        Access::Write(input_path(input, "file_path", ctx))
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        let files = Arc::clone(&self.files);
        Box::pin(blocking(move || match edit(&files, input, &ctx) {
            Ok(output) | Err(output) => output,
        }))
    }
}

fn edit(files: &FileStates, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolOutput> {
    let input: Input = parse(input)?;
    let path = absolute(&input.file_path)?;
    if input.old_string == input.new_string {
        return Err(ToolOutput::error(
            "No changes to make: old_string and new_string are the same.",
        ));
    }
    if !path.exists() {
        if !input.old_string.is_empty() {
            return Err(ToolOutput::error(format!(
                "File does not exist: {}.",
                path.display()
            )));
        }
        return create(files, &path, &input.new_string, ctx);
    }
    let current = read_existing(&path)?;
    let status = files.status(ctx.session, &path, &current);
    let whole = match status {
        Status::NotRead => {
            return Err(ToolOutput::error(
                "This file hasn't been read yet. Read it first, then edit it.",
            ));
        }
        Status::Unchanged { whole } => whole,
        Status::Changed => false,
    };
    let text = String::from_utf8(current).map_err(|_| {
        ToolOutput::error("The file isn't valid UTF-8 text, so it can't be edited.")
    })?;
    if input.old_string.is_empty() {
        return Err(ToolOutput::error(
            "old_string is empty, but the file exists. Give the text to replace.",
        ));
    }
    let matches = text.matches(&input.old_string).count();
    if matches == 0 {
        return Err(ToolOutput::error(format!(
            "The text to replace wasn't found in the file. old_string: {}",
            input.old_string
        )));
    }
    if matches > 1 && !input.replace_all {
        return Err(ToolOutput::error(format!(
            "Found {matches} matches of the text to replace, but replace_all is false. To \
             replace all of them, set replace_all to true; to replace one, add surrounding \
             lines so it matches exactly once. old_string: {}",
            input.old_string
        )));
    }
    // A file changed since the read may still be edited when the text to replace is
    // unambiguous: the change is exactly what the agent asked for.
    if status == Status::Changed && matches != 1 {
        return Err(changed());
    }
    let updated = if input.replace_all {
        text.replace(&input.old_string, &input.new_string)
    } else {
        text.replacen(&input.old_string, &input.new_string, 1)
    };
    std::fs::write(&path, &updated)
        .map_err(|e| ToolOutput::error(format!("Couldn't write {}: {e}", path.display())))?;
    files.saw(ctx.session, &path, updated.as_bytes(), whole);
    let mut message = if input.replace_all {
        format!(
            "The file {} has been updated: all {matches} occurrences were replaced.",
            path.display()
        )
    } else {
        format!("The file {} has been updated.", path.display())
    };
    if status == Status::Changed {
        message.push_str(
            " Note: the file had other changes since you read it, which you haven't seen.",
        );
    }
    Ok(ToolOutput::text(message))
}

fn create(
    files: &FileStates,
    path: &Path,
    content: &str,
    ctx: &ToolContext,
) -> Result<ToolOutput, ToolOutput> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| ToolOutput::error(format!("Couldn't create {}: {e}", dir.display())))?;
    }
    std::fs::write(path, content)
        .map_err(|e| ToolOutput::error(format!("Couldn't write {}: {e}", path.display())))?;
    files.saw(ctx.session, path, content.as_bytes(), true);
    Ok(ToolOutput::text(format!(
        "File created successfully at {}. {KNOWN}",
        path.display()
    )))
}

#[cfg(test)]
mod tests {
    use super::super::read::tests::{ctx, text};
    use super::*;
    use uuid::Uuid;

    fn run(files: &FileStates, dir: &Path, input: Value) -> ToolOutput {
        match edit(files, input, &ctx(dir)) {
            Ok(o) | Err(o) => o,
        }
    }

    fn setup(content: &str) -> (tempfile::TempDir, std::path::PathBuf, FileStates) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.rs");
        std::fs::write(&path, content).unwrap();
        let files = FileStates::default();
        files.saw(Uuid::nil(), &path, content.as_bytes(), true);
        (dir, path, files)
    }

    fn input(path: &Path, old: &str, new: &str, all: bool) -> Value {
        json!({"file_path": path.display().to_string(), "old_string": old, "new_string": new, "replace_all": all})
    }

    #[test]
    fn replaces_exact_text_once_or_everywhere() {
        let (dir, path, files) = setup("let a = 1;\nlet b = 1;\n");
        let out = run(&files, dir.path(), input(&path, "a = 1", "a = 2", false));
        assert!(!out.is_error, "{}", text(&out));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "let a = 2;\nlet b = 1;\n"
        );
        let many = run(&files, dir.path(), input(&path, "let", "const", false));
        assert!(many.is_error && text(&many).starts_with("Found 2 matches"));
        let all = run(&files, dir.path(), input(&path, "let", "const", true));
        assert!(text(&all).contains("all 2 occurrences"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "const a = 2;\nconst b = 1;\n"
        );
    }

    #[test]
    fn refusals() {
        let (dir, path, files) = setup("x\n");
        let missing = run(&files, dir.path(), input(&path, "y", "z", false));
        assert!(missing.is_error && text(&missing).contains("wasn't found"));
        let same = run(&files, dir.path(), input(&path, "x", "x", false));
        assert!(same.is_error && text(&same).starts_with("No changes"));
        let unread = dir.path().join("b.rs");
        std::fs::write(&unread, "x").unwrap();
        let out = run(&files, dir.path(), input(&unread, "x", "y", false));
        assert!(out.is_error && text(&out).contains("hasn't been read"));
    }

    #[test]
    fn files_changed_since_the_read() {
        let (dir, path, files) = setup("one\ntwo\n");
        std::fs::write(&path, "one\ntwo\nthree two\n").unwrap();
        // Still unambiguous: goes through, with a note.
        let out = run(&files, dir.path(), input(&path, "one", "1", false));
        assert!(!out.is_error && text(&out).contains("other changes"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "1\ntwo\nthree two\n"
        );
        // The edit counts as a read of the result, so the next one is unchanged.
        std::fs::write(&path, "1\ntwo\nthree two\nfour\n").unwrap();
        let ambiguous = run(&files, dir.path(), input(&path, "two", "2", true));
        assert!(ambiguous.is_error && text(&ambiguous).contains("changed since you read it"));
    }

    #[test]
    fn an_empty_old_string_creates_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new.txt");
        let out = run(
            &FileStates::default(),
            dir.path(),
            input(&path, "", "hello", false),
        );
        assert!(text(&out).starts_with("File created"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello");
    }
}
