//! Everything the user can make happen. Keys, commands and menu picks all produce an
//! [`Action`]; the handler here runs it, calling the daemon where needed, and results come
//! back as model updates.

use std::time::{Duration, Instant};

use hame_proto::control::config::ProjectAdd;
use hame_proto::control::session::{
    Answer, InputCancel, InputSend, PermissionAnswer, PromptId, QuestionAnswer, QuestionReply,
    SendMode, SessionCreate, SessionId, SessionInfo, SessionInterrupt, SessionList,
};
use hame_proto::rpc::client;
use hame_proto::rpc::message::ErrorCode;

use super::commands::Command;
use super::model::Model;
use super::transcript::Transcript;
use super::views::menu::{Item, Menu};
use super::views::pager::Pager;
use super::{App, Msg};

/// How long after a Ctrl+C on an empty composer a second one quits.
const QUIT_WINDOW: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Sends the composer's text, or runs it if it names a command.
    Submit(SendMode),
    Interrupt,
    /// Takes the last waiting message back into the composer.
    TakeBack,
    /// Clears the composer; on an empty one, a second press quits.
    Clear,
    Answer {
        id: PromptId,
        answer: Answer,
    },
    /// Answers the open question prompt's current question.
    AnswerQuestion {
        id: PromptId,
        answer: String,
    },
    DeclineQuestion {
        id: PromptId,
    },
    /// Trusts the draft's folder as a project, then sends the message that needed it.
    Trust {
        text: String,
        mode: SendMode,
    },
    /// Puts text back in the composer, e.g. a message whose send was given up.
    Restore(String),
    NewDraft,
    ListSessions,
    Open(Box<SessionInfo>),
    Help,
    /// Opens the whole transcript, expanded, in the pager.
    Expand,
    Scroll(isize),
    Quit,
}

impl App {
    /// Runs an action.
    pub(super) fn act(&mut self, action: Action) {
        match action {
            Action::Submit(mode) => self.submit(mode),
            Action::Interrupt => {
                if let Some(session) = self.session_id() {
                    self.call(SessionInterrupt { session });
                }
            }
            Action::TakeBack => {
                let Some(item) = self.model.waiting_items().last() else {
                    return;
                };
                let (id, text) = (item.id, item.text.clone());
                self.composer.set(&text);
                if let Some(session) = self.session_id() {
                    self.call(InputCancel { session, id });
                }
            }
            Action::Clear => {
                if !self.composer.is_empty() {
                    self.composer.set("");
                    return;
                }
                match self.quit_armed {
                    Some(at) if at.elapsed() < QUIT_WINDOW => self.quit = Some(Ok(())),
                    _ => {
                        self.quit_armed = Some(Instant::now());
                        self.model.error = Some("Press Ctrl+C again to quit".into());
                    }
                }
            }
            Action::Answer { id, answer } => {
                if let Some(session) = self.session_id() {
                    self.call(PermissionAnswer {
                        session,
                        id,
                        answer,
                    });
                }
            }
            Action::AnswerQuestion { id, answer } => {
                if let Some(answers) = self.model.answer_question(id, answer) {
                    self.reply(id, QuestionReply::Answered { answers });
                }
            }
            Action::DeclineQuestion { id } => self.reply(id, QuestionReply::Declined),
            Action::Trust { text, mode } => self.create(text, mode, true),
            Action::Restore(text) => self.composer.set(&text),
            Action::NewDraft => self.show(Model::draft(self.here.clone())),
            Action::ListSessions => self.spawn(|client| async move {
                let list = client
                    .call(SessionList {
                        include_archived: false,
                    })
                    .await?;
                Ok(Some(Msg::Sessions(list.sessions)))
            }),
            Action::Open(session) => self.show(Model::open(*session)),
            Action::Help => self.views.push(Box::new(Pager::help(&self.keymap))),
            Action::Expand => {
                let lines = Transcript::expanded(&self.model);
                let pager = Pager::new("Transcript", lines, &self.keymap).at_bottom();
                self.views.push(Box::new(pager));
            }
            Action::Scroll(rows) => self.transcript.scroll(rows),
            Action::Quit => self.quit = Some(Ok(())),
        }
    }

    fn session_id(&self) -> Option<SessionId> {
        self.model.session.as_ref().map(|s| s.id)
    }

    fn submit(&mut self, mode: SendMode) {
        let text = self.composer.text();
        if text.trim().is_empty() {
            return;
        }
        self.composer.set("");
        if let Some(action) = Command::parse(&text) {
            self.act(action);
            return;
        }
        self.transcript.scroll_to_bottom();

        match self.session_id() {
            Some(session) => self.call(InputSend {
                session,
                text,
                attachments: Vec::new(),
                mode,
            }),
            None => self.create(text, mode, false),
        }
    }

    /// Turns the draft into a session, trusting its folder first if asked, and sends its
    /// first message.
    fn create(&self, text: String, mode: SendMode, trust: bool) {
        let here = self.model.here.clone();
        self.spawn(move |client| async move {
            if trust {
                client.call(ProjectAdd { path: here.clone() }).await?;
            }
            let created = client
                .call(SessionCreate {
                    title: None,
                    working_dir: here,
                })
                .await;
            let session = match created {
                Ok(session) => session,
                Err(client::Error::Remote(e)) if e.code == ErrorCode::NotTrusted => {
                    return Ok(Some(Msg::Untrusted { text, mode }));
                }
                Err(e) => return Err(e.into()),
            };
            client
                .call(InputSend {
                    session: session.id,
                    text,
                    attachments: Vec::new(),
                    mode,
                })
                .await?;

            Ok(Some(Msg::Created(Box::new(session))))
        });
    }

    fn reply(&self, id: PromptId, reply: QuestionReply) {
        if let Some(session) = self.session_id() {
            self.call(QuestionAnswer { session, id, reply });
        }
    }

    /// The menu offering to trust the draft's folder so its message can be sent.
    pub(super) fn trust_menu(&self, text: String, mode: SendMode) -> Menu {
        let dir = self.model.here.clone();
        Menu::new(vec![
            Item::new(
                format!("Yes, trust {dir}"),
                Action::Trust {
                    text: text.clone(),
                    mode,
                },
            )
            .shortcut('y'),
            Item::new("No", Action::Restore(text.clone())).shortcut('n'),
        ])
        .title("Trust this folder as a project?")
        .body("Sessions can only start in a project. Its agent can read and run commands here.")
        .on_close(Action::Restore(text))
    }

    /// The `/resume` picker: this folder's sessions first, then the rest, newest first.
    pub(super) fn sessions_menu(&self, mut sessions: Vec<SessionInfo>) -> Menu {
        let here = &self.here;
        sessions.sort_by_key(|s| (s.working_dir != *here, std::cmp::Reverse(s.created_at)));
        let items = sessions
            .into_iter()
            .map(|s| {
                let title = s.title.clone().unwrap_or_else(|| "untitled".into());
                Item::new(title, Action::Open(Box::new(s.clone()))).detail(s.working_dir)
            })
            .collect();

        Menu::new(items).title("Resume a session").filterable()
    }
}
