//! The session as the TUI knows it, folded from its feed: the transcript, what's streaming,
//! the inbox, the task list and the open prompt. Plain data, no drawing.

use std::collections::{BTreeMap, HashSet};

use hame_client::FeedItem;
use hame_proto::control::session::{
    Answer, EventRecord, InboxItem, InputKind, LiveBlock, PromptId, Question, Seq, SessionEvent,
    SessionInfo, SessionState, SubscriptionItem, Task, TurnOutcome,
};
use hame_proto::conversation::Block;
use serde_json::Value;

/// A line of the transcript, from one stored event.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    User(String),
    /// Text the daemon delivered on its own, e.g. a background command finishing.
    Notice(String),
    Assistant(String),
    Reasoning(String),
    Call {
        name: String,
        summary: String,
    },
    Result {
        text: String,
        is_error: bool,
    },
    Failed(String),
}

impl Entry {
    /// The entry an event shows as, if any.
    fn from_event(event: &SessionEvent) -> Option<Entry> {
        match event {
            SessionEvent::InputDelivered { text, kind, .. } => Some(match kind {
                InputKind::Message => Entry::User(text.clone()),
                InputKind::Notice => Entry::Notice(text.clone()),
            }),
            SessionEvent::BlockCompleted { block, .. } => match block {
                Block::Text { text, .. } => Some(Entry::Assistant(text.clone())),
                Block::Reasoning {
                    summary: Some(summary),
                    ..
                } => Some(Entry::Reasoning(summary.clone())),
                Block::ToolUse { name, input, .. } => Some(Entry::Call {
                    name: name.clone(),
                    summary: summary(input),
                }),
                _ => None,
            },
            SessionEvent::ToolResult {
                content, is_error, ..
            } => Some(Entry::Result {
                text: content
                    .iter()
                    .map(|block| match block {
                        Block::Text { text, .. } => text.as_str(),
                        Block::Image { .. } => "[image]",
                        Block::Document { .. } => "[document]",
                        _ => "",
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
                is_error: *is_error,
            }),
            SessionEvent::TurnEnded { outcome } => match outcome {
                TurnOutcome::Done => None,
                TurnOutcome::Interrupted => Some(Entry::Notice("Interrupted".into())),
                TurnOutcome::Failed { message } => Some(Entry::Failed(message.clone())),
            },
            SessionEvent::PermissionAnswered {
                answer: Answer::Deny { message },
                ..
            } => Some(Entry::Notice(match message {
                Some(message) => format!("Declined: {message}"),
                None => "Declined".into(),
            })),
            _ => None,
        }
    }
}

/// A tool call's main argument, or its input in brief.
fn summary(input: &Value) -> String {
    let main = [
        "command",
        "file_path",
        "pattern",
        "path",
        "query",
        "subject",
        "taskId",
    ]
    .iter()
    .find_map(|key| input.get(key).and_then(Value::as_str))
    .or_else(|| {
        input
            .pointer("/questions/0/question")
            .and_then(Value::as_str)
    });
    let text = match main {
        Some(text) => text.to_string(),
        None => input.to_string(),
    };
    let line = text.lines().next().unwrap_or_default();

    match line.chars().count() > 120 || line.len() < text.len() {
        true => format!("{}…", line.chars().take(120).collect::<String>()),
        false => line.to_string(),
    }
}

/// The prompt waiting on the user.
#[derive(Debug, Clone, PartialEq)]
pub enum Prompt {
    Permission {
        id: PromptId,
        tool: String,
        detail: String,
        reason: String,
        suggestions: Vec<String>,
    },
    /// Asked one question at a time; `answers` holds those given so far.
    Question {
        id: PromptId,
        questions: Vec<Question>,
        answers: Vec<String>,
    },
}

impl Prompt {
    pub fn id(&self) -> PromptId {
        match self {
            Prompt::Permission { id, .. } | Prompt::Question { id, .. } => *id,
        }
    }

    /// The prompt an event opens.
    fn from_event(event: &SessionEvent) -> Option<Prompt> {
        match event {
            SessionEvent::PermissionRequested {
                id,
                tool,
                detail,
                reason,
                suggestions,
                ..
            } => Some(Prompt::Permission {
                id: *id,
                tool: tool.clone(),
                detail: detail.clone(),
                reason: reason.clone(),
                suggestions: suggestions.clone(),
            }),
            SessionEvent::QuestionAsked { id, questions, .. } => Some(Prompt::Question {
                id: *id,
                questions: questions.clone(),
                answers: Vec::new(),
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Retry {
    pub attempt: u32,
    pub max_attempts: u32,
    /// Ms since the epoch.
    pub retry_at: i64,
    pub message: String,
}

/// A session, or a draft of one: a draft exists only on screen until its first message.
#[derive(Debug, Default)]
pub struct Model {
    /// `None` for a draft.
    pub session: Option<SessionInfo>,
    /// The folder a draft starts in.
    pub here: String,

    pub entries: BTreeMap<Seq, Entry>,
    /// The oldest event received; earlier pages are fetched before it.
    oldest: Option<Seq>,
    /// Whether there are events before `oldest`.
    pub more: bool,
    fetching: bool,

    /// The blocks of the response streaming now.
    pub live: BTreeMap<usize, LiveBlock>,
    pub retrying: Option<Retry>,
    pub inbox: Vec<InboxItem>,
    pub tasks: Vec<Task>,
    pub prompt: Option<Prompt>,
    /// Prompts answered, so an open one found while paging back is told apart.
    answered: HashSet<PromptId>,
    /// The model the last turn used.
    pub model: Option<String>,

    pub connected: bool,
    /// The last failure, shown until the next key.
    pub error: Option<String>,
}

impl Model {
    /// A draft in `here`.
    pub fn draft(here: String) -> Self {
        Self {
            here,
            connected: true,
            ..Self::default()
        }
    }

    pub fn open(session: SessionInfo) -> Self {
        Self {
            here: session.current_dir.clone(),
            session: Some(session),
            connected: true,
            ..Self::default()
        }
    }

    pub fn state(&self) -> SessionState {
        self.session
            .as_ref()
            .map_or(SessionState::Idle, |s| s.state)
    }

    /// The folder commands run in.
    pub fn dir(&self) -> &str {
        self.session.as_ref().map_or(&self.here, |s| &s.current_dir)
    }

    /// Applies an item of the session's feed.
    pub fn feed(&mut self, item: FeedItem) {
        let item = match item {
            FeedItem::Item(item) => item,
            FeedItem::Lost => {
                self.connected = false;
                self.live.clear();
                return;
            }
        };
        self.connected = true;
        match item {
            SubscriptionItem::Head { from_seq, gap } => {
                if gap {
                    self.entries.clear();
                }
                if gap || self.oldest.is_none() {
                    self.oldest = Some(from_seq);
                    self.more = from_seq > 1;
                }
            }
            SubscriptionItem::Event { record } => self.event(&record),
            SubscriptionItem::CaughtUp { .. } => {}
            SubscriptionItem::BlockStarted {
                index, kind, tool, ..
            } => {
                self.live.insert(
                    index,
                    LiveBlock {
                        index,
                        kind,
                        tool,
                        text: String::new(),
                        delta_seq: 0,
                    },
                );
            }
            SubscriptionItem::Delta {
                index,
                text,
                delta_seq,
                ..
            } => {
                if let Some(block) = self.live.get_mut(&index) {
                    block.text.push_str(&text);
                    block.delta_seq = delta_seq;
                }
            }
            SubscriptionItem::Snapshot { blocks, .. } => {
                self.live = blocks.into_iter().map(|b| (b.index, b)).collect();
            }
            SubscriptionItem::Retrying {
                attempt,
                max_attempts,
                retry_at,
                message,
            } => {
                self.retrying = Some(Retry {
                    attempt,
                    max_attempts,
                    retry_at,
                    message,
                });
            }
            SubscriptionItem::Unknown => {}
        }
    }

    /// Applies a stored event from the feed, in order.
    fn event(&mut self, record: &EventRecord) {
        self.retrying = None;
        self.oldest = Some(self.oldest.map_or(record.seq, |o| o.min(record.seq)));
        if let Some(entry) = Entry::from_event(&record.event) {
            self.entries.insert(record.seq, entry);
        }
        if let Some(prompt) = Prompt::from_event(&record.event) {
            self.prompt = Some(prompt);
        }
        let Some(session) = &mut self.session else {
            return;
        };

        match &record.event {
            SessionEvent::Renamed { title } => session.title = title.clone(),
            SessionEvent::CurrentDirChanged { dir } => session.current_dir = dir.clone(),
            SessionEvent::Archived => session.archived = true,
            SessionEvent::Unarchived => session.archived = false,
            SessionEvent::SettingsChanged {
                model,
                reasoning,
                mode,
            } => {
                session.model = model.clone();
                session.reasoning = reasoning.clone();
                session.mode = *mode;
            }
            SessionEvent::InputAdded { item } => self.inbox.push(item.clone()),
            SessionEvent::InputEdited { id, text } => {
                if let Some(item) = self.inbox.iter_mut().find(|i| i.id == *id) {
                    item.text = text.clone();
                }
            }
            SessionEvent::InputModeChanged { id, mode } => {
                if let Some(item) = self.inbox.iter_mut().find(|i| i.id == *id) {
                    item.mode = *mode;
                }
            }
            SessionEvent::InputCancelled { id } | SessionEvent::InputDelivered { id, .. } => {
                self.inbox.retain(|i| i.id != *id);
            }
            SessionEvent::TurnStarted { model, .. } => {
                self.model = Some(model.clone());
                session.state = SessionState::Running;
            }
            SessionEvent::ResponseStarted { model } => {
                self.model = Some(model.clone());
                self.live.clear();
            }
            SessionEvent::BlockCompleted { index, .. } => {
                self.live.remove(index);
            }
            SessionEvent::ResponseCompleted { .. } | SessionEvent::ResponseAborted { .. } => {
                self.live.clear();
            }
            SessionEvent::TurnEnded { outcome } => {
                self.live.clear();
                session.state = match outcome {
                    TurnOutcome::Failed { .. } => SessionState::Error,
                    TurnOutcome::Done | TurnOutcome::Interrupted => SessionState::Idle,
                };
            }
            SessionEvent::PermissionRequested { .. } => {
                session.state = SessionState::WaitingForApproval;
            }
            SessionEvent::QuestionAsked { .. } => session.state = SessionState::WaitingForAnswer,
            SessionEvent::PermissionAnswered { id, .. }
            | SessionEvent::QuestionAnswered { id, .. } => {
                self.answered.insert(*id);
                if self.prompt.as_ref().is_some_and(|p| p.id() == *id) {
                    self.prompt = None;
                }
                session.state = SessionState::Running;
            }
            SessionEvent::TaskChanged { task } => {
                match self.tasks.iter_mut().find(|t| t.id == task.id) {
                    Some(existing) => *existing = task.clone(),
                    None => self.tasks.push(task.clone()),
                }
            }
            SessionEvent::TaskDeleted { id } => self.tasks.retain(|t| t.id != *id),
            _ => {}
        }
    }

    /// Adds a page of older events, newest first. Only the transcript and an open prompt
    /// come from them; everything else was current already.
    pub fn history(&mut self, events: Vec<EventRecord>) {
        self.fetching = false;
        self.more = events.last().is_some_and(|r| r.seq > 1);
        for record in &events {
            self.oldest = Some(self.oldest.map_or(record.seq, |o| o.min(record.seq)));
            if let Some(entry) = Entry::from_event(&record.event) {
                self.entries.insert(record.seq, entry);
            }
            match &record.event {
                SessionEvent::PermissionAnswered { id, .. }
                | SessionEvent::QuestionAnswered { id, .. } => {
                    self.answered.insert(*id);
                }
                event if self.prompt.is_none() && self.waiting() => {
                    self.prompt = Prompt::from_event(event)
                        .filter(|prompt| !self.answered.contains(&prompt.id()));
                }
                _ => {}
            }
        }
    }

    fn waiting(&self) -> bool {
        matches!(
            self.state(),
            SessionState::WaitingForApproval | SessionState::WaitingForAnswer
        )
    }

    /// The `before_seq` of the history page to fetch now, if one is wanted: the reader
    /// scrolled to the top, or the session waits on a prompt older than what's here.
    pub fn wants_history(&mut self, at_top: bool) -> Option<Seq> {
        let wanted =
            self.more && !self.fetching && (at_top || (self.waiting() && self.prompt.is_none()));
        if !wanted {
            return None;
        }
        self.fetching = true;

        self.oldest
    }

    /// The history page fetch failed; it can be asked for again.
    pub fn history_failed(&mut self) {
        self.fetching = false;
    }

    /// Records an answer to the open question prompt's current question. Returns every
    /// answer once the last question has one; that last answer isn't kept, so the prompt
    /// still shows its last question if the reply doesn't get through.
    pub fn answer_question(&mut self, id: PromptId, answer: String) -> Option<Vec<String>> {
        let Some(Prompt::Question {
            id: open,
            questions,
            answers,
        }) = &mut self.prompt
        else {
            return None;
        };
        if *open != id {
            return None;
        }
        if answers.len() + 1 < questions.len() {
            answers.push(answer);
            return None;
        }

        let mut all = answers.clone();
        all.push(answer);
        Some(all)
    }

    /// Waiting messages, in order.
    pub fn waiting_items(&self) -> impl Iterator<Item = &InboxItem> {
        self.inbox
            .iter()
            .filter(|item| item.kind == InputKind::Message)
    }
}

#[cfg(test)]
mod tests;
