//! Anything drawn, and the containers that compose them into a screen.

pub mod code;
pub mod diff;
pub mod markdown;
pub mod theme;

use ratatui::buffer::Buffer;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Paragraph, Widget, Wrap};

/// Something drawn into an area. A screen is a composition of these, not layout code.
pub trait Renderable {
    fn render(&self, area: Rect, buf: &mut Buffer);

    /// Rows it takes at `width`.
    fn height(&self, width: u16) -> u16;

    /// Where the terminal cursor goes when this is drawn at `area`, if it has one.
    fn cursor(&self, _area: Rect) -> Option<Position> {
        None
    }
}

/// Wrapped lines of text.
pub struct Lines<'a>(pub Vec<Line<'a>>);

impl Lines<'_> {
    fn paragraph(&self) -> Paragraph<'_> {
        Paragraph::new(self.0.clone()).wrap(Wrap { trim: false })
    }
}

impl Renderable for Lines<'_> {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        self.paragraph().render(area, buf);
    }

    fn height(&self, width: u16) -> u16 {
        match self.0.is_empty() {
            true => 0,
            false => self.paragraph().line_count(width) as u16,
        }
    }
}

/// Children stacked top to bottom, each at its own height except the one that fills what's
/// left.
#[derive(Default)]
pub struct Column<'a> {
    children: Vec<(Box<dyn Renderable + 'a>, bool)>,
}

impl<'a> Column<'a> {
    pub fn push(mut self, child: impl Renderable + 'a) -> Self {
        self.children.push((Box::new(child), false));
        self
    }

    /// Adds the child that takes the rows the others leave.
    pub fn fill(mut self, child: impl Renderable + 'a) -> Self {
        self.children.push((Box::new(child), true));
        self
    }

    /// Each child's area within `area`.
    fn areas(&self, area: Rect) -> Vec<Rect> {
        let heights: Vec<u16> = self
            .children
            .iter()
            .map(|(child, fill)| if *fill { 0 } else { child.height(area.width) })
            .collect();
        let fixed: u16 = heights.iter().sum();
        let spare = area.height.saturating_sub(fixed);

        let mut y = area.y;
        self.children
            .iter()
            .zip(heights)
            .map(|((_, fill), height)| {
                let height = if *fill { spare } else { height };
                let height = height.min(area.bottom().saturating_sub(y));
                let child = Rect::new(area.x, y, area.width, height);
                y += height;
                child
            })
            .collect()
    }
}

impl Renderable for Column<'_> {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        for ((child, _), area) in self.children.iter().zip(self.areas(area)) {
            child.render(area, buf);
        }
    }

    fn height(&self, width: u16) -> u16 {
        self.children
            .iter()
            .map(|(child, _)| child.height(width))
            .sum()
    }

    fn cursor(&self, area: Rect) -> Option<Position> {
        self.children
            .iter()
            .zip(self.areas(area))
            .find_map(|((child, _), area)| child.cursor(area))
    }
}

/// A child drawn with margins around it.
pub struct Inset<R> {
    pub child: R,
    pub left: u16,
    pub right: u16,
}

impl<R: Renderable> Inset<R> {
    fn inner(&self, area: Rect) -> Rect {
        let x = area.x + self.left.min(area.width);
        let width = area.width.saturating_sub(self.left + self.right);

        Rect::new(x, area.y, width, area.height)
    }
}

impl<R: Renderable> Renderable for Inset<R> {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        self.child.render(self.inner(area), buf);
    }

    fn height(&self, width: u16) -> u16 {
        self.child
            .height(width.saturating_sub(self.left + self.right))
    }

    fn cursor(&self, area: Rect) -> Option<Position> {
        self.child.cursor(self.inner(area))
    }
}

impl<R: Renderable + ?Sized> Renderable for &R {
    fn render(&self, area: Rect, buf: &mut Buffer) {
        (**self).render(area, buf);
    }

    fn height(&self, width: u16) -> u16 {
        (**self).height(width)
    }

    fn cursor(&self, area: Rect) -> Option<Position> {
        (**self).cursor(area)
    }
}

/// The first `max` of `lines`, and a count of the rest.
pub fn truncate(mut lines: Vec<Line<'static>>, max: usize) -> Vec<Line<'static>> {
    if lines.len() <= max {
        return lines;
    }
    let rest = lines.len() - max;
    lines.truncate(max);
    lines.push(Line::styled(format!("… +{rest} lines"), theme::DIM));

    lines
}
