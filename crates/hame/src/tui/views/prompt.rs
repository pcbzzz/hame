//! The menus an open prompt shows: they're derived from the model, so an answer from any
//! client closes them.

use hame_proto::control::session::{Answer, GrantScope, Remember};

use super::menu::{Item, Menu};
use crate::tui::action::Action;
use crate::tui::model::Prompt;

impl Prompt {
    /// The menu for this prompt as it stands: a question prompt shows its next unanswered
    /// question.
    pub fn menu(&self) -> Menu {
        match self {
            Prompt::Permission {
                id,
                tool,
                detail,
                reason,
                suggestions,
            } => {
                let id = *id;
                let answer = |answer| Action::Answer { id, answer };
                let mut items =
                    vec![Item::new("Yes", answer(Answer::Allow { remember: None })).shortcut('y')];
                if !suggestions.is_empty() {
                    let remember = Remember {
                        rules: suggestions.clone(),
                        scope: GrantScope::Project,
                    };
                    let label = format!(
                        "Yes, and don't ask again for {} in this project",
                        suggestions.join(", ")
                    );
                    items.push(
                        Item::new(
                            label,
                            answer(Answer::Allow {
                                remember: Some(remember),
                            }),
                        )
                        .shortcut('a'),
                    );
                }
                items.push(Item::new("No", answer(Answer::Deny { message: None })).shortcut('n'));

                Menu::new(items)
                    .title(format!("Allow {tool}?"))
                    .body(&format!("{detail}\n{reason}"))
                    .own(
                        "No, and tell the agent what to do instead",
                        move |message| Action::Answer {
                            id,
                            answer: Answer::Deny {
                                message: Some(message),
                            },
                        },
                    )
                    .on_close(answer(Answer::Deny { message: None }))
            }
            Prompt::Question {
                id,
                questions,
                answers,
            } => {
                let id = *id;
                let question = &questions[answers.len()];
                let items = question
                    .options
                    .iter()
                    .map(|option| {
                        Item::new(
                            option.label.clone(),
                            Action::AnswerQuestion {
                                id,
                                answer: option.label.clone(),
                            },
                        )
                        .detail(option.description.clone())
                    })
                    .collect();
                let title = match questions.len() {
                    1 => question.question.clone(),
                    n => format!("{} ({}/{n})", question.question, answers.len() + 1),
                };
                let answer = move |answer| Action::AnswerQuestion { id, answer };
                let menu = Menu::new(items)
                    .title(title)
                    .own("Type an answer of your own", answer)
                    .on_close(Action::DeclineQuestion { id });

                match question.multi_select {
                    true => menu.multi(move |labels| answer(labels.join(", "))),
                    false => menu,
                }
            }
        }
    }
}
