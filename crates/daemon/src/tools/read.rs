//! Read: a file's lines, numbered like `cat -n`; images as image blocks; notebooks as
//! their cells.

use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use hame_proto::conversation::{Block, ToolDef};
use hame_store::Blobs;
use serde::Deserialize;
use serde_json::{Value, json};

use super::files::FileStates;
use super::{Access, Tool, ToolContext, ToolOutput, absolute, blocking, def, input_path, parse};

/// A read without `limit` can be at most this big.
const MAX_BYTES: u64 = 256 * 1024;
/// Nor longer than this, in estimated tokens.
const MAX_TOKENS: usize = 25_000;
/// Images are scaled down to fit in this many pixels each way.
const MAX_IMAGE_SIDE: u32 = 2000;
/// And must encode to at most this many bytes of base64.
const MAX_IMAGE_BASE64: usize = 5 * 1024 * 1024;
/// A PDF up to this many pages can be read without `pages`.
const MAX_PDF_PAGES_WHOLE: u32 = 10;
/// At most this many pages per read.
const MAX_PDF_PAGES: u32 = 20;
/// A PDF sent must encode to at most this many bytes of base64.
const MAX_PDF_BASE64: usize = 24 * 1024 * 1024;

pub(crate) struct Read {
    pub files: Arc<FileStates>,
    /// Where images and PDFs read are stored, as attachments.
    pub blobs: Blobs,
}

#[derive(Deserialize)]
struct Input {
    file_path: String,
    offset: Option<u64>,
    limit: Option<u64>,
    pages: Option<String>,
}

impl Tool for Read {
    fn def(&self) -> ToolDef {
        def(
            "Read",
            "Read a file from the local filesystem. `file_path` must be absolute. Lines come \
             back numbered (number, tab, line). By default the whole file is read, up to 256 KB \
             and 25,000 tokens; for longer files pass `offset` (the 1-based line to start at) \
             and `limit` (how many lines). PNG, JPEG, GIF and WebP images come back as images. \
             Jupyter notebooks (.ipynb) come back as their cells with outputs. PDFs come back \
             as documents; a PDF over 10 pages needs `pages` (at most 20 per read). Reading a folder \
             fails; use Glob or `ls` for that.",
            json!({
                "file_path": {"type": "string", "description": "The absolute path of the file"},
                "offset": {"type": "integer", "minimum": 0, "description": "The line to start at, from 1"},
                "limit": {"type": "integer", "exclusiveMinimum": 0, "description": "How many lines to read"},
                "pages": {"type": "string", "description": "For PDFs: pages to read, like \"1-5\" or \"3\""},
            }),
            &["file_path"],
        )
    }

    fn access(&self, input: &Value, ctx: &ToolContext) -> Access {
        Access::Read(input_path(input, "file_path", ctx))
    }

    fn result_limit(&self) -> Option<usize> {
        None
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        let files = Arc::clone(&self.files);
        let blobs = self.blobs.clone();
        Box::pin(blocking(move || match read(&files, &blobs, input, &ctx) {
            Ok(output) | Err(output) => output,
        }))
    }
}

fn read(
    files: &FileStates,
    blobs: &Blobs,
    input: Value,
    ctx: &ToolContext,
) -> Result<ToolOutput, ToolOutput> {
    let input: Input = parse(input)?;
    let path = absolute(&input.file_path)?;
    let meta = std::fs::metadata(&path).map_err(|_| {
        ToolOutput::error(format!(
            "File does not exist: {}. Note: the working directory is {}.",
            path.display(),
            ctx.working_dir.display()
        ))
    })?;
    if meta.is_dir() {
        return Err(ToolOutput::error(format!(
            "{} is a folder, not a file. Use Glob or `ls` to list it.",
            path.display()
        )));
    }

    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" => image(blobs, &path, &extension),
        "pdf" => pdf(blobs, &path, input.pages.as_deref()),
        _ if input.pages.is_some() => Err(ToolOutput::error("`pages` only applies to PDFs.")),
        _ => input.text(files, ctx, &path, meta.len(), extension == "ipynb"),
    }
}

