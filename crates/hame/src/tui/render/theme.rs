//! The named styles everything is drawn with.

use ratatui::style::{Color, Modifier, Style};

pub const USER: Style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
pub const TOOL: Style = Style::new().fg(Color::Yellow);
pub const ERROR: Style = Style::new().fg(Color::Red);
pub const WARNING: Style = Style::new().fg(Color::Yellow);
pub const DIM: Style = Style::new().add_modifier(Modifier::DIM);
pub const REASONING: Style = Style::new().add_modifier(Modifier::DIM.union(Modifier::ITALIC));
pub const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);
pub const ACTIVE: Style = Style::new().fg(Color::Blue).add_modifier(Modifier::BOLD);
pub const DONE: Style = Style::new().add_modifier(Modifier::DIM.union(Modifier::CROSSED_OUT));
pub const HEADER: Style = Style::new().add_modifier(Modifier::REVERSED);
