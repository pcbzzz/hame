//! Markdown as terminal lines: headings, emphasis, inline code, highlighted code blocks,
//! lists, quotes and links.

use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

use super::code::highlight;
use super::theme;

const INLINE_CODE: Style = Style::new().fg(Color::Cyan);
const LINK: Style = Style::new()
    .fg(Color::Blue)
    .add_modifier(Modifier::UNDERLINED);

/// Builds lines from parser events.
#[derive(Default)]
struct Writer {
    lines: Vec<Line<'static>>,
    line: Vec<Span<'static>>,
    /// Styles in force, innermost last.
    styles: Vec<Style>,
    /// Open lists: the next number of an ordered one, `None` for bullets.
    lists: Vec<Option<u64>>,
    quote: usize,
    /// Inside a code block: its language and text so far.
    code: Option<(Option<String>, String)>,
    link: Option<String>,
}

impl Writer {
    fn style(&self) -> Style {
        self.styles
            .iter()
            .fold(Style::new(), |style, inner| style.patch(*inner))
    }

    fn text(&mut self, text: &str) {
        let style = self.style();
        for (i, part) in text.split('\n').enumerate() {
            if i > 0 {
                self.flush();
            }
            if !part.is_empty() {
                self.line.push(Span::styled(part.to_string(), style));
            }
        }
    }

    /// Ends the current line, if it has anything.
    fn flush(&mut self) {
        if self.line.is_empty() {
            return;
        }
        let mut spans = Vec::new();
        if self.quote > 0 {
            spans.push(Span::styled("│ ".repeat(self.quote), theme::DIM));
        }
        spans.append(&mut self.line);
        self.lines.push(Line::from(spans));
    }

    /// A blank line between blocks, never two in a row or one at the start.
    fn gap(&mut self) {
        self.flush();
        if self.lines.last().is_some_and(|l| l.width() > 0) {
            self.lines.push(Line::raw(""));
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph => {}
            Tag::Heading { level, .. } => {
                self.gap();
                let style = match level {
                    HeadingLevel::H1 => theme::BOLD.add_modifier(Modifier::UNDERLINED),
                    _ => theme::BOLD,
                };
                self.styles.push(style);
            }
            Tag::BlockQuote(_) => {
                self.gap();
                self.quote += 1;
            }
            Tag::CodeBlock(kind) => {
                self.gap();
                let lang = match kind {
                    CodeBlockKind::Fenced(lang) => {
                        lang.split_whitespace().next().map(str::to_string)
                    }
                    CodeBlockKind::Indented => None,
                };
                self.code = Some((lang, String::new()));
            }
            Tag::List(start) => {
                if self.lists.is_empty() {
                    self.gap();
                } else {
                    self.flush();
                }
                self.lists.push(start);
            }
            Tag::Item => {
                self.flush();
                let depth = self.lists.len().saturating_sub(1);
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        *n += 1;
                        format!("{}. ", *n - 1)
                    }
                    _ => "• ".to_string(),
                };
                self.line
                    .push(Span::raw(format!("{}{marker}", "  ".repeat(depth))));
            }
            Tag::Emphasis => self
                .styles
                .push(Style::new().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.styles.push(theme::BOLD),
            Tag::Strikethrough => self
                .styles
                .push(Style::new().add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } => {
                self.styles.push(LINK);
                self.link = Some(dest_url.to_string());
            }
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => self.gap(),
            TagEnd::Heading(_) => {
                self.styles.pop();
                self.gap();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quote = self.quote.saturating_sub(1);
                self.gap();
            }
            TagEnd::CodeBlock => {
                if let Some((lang, code)) = self.code.take() {
                    self.lines.extend(highlight(&code, lang.as_deref()));
                }
                self.gap();
            }
            TagEnd::List(_) => {
                self.lists.pop();
                match self.lists.is_empty() {
                    true => self.gap(),
                    false => self.flush(),
                }
            }
            TagEnd::Item => self.flush(),
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link => {
                self.styles.pop();
                if let Some(url) = self.link.take() {
                    self.line
                        .push(Span::styled(format!(" ({url})"), theme::DIM));
                }
            }
            _ => {}
        }
    }
}

/// `text` rendered as markdown.
pub fn markdown(text: &str) -> Vec<Line<'static>> {
    let mut writer = Writer::default();
    let options = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;

    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(tag) => writer.start(tag),
            Event::End(tag) => writer.end(tag),
            Event::Text(text) => match &mut writer.code {
                Some((_, code)) => code.push_str(&text),
                None => writer.text(&text),
            },
            Event::Code(code) => writer
                .line
                .push(Span::styled(code.to_string(), INLINE_CODE)),
            Event::SoftBreak => writer.text(" "),
            Event::HardBreak => writer.flush(),
            Event::Rule => {
                writer.gap();
                writer.lines.push(Line::styled("───", theme::DIM));
                writer.gap();
            }
            Event::TaskListMarker(done) => {
                writer.line.push(Span::raw(if done { "☒ " } else { "☐ " }));
            }
            Event::Html(html) | Event::InlineHtml(html) => writer.text(&html),
            _ => {}
        }
    }
    writer.flush();
    while writer.lines.last().is_some_and(|l| l.width() == 0) {
        writer.lines.pop();
    }

    writer.lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Line]) -> Vec<String> {
        lines.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn list_items_keep_their_numbers_and_nesting() {
        let lines = markdown("1. one\n2. two\n   - inner\n3. three");

        assert_eq!(text(&lines), ["1. one", "2. two", "  • inner", "3. three"]);
    }

    #[test]
    fn a_code_block_keeps_its_lines_and_blank_lines() {
        let lines = markdown("Run:\n\n```rust\nfn main() {\n\n}\n```\nDone.");

        assert_eq!(
            text(&lines),
            ["Run:", "", "fn main() {", "", "}", "", "Done."]
        );
    }
}
