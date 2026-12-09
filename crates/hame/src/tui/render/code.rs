//! Syntax highlighting with bat's syntaxes (through two-face) and its `ansi` theme, which uses
//! the terminal's own palette, so code reads in light and dark terminals alike.

use std::sync::OnceLock;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme};
use syntect::parsing::{SyntaxReference, SyntaxSet};
use two_face::theme::EmbeddedThemeName;

/// Loaded on first use: building them takes tens of milliseconds.
fn assets() -> &'static (SyntaxSet, Theme) {
    static ASSETS: OnceLock<(SyntaxSet, Theme)> = OnceLock::new();
    ASSETS.get_or_init(|| {
        let theme = two_face::theme::extra()
            .get(EmbeddedThemeName::Ansi)
            .clone();
        (two_face::syntax::extra_newlines(), theme)
    })
}

/// The syntax for a code block's language tag or a file's extension.
fn syntax(token: &str) -> Option<&'static SyntaxReference> {
    let (syntaxes, _) = assets();
    syntaxes
        .find_syntax_by_token(token)
        .or_else(|| syntaxes.find_syntax_by_extension(token))
}

/// `code`'s lines, highlighted as `token` (a language name or file extension) when it's
/// known, plain otherwise.
pub fn highlight(code: &str, token: Option<&str>) -> Vec<Line<'static>> {
    let plain = || code.lines().map(|l| Line::raw(l.to_string())).collect();
    let Some(syntax) = token.and_then(syntax) else {
        return plain();
    };
    let (syntaxes, theme) = assets();
    let mut highlighter = HighlightLines::new(syntax, theme);

    let mut lines = Vec::new();
    for line in syntect::util::LinesWithEndings::from(code) {
        let Ok(ranges) = highlighter.highlight_line(line, syntaxes) else {
            return plain();
        };
        let spans = ranges
            .into_iter()
            .map(|(style, text)| {
                let text = text.trim_end_matches(['\n', '\r']).to_string();
                Span::styled(text, convert(style))
            })
            .collect::<Vec<_>>();
        lines.push(Line::from(spans));
    }

    lines
}

/// A syntect style in terminal terms. The `ansi` theme stores a palette index in the red byte
/// with alpha 0, and "the terminal's default" as alpha 1.
fn convert(style: syntect::highlighting::Style) -> Style {
    let fg = style.foreground;
    let color = match fg.a {
        0 => Some(Color::Indexed(fg.r)),
        1 => None,
        _ => Some(Color::Rgb(fg.r, fg.g, fg.b)),
    };
    let mut out = Style::new();
    if let Some(color) = color {
        out = out.fg(color);
    }
    if style.font_style.contains(FontStyle::BOLD) {
        out = out.add_modifier(Modifier::BOLD);
    }
    if style.font_style.contains(FontStyle::ITALIC) {
        out = out.add_modifier(Modifier::ITALIC);
    }

    out
}
