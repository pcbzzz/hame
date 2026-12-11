//! The session as the TUI knows it, folded from its feed: the transcript, what's streaming,
//! the inbox, the task list and the open prompt. Plain data, no drawing.

use std::collections::{BTreeMap, HashMap, HashSet};

use hame_client::FeedItem;
use hame_proto::control::config::{PermissionMode, Settings};
use hame_proto::control::provider::{ModelInfo, ProviderModelList};
use hame_proto::control::session::{
    Answer, EventRecord, InboxItem, InputKind, LiveBlock, PromptId, Question, Seq, SessionEvent,
    SessionInfo, SessionState, ShellEnd, SubscriptionItem, Task, TurnOutcome, Verdict,
};
use hame_proto::conversation::{Block, Usage};
use serde_json::Value;

/// An item of the transcript, from one stored event and, for calls and commands, the
/// event that finished it.
#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    User {
        text: String,
        images: usize,
    },
    /// Text the daemon delivered on its own, e.g. a background command finishing.
    Notice(String),
    Assistant(String),
    Reasoning(String),
    Tool(ToolCall),
    /// A person's `!` command.
    Shell(ShellRun),
    Failed(String),
    /// A call auto mode's reviewer blocked, which the person may approve with `/approve`.
    Blocked(BlockedCall),
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockedCall {
    pub tool: String,
    /// What the call would do: the command, the path.
    pub detail: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolCall {
    pub name: String,
    /// When the model finished asking for it, in ms since the epoch.
    pub started_at: i64,
    pub input: Value,
    pub result: Option<ToolResult>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolResult {
    pub text: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShellRun {
    pub command: String,
    pub ended: Option<ShellEnded>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShellEnded {
    pub output: String,
    pub lines_left: u64,
    pub end: ShellEnd,
}

/// What finishes an entry: a tool call's result or a command's end, keyed by the call or
/// command id.
#[derive(Debug, Clone)]
enum Finish {
    Tool(ToolResult),
    Shell(ShellEnded),
}

impl Entry {
    /// The entry an event starts, if any.
    fn from_event(record: &EventRecord) -> Option<Entry> {
        match &record.event {
            SessionEvent::InputDelivered {
                text,
                kind,
                attachments,
                ..
            } => Some(match kind {
                InputKind::Message => Entry::User {
                    text: text.clone(),
                    images: attachments.len(),
                },
                InputKind::Notice => Entry::Notice(text.clone()),
                InputKind::Compact => Entry::Notice("Compacting the conversation…".into()),
            }),
            SessionEvent::Compacted { .. } => Some(Entry::Notice("Conversation compacted".into())),
            SessionEvent::BlockCompleted { block, .. } => match block {
                Block::Text { text, .. } => Some(Entry::Assistant(text.clone())),
                Block::Reasoning {
                    summary: Some(summary),
                    ..
                } => Some(Entry::Reasoning(summary.clone())),
                Block::ToolUse { name, input, .. } => Some(Entry::Tool(ToolCall {
                    name: name.clone(),
                    started_at: record.ts,
                    input: input.clone(),
                    result: None,
                })),
                _ => None,
            },
            SessionEvent::ShellStarted { command, .. } => Some(Entry::Shell(ShellRun {
                command: command.clone(),
                ended: None,
            })),
            SessionEvent::TurnEnded { outcome } => match outcome {
                TurnOutcome::Done => None,
                TurnOutcome::Interrupted => Some(Entry::Notice("Interrupted".into())),
                TurnOutcome::Failed { message } => Some(Entry::Failed(message.clone())),
            },
            SessionEvent::PermissionReviewed {
                tool,
                detail,
                verdict,
                ..
            } => {
                let reason = match verdict {
                    Verdict::Allow { .. } => return None,
                    Verdict::Deny { reason, .. } => reason.clone(),
                    Verdict::Failed { message } => format!("the review failed: {message}"),
                };
                Some(Entry::Blocked(BlockedCall {
                    tool: tool.clone(),
                    detail: detail.clone(),
                    reason,
                }))
            }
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

    fn finish(&mut self, finish: Finish) {
        match (self, finish) {
            (Entry::Tool(call), Finish::Tool(result)) => call.result = Some(result),
            (Entry::Shell(run), Finish::Shell(ended)) => run.ended = Some(ended),
            _ => {}
        }
    }
}

/// The id of the call or command an event starts, if it starts one.
fn started_id(event: &SessionEvent) -> Option<&str> {
    match event {
        SessionEvent::BlockCompleted {
            block: Block::ToolUse { id, .. },
            ..
        } => Some(id),
        SessionEvent::ShellStarted { id, .. } => Some(id),
        _ => None,
    }
}

/// The id of the call or command an event finishes, and how.
fn finished(event: &SessionEvent) -> Option<(&str, Finish)> {
    match event {
        SessionEvent::ToolResult {
            tool_use_id,
            content,
            is_error,
        } => {
            let text = content
                .iter()
                .map(|block| match block {
                    Block::Text { text, .. } => text.as_str(),
                    Block::Image { .. } => "[image]",
                    Block::Document { .. } => "[document]",
                    _ => "",
                })
                .collect::<Vec<_>>()
                .join("\n");
            let result = ToolResult {
                text,
                is_error: *is_error,
            };
            Some((tool_use_id, Finish::Tool(result)))
        }
        SessionEvent::ShellEnded {
            id,
            output,
            lines_left,
            end,
        } => {
            let ended = ShellEnded {
                output: output.clone(),
                lines_left: *lines_left,
                end: end.clone(),
            };
            Some((id, Finish::Shell(ended)))
        }
        _ => None,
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

/// A draft's own model and mode, applied to its session when it's created.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Chosen {
    pub model: Option<String>,
    pub reasoning: Option<String>,
    pub mode: Option<PermissionMode>,
}

/// A session, or a draft of one: a draft exists only on screen until its first message.
#[derive(Debug, Default)]
pub struct Model {
    /// `None` for a draft.
    pub session: Option<SessionInfo>,
    /// The folder a draft starts in.
    pub here: String,
    /// The node it's on, when that's another of your nodes.
    pub node: Option<String>,

    pub entries: BTreeMap<Seq, Entry>,
    /// The entry of each call or command, by id, so its end finds it.
    started: HashMap<String, Seq>,
    /// Ends that arrived before their start, as when paging back through history.
    early: HashMap<String, Finish>,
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
    /// When the running turn started, in ms since the epoch.
    pub turn_started_at: Option<i64>,
    /// The last response's token counts.
    pub usage: Option<Usage>,
    /// The config's settings for the folder, for what the session doesn't set itself.
    pub settings: Option<Settings>,
    /// Each provider's models, for picking one and knowing its context window.
    pub models: Vec<ProviderModelList>,
    /// What a draft's session will be set to once it's created.
    pub chosen: Chosen,

    pub connected: bool,
    /// The last failure, shown until the next key.
    pub error: Option<String>,
    /// The outcome of the last command, shown until the next key.
    pub info: Option<String>,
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

    /// The permission mode in force: the session's own (or the draft's), else the config's.
    pub fn mode(&self) -> PermissionMode {
        let own = match &self.session {
            Some(session) => session.mode,
            None => self.chosen.mode,
        };
        let config = self.settings.as_ref().map(|s| s.mode.value);

        own.or(config).unwrap_or(PermissionMode::Ask)
    }

    /// The model in force (`provider/model`): the session's own (or the draft's), else the
    /// config's, else the one the last turn used, else the first provider's default.
    /// The latest call auto mode's reviewer blocked.
    pub fn last_block(&self) -> Option<&BlockedCall> {
        self.entries.values().rev().find_map(|entry| match entry {
            Entry::Blocked(block) => Some(block),
            _ => None,
        })
    }

    pub fn model_name(&self) -> Option<String> {
        let own = match &self.session {
            Some(session) => session.model.clone(),
            None => self.chosen.model.clone(),
        };
        let config = self.settings.as_ref().and_then(|s| s.model.as_ref());
        let default = self
            .models
            .first()
            .map(|p| format!("{}/{}", p.provider, p.default_model));

        own.or(config.map(|m| m.value.clone()))
            .or(self.model.clone())
            .or(default)
    }

    /// The reasoning level in force, if one is set.
    pub fn reasoning(&self) -> Option<&str> {
        let own = match &self.session {
            Some(session) => session.reasoning.as_deref(),
            None => self.chosen.reasoning.as_deref(),
        };
        let config = self.settings.as_ref().and_then(|s| s.reasoning.as_ref());

        own.or(config.map(|r| r.value.as_str()))
    }

    /// A model's details, by its `provider/model` name.
    pub fn model_info(&self, name: &str) -> Option<&ModelInfo> {
        let (provider, id) = name.split_once('/')?;
        let list = self.models.iter().find(|p| p.provider == provider)?;

        list.models.iter().find(|m| m.id == id)
    }

    /// How full the context was at the last response, as a percentage.
    pub fn context_used(&self) -> Option<u64> {
        let usage = self.usage.as_ref()?;
        let window = self.model_info(&self.model_name()?)?.context_window?;
        let used = usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;

        Some(used * 100 / u64::from(window).max(1))
    }

    /// The messages sent in this session, newest first.
    pub fn sent(&self) -> impl Iterator<Item = &str> {
        self.entries.values().rev().filter_map(|entry| match entry {
            Entry::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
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
                    self.started.clear();
                    self.early.clear();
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
        self.add_entry(record);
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
                self.turn_started_at = Some(record.ts);
                session.state = SessionState::Running;
            }
            SessionEvent::ResponseStarted { model } => {
                self.model = Some(model.clone());
                self.live.clear();
            }
            SessionEvent::BlockCompleted { index, .. } => {
                self.live.remove(index);
            }
            SessionEvent::ResponseCompleted { usage, .. } => {
                self.usage = Some(*usage);
                self.live.clear();
            }
            SessionEvent::ResponseAborted { .. } => {
                self.live.clear();
            }
            SessionEvent::TurnEnded { outcome } => {
                self.live.clear();
                self.turn_started_at = None;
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

    /// Adds the transcript entry an event starts, or finishes the one it ends.
    fn add_entry(&mut self, record: &EventRecord) {
        self.oldest = Some(self.oldest.map_or(record.seq, |o| o.min(record.seq)));
        if let Some(mut entry) = Entry::from_event(record) {
            if let Some(id) = started_id(&record.event) {
                if let Some(finish) = self.early.remove(id) {
                    entry.finish(finish);
                }
                self.started.insert(id.to_string(), record.seq);
            }
            self.entries.insert(record.seq, entry);
        }
        let Some((id, finish)) = finished(&record.event) else {
            return;
        };

        match self
            .started
            .get(id)
            .and_then(|seq| self.entries.get_mut(seq))
        {
            Some(entry) => entry.finish(finish),
            None => {
                self.early.insert(id.to_string(), finish);
            }
        }
    }

    /// Adds a page of older events, newest first. Only the transcript and an open prompt
    /// come from them; everything else was current already.
    pub fn history(&mut self, events: Vec<EventRecord>) {
        self.fetching = false;
        self.more = events.last().is_some_and(|r| r.seq > 1);
        for record in &events {
            self.add_entry(record);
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
