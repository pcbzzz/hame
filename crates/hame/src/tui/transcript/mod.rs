//! The transcript pane: the session's entries as cells, and what's streaming, scrolled from
//! the bottom. Each entry's lines are built once and reused until the entry changes.

mod tools;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use hame_proto::control::session::{LiveKind, Seq, ShellEnd};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Widget, Wrap};

use super::model::{Entry, Model, ShellRun, ToolCall};
use super::render::markdown::markdown;
use super::render::{Renderable, theme, truncate};
use tools::{Group, body_lines, group_line, renderer};

/// Most lines of a `!` command's output shown before Ctrl+O.
const SHELL_LINES: usize = 5;

/// An entry's lines, with the entry they were built from.
struct Built {
    entry: Entry,
    lines: Rc<Vec<Line<'static>>>,
}

/// Where the reader is in the transcript, and the lines built for its entries.
pub struct Transcript {
    /// Rows scrolled up from the bottom; 0 follows new output.
    scroll: usize,
    /// As of the last render: the page height, the most `scroll` can be, and whether the
    /// top is shown.
    page: Cell<usize>,
    bottom: Cell<usize>,
    at_top: Cell<bool>,
    cells: RefCell<HashMap<Seq, Built>>,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            scroll: 0,
            page: Cell::new(10),
            bottom: Cell::new(usize::MAX),
            at_top: Cell::new(false),
            cells: RefCell::default(),
        }
    }
}

impl Transcript {
    /// Scrolls by `pages`, up for negative.
    pub fn scroll(&mut self, pages: isize) {
        let rows = self.page.get().saturating_mul(pages.unsigned_abs());
        self.scroll = match pages < 0 {
            true => self.scroll.saturating_add(rows).min(self.bottom.get()),
            false => self.scroll.saturating_sub(rows),
        };
    }

    /// Scrolls by `rows`, up for negative, as the mouse wheel does.
    pub fn scroll_rows(&mut self, rows: isize) {
        self.scroll = match rows < 0 {
            true => self
                .scroll
                .saturating_add(rows.unsigned_abs())
                .min(self.bottom.get()),
            false => self.scroll.saturating_sub(rows.unsigned_abs()),
        };
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll = 0;
    }

    /// Whether the oldest loaded entry is on screen, so the page before it is wanted.
    pub fn at_top(&self) -> bool {
        self.at_top.get()
    }

    pub fn view<'a>(&'a self, model: &'a Model) -> TranscriptView<'a> {
        TranscriptView {
            transcript: self,
            model,
        }
    }

    /// An entry's lines, built if it's new or changed.
    fn cell(&self, seq: Seq, entry: &Entry) -> Rc<Vec<Line<'static>>> {
        let mut cells = self.cells.borrow_mut();
        if let Some(built) = cells.get(&seq)
            && built.entry == *entry
        {
            return Rc::clone(&built.lines);
        }
        let lines = Rc::new(entry_lines(entry, false));
        let built = Built {
            entry: entry.clone(),
            lines: Rc::clone(&lines),
        };
        cells.insert(seq, built);

        lines
    }

    /// Every entry in full, for the expanded view.
    pub fn expanded(model: &Model) -> Vec<Line<'static>> {
        model
            .entries
            .values()
            .flat_map(|entry| entry_lines(entry, true))
            .collect()
    }
}

/// A call as one line, `Bash cargo test`, for the activity line.
pub fn call_line(call: &ToolCall) -> String {
    format!(
        "{} {}",
        call.name,
        renderer(&call.name).subject(&call.input)
    )
}

pub struct TranscriptView<'a> {
    transcript: &'a Transcript,
    model: &'a Model,
}

impl TranscriptView<'_> {
    /// Writes out a run of grouped calls: one call as itself, several as one line.
    fn fold(&self, run: &mut Vec<(Seq, &Entry, Group)>, lines: &mut Vec<Line<'static>>) {
        match run.as_slice() {
            [] => {}
            [(seq, entry, _)] => lines.extend(self.transcript.cell(*seq, entry).iter().cloned()),
            calls => {
                let groups: Vec<Group> = calls.iter().map(|(_, _, group)| *group).collect();
                lines.push(Line::from(vec![
                    Span::styled("● ", theme::TOOL),
                    Span::raw(group_line(&groups)),
                ]));
                lines.push(Line::raw(""));
            }
        }
        run.clear();
    }

    fn lines(&self) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        if self.model.more {
            lines.push(Line::styled("  ↑ PageUp for earlier messages", theme::DIM));
        }

        // Reads and searches in a row fold into one line.
        let mut run: Vec<(Seq, &Entry, Group)> = Vec::new();
        for (seq, entry) in &self.model.entries {
            let group = match entry {
                Entry::Tool(call) if call.result.as_ref().is_some_and(|r| !r.is_error) => {
                    renderer(&call.name).group()
                }
                _ => None,
            };
            if let Some(group) = group {
                run.push((*seq, entry, group));
                continue;
            }
            self.fold(&mut run, &mut lines);
            lines.extend(self.transcript.cell(*seq, entry).iter().cloned());
        }
        self.fold(&mut run, &mut lines);

        for block in self.model.live.values() {
            if let Some(tool) = &block.tool {
                lines.push(Line::styled(format!("● {}…", tool.name), theme::TOOL));
                continue;
            }
            // Text commits at newlines, so markdown doesn't reflow mid-word.
            let done = block.text.rfind('\n').map_or("", |end| &block.text[..end]);
            match block.kind {
                LiveKind::Text => lines.extend(markdown(done)),
                LiveKind::Reasoning => lines.push(reasoning_line(done)),
                LiveKind::ToolInput => {}
            }
        }

        lines
    }
}

