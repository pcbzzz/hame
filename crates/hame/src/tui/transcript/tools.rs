//! How each tool's calls are drawn. A tool gets one renderer, found by its name; tools
//! without their own use the generic one.

use ratatui::text::Line;
use serde_json::Value;

use super::result_lines;
use crate::tui::model::ToolCall;
use crate::tui::render::{diff::diff, theme, truncate};

/// Most lines of a command's or search's output shown before Ctrl+O.
const OUTPUT_LINES: usize = 5;
/// Most lines of a diff or written file shown before Ctrl+O.
const CHANGE_LINES: usize = 12;

/// Reads and searches that run back to back fold into one line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    Read,
    Search,
}

pub trait ToolRenderer: Sync {
    /// What the call is about, after the tool's name: a command, a path, a pattern.
    fn subject(&self, input: &Value) -> String;

    /// The lines under the call once its result is in.
    fn body(&self, call: &ToolCall, expanded: bool) -> Vec<Line<'static>> {
        output(call, expanded, OUTPUT_LINES)
    }

    fn group(&self) -> Option<Group> {
        None
    }
}

/// The renderer for a tool.
pub fn renderer(name: &str) -> &'static dyn ToolRenderer {
    match name {
        "Bash" | "PowerShell" => &Command,
        "Read" => &Read,
        "Edit" => &Edit,
        "Write" => &Write,
        "Glob" | "Grep" => &Search,
        "TaskCreate" | "TaskUpdate" | "TaskGet" | "TaskList" | "TaskStop" => &TaskTool,
        "AskUserQuestion" => &Question,
        _ => &Generic,
    }
}

/// A string field of a call's input.
fn field<'a>(input: &'a Value, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// The first line of `text`, marked when there's more.
fn first_line(text: &str) -> String {
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    match lines.next() {
        Some(_) => format!("{first} …"),
        None => first.to_string(),
    }
}

/// The result's text, capped at `max` lines unless expanded.
fn output(call: &ToolCall, expanded: bool, max: usize) -> Vec<Line<'static>> {
    let Some(result) = &call.result else {
        return Vec::new();
    };
    let style = if result.is_error {
        theme::ERROR
    } else {
        theme::DIM
    };
    let lines = result
        .text
        .lines()
        .map(|l| Line::styled(l.to_string(), style))
        .collect();

    match expanded {
        true => lines,
        false => truncate(lines, max),
    }
}

/// A failed call's error, or `ok` for a successful one.
fn or_error(
    call: &ToolCall,
    expanded: bool,
    ok: impl FnOnce() -> Vec<Line<'static>>,
) -> Vec<Line<'static>> {
    match &call.result {
        Some(result) if result.is_error => output(call, expanded, OUTPUT_LINES),
        Some(_) => ok(),
        None => Vec::new(),
    }
}

struct Command;

impl ToolRenderer for Command {
    fn subject(&self, input: &Value) -> String {
        first_line(field(input, "command"))
    }
}

struct Read;

impl ToolRenderer for Read {
    fn subject(&self, input: &Value) -> String {
        field(input, "file_path").to_string()
    }

    fn body(&self, call: &ToolCall, expanded: bool) -> Vec<Line<'static>> {
        if expanded {
            return output(call, expanded, OUTPUT_LINES);
        }
        or_error(call, expanded, || {
            let lines = call.result.as_ref().map_or(0, |r| r.text.lines().count());
            vec![Line::styled(format!("Read {lines} lines"), theme::DIM)]
        })
    }

    fn group(&self) -> Option<Group> {
        Some(Group::Read)
    }
}

struct Edit;

impl ToolRenderer for Edit {
    fn subject(&self, input: &Value) -> String {
        field(input, "file_path").to_string()
    }

    fn body(&self, call: &ToolCall, expanded: bool) -> Vec<Line<'static>> {
        or_error(call, expanded, || {
            let lines = diff(
                field(&call.input, "old_string"),
                field(&call.input, "new_string"),
            );
            match expanded {
                true => lines,
                false => truncate(lines, CHANGE_LINES),
            }
        })
    }
}

struct Write;

impl ToolRenderer for Write {
    fn subject(&self, input: &Value) -> String {
        field(input, "file_path").to_string()
    }

    fn body(&self, call: &ToolCall, expanded: bool) -> Vec<Line<'static>> {
        or_error(call, expanded, || {
            let lines = diff("", field(&call.input, "content"));
            match expanded {
                true => lines,
                false => truncate(lines, CHANGE_LINES),
            }
        })
    }
}

struct Search;

impl ToolRenderer for Search {
    fn subject(&self, input: &Value) -> String {
        let pattern = field(input, "pattern");
        match field(input, "path") {
            "" => pattern.to_string(),
            path => format!("{pattern} in {path}"),
        }
    }

    fn group(&self) -> Option<Group> {
        Some(Group::Search)
    }
}

/// The task list shows tasks itself, so its tools show only failures.
struct TaskTool;

impl ToolRenderer for TaskTool {
    fn subject(&self, input: &Value) -> String {
        ["subject", "taskId"]
            .iter()
            .map(|key| field(input, key))
            .find(|value| !value.is_empty())
            .unwrap_or_default()
            .to_string()
    }

    fn body(&self, call: &ToolCall, expanded: bool) -> Vec<Line<'static>> {
        or_error(call, expanded, Vec::new)
    }
}

struct Question;

impl ToolRenderer for Question {
    fn subject(&self, input: &Value) -> String {
        input
            .pointer("/questions/0/question")
            .and_then(Value::as_str)
            .map(first_line)
            .unwrap_or_default()
    }
}

struct Generic;

impl ToolRenderer for Generic {
    fn subject(&self, input: &Value) -> String {
        let text = input.to_string();
        match text.chars().count() > 80 {
            true => format!("{}…", text.chars().take(80).collect::<String>()),
            false => text,
        }
    }
}

/// The line for a run of grouped calls, e.g. "Read 3 files, searched 2 patterns".
pub fn group_line(groups: &[Group]) -> String {
    let count = |group| groups.iter().filter(|g| **g == group).count();
    let plural = |n: usize, one: &str, many: &str| match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    };
    let mut parts = Vec::new();
    match count(Group::Read) {
        0 => {}
        n => parts.push(format!("Read {}", plural(n, "file", "files"))),
    }
    match count(Group::Search) {
        0 => {}
        n if parts.is_empty() => {
            parts.push(format!("Searched {}", plural(n, "pattern", "patterns")))
        }
        n => parts.push(format!("searched {}", plural(n, "pattern", "patterns"))),
    }

    parts.join(", ")
}

/// Lines under a call's title, indented with the result marker.
pub fn body_lines(call: &ToolCall, expanded: bool) -> Vec<Line<'static>> {
    result_lines(renderer(&call.name).body(call, expanded))
}