impl Input {
    /// A text file's lines in the requested range, numbered, or a notebook's cells. A read
    /// is recorded, as whole or partial, for Edit and Write's staleness checks.
    fn text(
        &self,
        files: &FileStates,
        ctx: &ToolContext,
        path: &Path,
        size: u64,
        notebook: bool,
    ) -> Result<ToolOutput, ToolOutput> {
        if self.limit == Some(0) {
            return Err(ToolOutput::error("`limit` must be at least 1."));
        }
        let ranged = self.offset.is_some_and(|o| o > 1) || self.limit.is_some();
        if !ranged && size > MAX_BYTES {
            return Err(ToolOutput::error(format!(
                "The file is {} KB, more than the {} KB a read can return at once. Use `offset` \
                 and `limit` to read part of it, or Grep to search it.",
                size / 1024,
                MAX_BYTES / 1024
            )));
        }

        let bytes = std::fs::read(path)
            .map_err(|e| ToolOutput::error(format!("Couldn't read {}: {e}", path.display())))?;
        if notebook {
            let text = cells(&bytes).ok_or_else(|| {
                ToolOutput::error("The notebook isn't valid JSON in the Jupyter format.")
            })?;
            files.saw(ctx.session, path, &bytes, true);
            return Ok(ToolOutput::text(text));
        }
        if bytes.iter().take(8192).any(|b| *b == 0) {
            return Err(ToolOutput::error(format!(
                "{} looks like a binary file, so it wasn't read as text.",
                path.display()
            )));
        }
        let text = String::from_utf8_lossy(&bytes);
        if text.is_empty() {
            files.saw(ctx.session, path, &bytes, true);
            return Ok(ToolOutput::text("The file exists but is empty."));
        }

        let lines: Vec<&str> = text
            .strip_suffix('\n')
            .unwrap_or(&text)
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let start = self.offset.map_or(0, |o| o.saturating_sub(1)) as usize;
        if start >= lines.len() {
            return Ok(ToolOutput::text(format!(
                "The file has {} lines, fewer than the offset {}.",
                lines.len(),
                self.offset.unwrap_or_default()
            )));
        }
        let end = self
            .limit
            .map_or(lines.len(), |l| (start + l as usize).min(lines.len()));
        let numbered = lines[start..end]
            .iter()
            .enumerate()
            .map(|(i, line)| format!("{}\t{line}", start + i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        let tokens = numbered.len() / 4;
        if tokens > MAX_TOKENS {
            return Err(ToolOutput::error(format!(
                "That's about {tokens} tokens, more than the {MAX_TOKENS} a read can return. Use \
                 `offset` and `limit` to read fewer lines."
            )));
        }

        files.saw(ctx.session, path, &bytes, start == 0 && end == lines.len());

        Ok(ToolOutput::text(numbered))
    }
}

/// A PDF as a document block: the whole file, or just the requested pages.
fn pdf(blobs: &Blobs, path: &Path, pages: Option<&str>) -> Result<ToolOutput, ToolOutput> {
    let bytes = std::fs::read(path)
        .map_err(|e| ToolOutput::error(format!("Couldn't read {}: {e}", path.display())))?;
    let mut doc = lopdf::Document::load_mem(&bytes)
        .map_err(|e| ToolOutput::error(format!("Couldn't open the PDF: {e}")))?;
    let count = doc.get_pages().len() as u32;
    let wanted = match pages {
        Some(spec) => page_list(spec, count)?,
        None if count > MAX_PDF_PAGES_WHOLE => {
            return Err(ToolOutput::error(format!(
                "The PDF has {count} pages; read at most {MAX_PDF_PAGES} at a time with `pages` \
                 (like \"1-{MAX_PDF_PAGES}\")."
            )));
        }
        None => (1..=count).collect(),
    };
    let data = if wanted.len() as u32 == count {
        bytes
    } else {
        let drop: Vec<u32> = (1..=count).filter(|p| !wanted.contains(p)).collect();
        doc.delete_pages(&drop);
        doc.prune_objects();
        let mut out = Vec::new();
        doc.save_to(&mut out)
            .map_err(|e| ToolOutput::error(format!("Couldn't cut out the pages: {e}")))?;
        out
    };
    let encoded = encoded_len(&data);
    if encoded > MAX_PDF_BASE64 {
        return Err(ToolOutput::error(format!(
            "Those pages are too large to send ({} MB encoded); read fewer pages at a time.",
            encoded / (1024 * 1024)
        )));
    }
    let attachment = blobs
        .put(&data, "application/pdf", None)
        .map_err(|e| ToolOutput::error(format!("Couldn't store the PDF: {e}")))?;

    Ok(ToolOutput {
        content: vec![Block::Document { attachment }],
        is_error: false,
    })
}

/// Pages from a spec like `3`, `1-5` or `1-3,7`, checked against the page count and the
/// per-read limit.
fn page_list(spec: &str, count: u32) -> Result<Vec<u32>, ToolOutput> {
    let bad = || {
        ToolOutput::error(format!(
            "`pages` should look like \"3\" or \"1-5\", not \"{spec}\"."
        ))
    };
    let mut pages = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (from, to) = match part.split_once('-') {
            Some((a, b)) => (a.trim().parse::<u32>(), b.trim().parse::<u32>()),
            None => (part.parse::<u32>(), part.parse::<u32>()),
        };
        let (Ok(from), Ok(to)) = (from, to) else {
            return Err(bad());
        };
        if from == 0 || from > to {
            return Err(bad());
        }
        if to > count {
            return Err(ToolOutput::error(format!(
                "The PDF has {count} pages, so page {to} doesn't exist."
            )));
        }
        pages.extend(from..=to);
    }
    pages.sort_unstable();
    pages.dedup();
    if pages.is_empty() {
        return Err(bad());
    }
    if pages.len() as u32 > MAX_PDF_PAGES {
        return Err(ToolOutput::error(format!(
            "That's {} pages; read at most {MAX_PDF_PAGES} at a time.",
            pages.len()
        )));
    }
    Ok(pages)
}

/// An image block, scaled down to fit the model's limits.
fn image(blobs: &Blobs, path: &Path, extension: &str) -> Result<ToolOutput, ToolOutput> {
    let bytes = std::fs::read(path)
        .map_err(|e| ToolOutput::error(format!("Couldn't read {}: {e}", path.display())))?;
    let media_type = match extension {
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => "image/jpeg",
    };
    let decoded = image::load_from_memory(&bytes)
        .map_err(|e| ToolOutput::error(format!("Couldn't decode the image: {e}")))?;
    let (bytes, media_type, dimensions) =
        if decoded.width() <= MAX_IMAGE_SIDE && decoded.height() <= MAX_IMAGE_SIDE {
            (bytes, media_type, (decoded.width(), decoded.height()))
        } else {
            let scaled = decoded.resize(
                MAX_IMAGE_SIDE,
                MAX_IMAGE_SIDE,
                image::imageops::FilterType::Lanczos3,
            );
            let mut out = Cursor::new(Vec::new());
            scaled
                .write_to(&mut out, image::ImageFormat::Png)
                .map_err(|e| ToolOutput::error(format!("Couldn't scale the image: {e}")))?;
            (
                out.into_inner(),
                "image/png",
                (scaled.width(), scaled.height()),
            )
        };
    let encoded = encoded_len(&bytes);
    if encoded > MAX_IMAGE_BASE64 {
        return Err(ToolOutput::error(format!(
            "The image is too large to send ({} MB encoded, the limit is 5 MB).",
            encoded / (1024 * 1024)
        )));
    }
    let attachment = blobs
        .put(&bytes, media_type, Some(dimensions))
        .map_err(|e| ToolOutput::error(format!("Couldn't store the image: {e}")))?;

    Ok(ToolOutput {
        content: vec![Block::Image { attachment }],
        is_error: false,
    })
}

/// The size of `bytes` once base64-encoded, which is what the API's limits count.
fn encoded_len(bytes: &[u8]) -> usize {
    bytes.len().div_ceil(3) * 4
}

/// A notebook's cells as text: each cell's type and source, then its text outputs.
fn cells(bytes: &[u8]) -> Option<String> {
    let doc: Value = serde_json::from_slice(bytes).ok()?;
    let text_of = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    };
    let mut out = Vec::new();
    for (i, cell) in doc["cells"].as_array()?.iter().enumerate() {
        let kind = cell["cell_type"].as_str().unwrap_or("code");
        let mut text = format!("<cell {} {kind}>\n{}", i + 1, text_of(&cell["source"]));
        for output in cell["outputs"].as_array().into_iter().flatten() {
            let shown = match output["output_type"].as_str() {
                Some("stream") => text_of(&output["text"]),
                Some("execute_result" | "display_data") => text_of(&output["data"]["text/plain"]),
                Some("error") => format!(
                    "{}: {}",
                    output["ename"].as_str().unwrap_or_default(),
                    output["evalue"].as_str().unwrap_or_default()
                ),
                _ => String::new(),
            };
            if !shown.is_empty() {
                text.push_str(&format!("\n<output>\n{shown}\n</output>"));
            }
        }
        text.push_str("\n</cell>");
        out.push(text);
    }
    Some(out.join("\n\n"))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use uuid::Uuid;

