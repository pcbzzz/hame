//! Write: create a file or replace one the session has read in full.

use std::path::Path;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use hame_proto::conversation::ToolDef;
use serde::Deserialize;
use serde_json::{Value, json};

use super::files::{FileStates, Status};
use super::{Access, Tool, ToolContext, ToolOutput, absolute, blocking, def, input_path, parse};

/// Said after a write, so the agent doesn't read the file back.
pub(super) const KNOWN: &str =
    "Its contents are now known to you, so there's no need to read it back.";

pub(crate) struct Write {
    pub files: Arc<FileStates>,
}

#[derive(Deserialize)]
struct Input {
    file_path: String,
    content: String,
}

impl Tool for Write {
    fn def(&self) -> ToolDef {
        def(
            "Write",
            "Write a file, creating it (and its folders) or replacing it. `file_path` must be \
             absolute. An existing file must have been read in full with Read first, and must \
             not have changed since. Prefer Edit for changing part of a file.",
            json!({
                "file_path": {"type": "string", "description": "The absolute path of the file"},
                "content": {"type": "string", "description": "The file's complete new contents"},
            }),
            &["file_path", "content"],
        )
    }

    fn access(&self, input: &Value, ctx: &ToolContext) -> Access {
        Access::Write(input_path(input, "file_path", ctx))
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        let files = Arc::clone(&self.files);
        Box::pin(blocking(move || match write(&files, input, &ctx) {
            Ok(output) | Err(output) => output,
        }))
    }
}

fn write(files: &FileStates, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolOutput> {
    let input: Input = parse(input)?;
    let path = absolute(&input.file_path)?;
    if !path.exists() {
        return create(files, &path, &input.content, ctx);
    }
    if path.is_dir() {
        return Err(ToolOutput::error(format!(
            "{} is a folder, not a file.",
            path.display()
        )));
    }

    let current = read_existing(&path)?;
    match files.status(ctx.session, &path, &current) {
        Status::NotRead => {
            return Err(ToolOutput::error(
                "This file hasn't been read yet. Read it first, then write it.",
            ));
        }
        Status::Unchanged { whole: false } => {
            return Err(ToolOutput::error(
                "Nothing was written: the file was only read in part. Read it in one call \
                 without `offset` or `limit` before replacing it.",
            ));
        }
        Status::Changed => return Err(changed()),
        Status::Unchanged { whole: true } => {}
    }

    std::fs::write(&path, &input.content)
        .map_err(|e| ToolOutput::error(format!("Couldn't write {}: {e}", path.display())))?;
    files.saw(ctx.session, &path, input.content.as_bytes(), true);

    Ok(ToolOutput::text(format!(
        "The file {} has been updated. {KNOWN}",
        path.display()
    )))
}

/// Creates a file and its folders, recording the new contents as seen.
pub(super) fn create(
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

pub(super) fn read_existing(path: &Path) -> Result<Vec<u8>, ToolOutput> {
    std::fs::read(path)
        .map_err(|e| ToolOutput::error(format!("Couldn't read {}: {e}", path.display())))
}

pub(super) fn changed() -> ToolOutput {
    ToolOutput::error(
        "The file has changed since you read it (the user, a formatter or another session \
         edited it). Read it again before changing it.",
    )
}

#[cfg(test)]
mod tests {
    use super::super::read::tests::{ctx, text};
    use super::*;

    fn run(files: &FileStates, dir: &Path, input: Value) -> ToolOutput {
        match write(files, input, &ctx(dir)) {
            Ok(o) | Err(o) => o,
        }
    }

    #[test]
    fn creates_files_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/deep/a.txt");
        let out = run(
            &FileStates::default(),
            dir.path(),
            json!({"file_path": path.display().to_string(), "content": "hi"}),
        );
        assert!(text(&out).starts_with("File created successfully"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hi");
    }

    #[test]
    fn replacing_needs_a_whole_unchanged_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "old").unwrap();
        let files = FileStates::default();
        let input = || json!({"file_path": path.display().to_string(), "content": "new"});
        let out = run(&files, dir.path(), input());
        assert!(out.is_error && text(&out).contains("hasn't been read"));
        files.saw(uuid::Uuid::nil(), &path, b"old", false);
        assert!(text(&run(&files, dir.path(), input())).contains("only read in part"));
        files.saw(uuid::Uuid::nil(), &path, b"old", true);
        std::fs::write(&path, "edited by the user").unwrap();
        assert!(text(&run(&files, dir.path(), input())).contains("changed since you read it"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "edited by the user"
        );
        files.saw(uuid::Uuid::nil(), &path, b"edited by the user", true);
        let out = run(&files, dir.path(), input());
        assert!(!out.is_error && text(&out).contains("has been updated"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        // The write counts as having seen the new contents.
        assert!(!run(&files, dir.path(), input()).is_error);
    }
}
