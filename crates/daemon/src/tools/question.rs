//! AskUserQuestion: the agent asks a person questions with options, answerable from any
//! client (docs/architecture/tools.md#askuserquestion). The runner asks and waits; the call
//! then runs with the answers added to its input.

use std::collections::HashSet;

use futures_util::future::BoxFuture;
use hame_proto::control::session::{Question, QuestionOption};
use hame_proto::conversation::ToolDef;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Access, Tool, ToolContext, ToolOutput, def};

/// Where the runner puts the answers in the call's input, one per question.
pub(crate) const ANSWERS: &str = "answers";

pub(crate) struct AskUserQuestion;

#[derive(Deserialize)]
struct Input {
    questions: Vec<InputQuestion>,
    #[serde(default)]
    answers: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InputQuestion {
    question: String,
    header: String,
    options: Vec<QuestionOption>,
    #[serde(default)]
    multi_select: bool,
}

impl Input {
    /// The questions, if they can be asked: 1 to 4, each with a header of at most 12
    /// characters and 2 to 4 options, no question asked twice and no label repeated.
    fn questions(self) -> Result<Vec<Question>, String> {
        if !(1..=4).contains(&self.questions.len()) {
            return Err("Ask 1 to 4 questions at a time.".into());
        }
        let mut asked = HashSet::new();
        for q in &self.questions {
            if !asked.insert(&q.question) {
                return Err(format!("\"{}\" is asked twice.", q.question));
            }
            if q.header.chars().count() > 12 {
                return Err(format!(
                    "The header \"{}\" is longer than 12 characters.",
                    q.header
                ));
            }
            if !(2..=4).contains(&q.options.len()) {
                return Err(format!("\"{}\" needs 2 to 4 options.", q.question));
            }
            let mut labels = HashSet::new();
            if let Some(repeated) = q.options.iter().find(|o| !labels.insert(&o.label)) {
                return Err(format!(
                    "\"{}\" has the option \"{}\" twice.",
                    q.question, repeated.label
                ));
            }
        }

        Ok(self
            .questions
            .into_iter()
            .map(|q| Question {
                question: q.question,
                header: q.header,
                options: q.options,
                multi_select: q.multi_select,
            })
            .collect())
    }
}

impl Tool for AskUserQuestion {
    fn def(&self) -> ToolDef {
        def(
            "AskUserQuestion",
            "Ask the user up to 4 questions, each with 2 to 4 options to pick from, when you \
             need their choice to go on: which approach to take, what they meant, what they \
             prefer. They can also write their own answer instead of picking one, so don't \
             add an \"Other\" option. Put the option you recommend first and add \
             \"(Recommended)\" to its label. Use multiSelect when several options can apply. \
             A preview shows beside an option when it's focused, for comparing code or \
             layouts.",
            json!({
                "questions": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": 4,
                    "items": {
                        "type": "object",
                        "properties": {
                            "question": {"type": "string", "description": "The question, ending with a question mark"},
                            "header": {"type": "string", "description": "A short label shown as a tag, at most 12 characters"},
                            "options": {
                                "type": "array",
                                "minItems": 2,
                                "maxItems": 4,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "label": {"type": "string", "description": "The choice, in 1 to 5 words"},
                                        "description": {"type": "string", "description": "What it means or what follows from it"},
                                        "preview": {"type": "string", "description": "Optional content shown when the option is focused"},
                                    },
                                    "required": ["label", "description"],
                                    "additionalProperties": false,
                                },
                            },
                            "multiSelect": {"type": "boolean", "description": "Whether several options can be picked"},
                        },
                        "required": ["question", "header", "options", "multiSelect"],
                        "additionalProperties": false,
                    },
                },
            }),
            &["questions"],
        )
    }

    fn access(&self, input: &Value, _ctx: &ToolContext) -> Access {
        let questions = serde_json::from_value::<Input>(input.clone())
            .map_err(|e| format!("Invalid input: {e}"))
            .and_then(Input::questions);

        Access::Question(questions)
    }

    fn run(&self, input: Value, _ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(async move {
            let Ok(input) = serde_json::from_value::<Input>(input) else {
                return ToolOutput::error("Invalid input");
            };
            let answered: Vec<String> = input
                .questions
                .iter()
                .zip(&input.answers)
                .map(|(q, answer)| format!("\"{}\"=\"{answer}\"", q.question))
                .collect();

            ToolOutput::text(format!(
                "User has answered your questions: {}. You can now continue with the user's \
                 answers in mind.",
                answered.join(", ")
            ))
        })
    }
}