    pub(crate) fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            session: Uuid::nil(),
            call: "call-1".into(),
            working_dir: dir.to_path_buf(),
            pause: tokio::sync::watch::channel(false).1,
        }
    }

    pub(crate) fn text(output: &ToolOutput) -> String {
        match &output.content[0] {
            Block::Text { text, .. } => text.clone(),
            other => format!("{other:?}"),
        }
    }

    fn run(files: &FileStates, dir: &Path, input: Value) -> ToolOutput {
        match read(files, &blobs(dir), input, &ctx(dir)) {
            Ok(o) | Err(o) => o,
        }
    }

    fn blobs(dir: &Path) -> Blobs {
        Blobs::new(dir.join("blobs"))
    }

    /// The stored bytes of a block's attachment.
    fn stored(dir: &Path, attachment: &hame_proto::conversation::Attachment) -> Vec<u8> {
        blobs(dir).get(&attachment.hash).unwrap().unwrap()
    }

    #[test]
    fn numbered_lines_and_ranges() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "one\r\ntwo\nthree\n").unwrap();
        let files = FileStates::default();
        let p = path.display().to_string();
        let out = run(&files, dir.path(), json!({"file_path": p}));
        assert_eq!(text(&out), "1\tone\n2\ttwo\n3\tthree");
        let out = run(
            &files,
            dir.path(),
            json!({"file_path": p, "offset": 2, "limit": 1}),
        );
        assert_eq!(text(&out), "2\ttwo");
        let out = run(&files, dir.path(), json!({"file_path": p, "offset": 9}));
        assert_eq!(text(&out), "The file has 3 lines, fewer than the offset 9.");
        assert!(!out.is_error);
    }

    #[test]
    fn problems_are_explained() {
        let dir = tempfile::tempdir().unwrap();
        let files = FileStates::default();
        let missing = run(
            &files,
            dir.path(),
            json!({"file_path": dir.path().join("nope").display().to_string()}),
        );
        assert!(missing.is_error && text(&missing).starts_with("File does not exist"));
        let relative = run(&files, dir.path(), json!({"file_path": "src/main.rs"}));
        assert!(relative.is_error && text(&relative).contains("absolute"));
        let folder = run(
            &files,
            dir.path(),
            json!({"file_path": dir.path().display().to_string()}),
        );
        assert!(folder.is_error && text(&folder).contains("is a folder"));
        let big = dir.path().join("big.txt");
        std::fs::write(&big, "x\n".repeat(200_000)).unwrap();
        let out = run(
            &files,
            dir.path(),
            json!({"file_path": big.display().to_string()}),
        );
        assert!(out.is_error && text(&out).contains("offset"));
        let part = run(
            &files,
            dir.path(),
            json!({"file_path": big.display().to_string(), "limit": 2}),
        );
        assert_eq!(text(&part), "1\tx\n2\tx");
        let bin = dir.path().join("x.bin");
        std::fs::write(&bin, [0u8, 1, 2]).unwrap();
        assert!(
            run(
                &files,
                dir.path(),
                json!({"file_path": bin.display().to_string()})
            )
            .is_error
        );
        let empty = dir.path().join("empty");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(
            text(&run(
                &files,
                dir.path(),
                json!({"file_path": empty.display().to_string()})
            )),
            "The file exists but is empty."
        );
    }

    #[test]
    fn reads_are_recorded_whole_or_partial() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, "one\ntwo\n").unwrap();
        let files = FileStates::default();
        let p = path.display().to_string();
        run(&files, dir.path(), json!({"file_path": p, "limit": 1}));
        assert_eq!(
            files.status(Uuid::nil(), &path, b"one\ntwo\n"),
            super::super::files::Status::Unchanged { whole: false }
        );
        run(&files, dir.path(), json!({"file_path": p}));
        assert_eq!(
            files.status(Uuid::nil(), &path, b"one\ntwo\n"),
            super::super::files::Status::Unchanged { whole: true }
        );
    }

    #[test]
    fn images_are_scaled_to_fit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wide.png");
        image::RgbImage::new(4000, 1000).save(&path).unwrap();
        let out = run(
            &FileStates::default(),
            dir.path(),
            json!({"file_path": path.display().to_string()}),
        );
        let Block::Image { attachment } = &out.content[0] else {
            panic!("{out:?}");
        };
        assert_eq!(attachment.media_type, "image/png");
        assert_eq!(attachment.dimensions, Some((2000, 500)));
        let scaled = image::load_from_memory(&stored(dir.path(), attachment)).unwrap();
        assert_eq!((scaled.width(), scaled.height()), (2000, 500));
    }

    /// A PDF with `pages` blank pages.
    fn make_pdf(path: &Path, pages: usize) {
        use lopdf::{Document, Object, dictionary};
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let kids: Vec<Object> = (0..pages)
            .map(|_| {
                doc.add_object(dictionary! {"Type" => "Page", "Parent" => pages_id})
                    .into()
            })
            .collect();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages",
                "Kids" => kids,
                "Count" => pages as i64,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            }),
        );
        let catalog = doc.add_object(dictionary! {"Type" => "Catalog", "Pages" => pages_id});
        doc.trailer.set("Root", catalog);
        doc.save(path).unwrap();
    }

    fn pdf_pages(dir: &Path, out: &ToolOutput) -> usize {
        let Block::Document { attachment } = &out.content[0] else {
            panic!("{}", text(out));
        };
        assert_eq!(attachment.media_type, "application/pdf");
        lopdf::Document::load_mem(&stored(dir, attachment))
            .unwrap()
            .get_pages()
            .len()
    }

    #[test]
    fn pdfs_are_sent_whole_or_by_pages() {
        let dir = tempfile::tempdir().unwrap();
        let files = FileStates::default();
        let small = dir.path().join("small.pdf");
        make_pdf(&small, 3);
        let p = small.display().to_string();
        assert_eq!(
            pdf_pages(
                dir.path(),
                &run(&files, dir.path(), json!({"file_path": p}))
            ),
            3
        );

        let big = dir.path().join("big.pdf");
        make_pdf(&big, 30);
        let b = big.display().to_string();
        let whole = run(&files, dir.path(), json!({"file_path": b}));
        assert!(whole.is_error && text(&whole).contains("`pages`"));
        let some = run(
            &files,
            dir.path(),
            json!({"file_path": b, "pages": "2-4,9"}),
        );
        assert_eq!(pdf_pages(dir.path(), &some), 4);
        for (spec, says) in [
            ("1-25", "at most 20"),
            ("31", "doesn't exist"),
            ("5-2", "should look like"),
            ("x", "should look like"),
        ] {
            let out = run(&files, dir.path(), json!({"file_path": b, "pages": spec}));
            assert!(
                out.is_error && text(&out).contains(says),
                "{spec}: {}",
                text(&out)
            );
        }
        let txt = dir.path().join("a.txt");
        std::fs::write(&txt, "x").unwrap();
        let out = run(
            &files,
            dir.path(),
            json!({"file_path": txt.display().to_string(), "pages": "1"}),
        );
        assert!(out.is_error);
    }

    #[test]
    fn notebooks_show_cells_and_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("n.ipynb");
        let nb = json!({"cells": [
            {"cell_type": "markdown", "source": ["# Title"]},
            {"cell_type": "code", "source": "print(1)", "outputs": [{"output_type": "stream", "text": ["1\n"]}]},
        ]});
        std::fs::write(&path, nb.to_string()).unwrap();
        let out = run(
            &FileStates::default(),
            dir.path(),
            json!({"file_path": path.display().to_string()}),
        );
        assert_eq!(
            text(&out),
            "<cell 1 markdown>\n# Title\n</cell>\n\n<cell 2 code>\nprint(1)\n<output>\n1\n\n</output>\n</cell>"
        );
    }
}
