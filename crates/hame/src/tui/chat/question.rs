//! Answering an AskUserQuestion: one question at a time, options to pick, and a last row
//! for typing an answer of one's own.

use std::collections::BTreeSet;

use hame_proto::control::session::{PromptId, Question, QuestionReply};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Modifier, Style, Stylize};
use ratatui::text::{Line, Span};

use crate::tui::input::Input;

#[derive(Debug)]
pub struct QuestionForm {
    pub id: PromptId,
    questions: Vec<Question>,
    /// The question shown.
    current: usize,
    /// The highlighted row: an option, or `options.len()` for one's own answer.
    row: usize,
    /// Per question: the options picked (multi-select) and one's own answer.
    picked: Vec<BTreeSet<usize>>,
    own: Vec<Input>,
    answers: Vec<String>,
}

impl QuestionForm {
    pub fn new(id: PromptId, questions: Vec<Question>) -> Self {
        Self {
            id,
            picked: vec![BTreeSet::new(); questions.len()],
            own: questions.iter().map(|_| Input::default()).collect(),
            questions,
            current: 0,
            row: 0,
            answers: Vec::new(),
        }
    }

    /// Handles a key; the reply once the last question is answered or the form declined.
    pub fn key(&mut self, key: KeyEvent) -> Option<QuestionReply> {
        let question = &self.questions[self.current];
        let own_row = question.options.len();
        match key.code {
            KeyCode::Esc => return Some(QuestionReply::Declined),
            KeyCode::Up => self.row = self.row.saturating_sub(1),
            KeyCode::Down => self.row = (self.row + 1).min(own_row),
            KeyCode::Char(' ') if question.multi_select && self.row < own_row => {
                let picked = &mut self.picked[self.current];
                if !picked.remove(&self.row) {
                    picked.insert(self.row);
                }
            }
            KeyCode::Enter => {
                let answer = self.answer()?;
                self.answers.push(answer);
                // The form stays on the last question until the answer is recorded.
                if self.answers.len() == self.questions.len() {
                    return Some(QuestionReply::Answered {
                        answers: std::mem::take(&mut self.answers),
                    });
                }
                self.current += 1;
                self.row = 0;
            }
            _ if self.row == own_row => {
                self.own[self.current].key(key);
            }
            _ => {}
        }

        None
    }

    /// The current question's answer, if it has one yet.
    fn answer(&self) -> Option<String> {
        let question = &self.questions[self.current];
        let own = self.own[self.current].text().trim();
        let mut parts: Vec<&str> = match question.multi_select {
            true => self.picked[self.current]
                .iter()
                .map(|&i| question.options[i].label.as_str())
                .collect(),
            false if self.row < question.options.len() => {
                vec![question.options[self.row].label.as_str()]
            }
            false => Vec::new(),
        };
        if !own.is_empty() && (question.multi_select || self.row == question.options.len()) {
            parts.push(own);
        }

        (!parts.is_empty()).then(|| parts.join(", "))
    }

    /// The form as lines, with the highlighted option's preview below it.
    pub fn lines(&self) -> Vec<Line<'_>> {
        let question = &self.questions[self.current];
        let mut lines = vec![Line::from(vec![
            Span::raw(format!(" {} ", question.header)).reversed(),
            Span::raw(format!(
                " {} ({}/{})",
                question.question,
                self.current + 1,
                self.questions.len()
            ))
            .bold(),
        ])];
        for (i, option) in question.options.iter().enumerate() {
            let mark = match (
                question.multi_select,
                self.picked[self.current].contains(&i),
            ) {
                (true, true) => "[x] ",
                (true, false) => "[ ] ",
                (false, _) => "",
            };
            lines.push(self.row_line(
                i,
                format!("{mark}{}", option.label),
                Some(&option.description),
            ));
        }
        let own = self.own[self.current].text();
        let own = match own.is_empty() {
            true => "Type an answer of your own…".to_string(),
            false => own.to_string(),
        };
        lines.push(self.row_line(question.options.len(), own, None));
        if let Some(preview) = question
            .options
            .get(self.row)
            .and_then(|o| o.preview.as_deref())
        {
            lines.extend(
                preview
                    .lines()
                    .map(|l| Line::from(format!("    {l}")).dim()),
            );
        }
        let keys = match question.multi_select {
            true => "↑↓ move · space pick · enter next · esc decline",
            false => "↑↓ move · enter choose · esc decline",
        };
        lines.push(Line::from(keys).dim());

        lines
    }

    fn row_line(&self, row: usize, label: String, description: Option<&str>) -> Line<'_> {
        let highlighted = row == self.row;
        let style = match highlighted {
            true => Style::new().add_modifier(Modifier::BOLD | Modifier::REVERSED),
            false => Style::new(),
        };
        let mut spans = vec![
            Span::raw(if highlighted { " › " } else { "   " }),
            Span::styled(label, style),
        ];
        if let Some(description) = description {
            spans.push(Span::raw(format!("  {description}")).dim());
        }

        Line::from(spans)
    }
}