impl Renderable for TranscriptView<'_> {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        let paragraph = Paragraph::new(self.lines()).wrap(Wrap { trim: false });
        let total = paragraph.line_count(area.width);
        let height = area.height as usize;
        let bottom = total.saturating_sub(height);
        let scroll = self.transcript.scroll.min(bottom);

        self.transcript.page.set(height.saturating_sub(2).max(1));
        self.transcript.bottom.set(bottom);
        self.transcript.at_top.set(scroll == bottom);
        paragraph
            .scroll(((bottom - scroll) as u16, 0))
            .render(area, buf);
    }

    fn height(&self, _width: u16) -> u16 {
        0
    }
}

/// An entry's lines, ending with a blank line.
fn entry_lines(entry: &Entry, expanded: bool) -> Vec<Line<'static>> {
    let mut lines = match entry {
        Entry::User { text, images } => {
            let mut lines = prefixed(text, "› ", theme::USER);
            if *images > 0 {
                let images = match images {
                    1 => "[1 image]".to_string(),
                    n => format!("[{n} images]"),
                };
                lines.push(Line::styled(format!("  {images}"), theme::DIM));
            }
            lines
        }
        Entry::Notice(text) => prefixed(text, "· ", theme::DIM),
        Entry::Assistant(text) => markdown(text),
        Entry::Reasoning(text) => match expanded {
            true => prefixed(text, "∴ ", theme::REASONING),
            false => vec![reasoning_line(text)],
        },
        Entry::Tool(call) => tool_lines(call, expanded),
        Entry::Shell(run) => shell_lines(run, expanded),
        Entry::Failed(message) => prefixed(message, "✗ ", theme::ERROR),
        Entry::Blocked(block) => {
            let text = format!(
                "Auto mode blocked {} `{}`: {}\n/approve to run it",
                block.tool, block.detail, block.reason
            );
            prefixed(&text, "⊘ ", theme::WARNING)
        }
    };
    lines.push(Line::raw(""));

    lines
}

/// Reasoning collapsed to its first line.
fn reasoning_line(text: &str) -> Line<'static> {
    let first = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or_default();
    Line::styled(format!("∴ {first}"), theme::REASONING)
}

fn tool_lines(call: &ToolCall, expanded: bool) -> Vec<Line<'static>> {
    let subject = renderer(&call.name).subject(&call.input);
    let mark = match &call.result {
        None => Span::styled("○ ", theme::DIM),
        Some(result) if result.is_error => Span::styled("● ", theme::ERROR),
        Some(_) => Span::styled("● ", theme::TOOL),
    };
    let mut lines = vec![Line::from(vec![
        mark,
        Span::styled(call.name.clone(), theme::BOLD),
        Span::raw(format!(" {subject}")),
    ])];
    lines.extend(body_lines(call, expanded));

    lines
}

fn shell_lines(run: &ShellRun, expanded: bool) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(vec![
        Span::styled("! ", theme::USER),
        Span::raw(run.command.clone()),
    ])];
    let Some(ended) = &run.ended else {
        return lines;
    };

    let mut output: Vec<Line> = ended
        .output
        .lines()
        .map(|l| Line::styled(l.to_string(), theme::DIM))
        .collect();
    if !expanded {
        output = truncate(output, SHELL_LINES);
    }
    if ended.lines_left > 0 {
        output.push(Line::styled(
            format!("… {} more lines not kept", ended.lines_left),
            theme::DIM,
        ));
    }
    let end = match &ended.end {
        ShellEnd::Exited { code: Some(0), .. } => None,
        ShellEnd::Exited {
            code: Some(code), ..
        } => Some(format!("exit {code}")),
        ShellEnd::Exited {
            signal: Some(signal),
            ..
        } => Some(format!("killed by signal {signal}")),
        ShellEnd::Exited { .. } => None,
        ShellEnd::Interrupted => Some("interrupted".into()),
        ShellEnd::TimedOut => Some("stopped at the time limit".into()),
        ShellEnd::Lost => Some("lost when the process supervisor stopped".into()),
        ShellEnd::Failed { message } => Some(format!("couldn't start: {message}")),
    };
    if let Some(end) = end {
        output.push(Line::styled(end, theme::ERROR));
    }
    lines.extend(result_lines(output));

    lines
}

/// Lines under a call or command, the first after the result marker.
fn result_lines(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .enumerate()
        .map(|(i, line)| {
            let lead = if i == 0 { "  ⎿ " } else { "    " };
            let mut spans = vec![Span::styled(lead, theme::DIM)];
            spans.extend(line.spans);
            Line::from(spans).style(line.style)
        })
        .collect()
}

/// `text`'s lines, the first after `lead` and the rest indented to match.
fn prefixed(text: &str, lead: &'static str, style: ratatui::style::Style) -> Vec<Line<'static>> {
    text.lines()
        .enumerate()
        .map(|(i, line)| {
            let lead = if i == 0 { lead } else { "  " };
            Line::from(vec![
                Span::styled(lead, style),
                Span::styled(line.to_string(), style),
            ])
        })
        .collect()
}
