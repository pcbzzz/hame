//! Sessions and their events.
//!
//! Events are stored as `(type, version, payload)`. Reading always produces the current
//! version: older versions are upgraded on read by a chain of pure functions, and stored
//! rows are never rewritten (see docs/architecture/event-log.md).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::conversation::{Attachment, Block, Raw, StopReason, Usage};

use crate::control::Control;
use crate::control::config::PermissionMode;
use crate::rpc::{Done, Method, Streaming};

pub type SessionId = Uuid;
pub type EventId = Uuid;
/// Position of an event within its session: 1, 2, 3, ... with no gaps.
pub type Seq = u64;
/// An inbox item.
pub type InputId = Uuid;
/// A permission prompt or a question for a person.
pub type PromptId = Uuid;
/// A task in a session's task list: "1", "2", ... in order of creation, never reused.
pub type TaskId = String;

/// Whether the agent is working, derived from turn events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    /// Waiting for the user.
    #[default]
    Idle,
    /// A turn is running: the model is streaming or tools are running.
    Running,
    /// A tool call is waiting for a person to allow or decline it.
    WaitingForApproval,
    /// The agent asked a person questions and is waiting for the answers.
    WaitingForAnswer,
    /// The last turn failed; sending a message tries again.
    Error,
}

/// When a waiting message is delivered (docs/architecture/agent-loop.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputMode {
    /// After the agent fully stops, as a new turn.
    Queue,
    /// At the next safe point inside the current turn.
    Steer,
}

/// Who an inbox item is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputKind {
    /// A person's message: editable and switchable until delivered.
    #[default]
    Message,
    /// The daemon telling the agent something happened, such as a background command
    /// ending. Delivered like a steer; can be cancelled but not changed.
    Notice,
    /// A request to compact the conversation (`session.compact`). Queued like a message;
    /// can be cancelled but not changed, and never reaches the model.
    Compact,
}

/// A message waiting in a session's inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItem {
    pub id: InputId,
    pub text: String,
    /// Images sent with the message, stored with `blob.put`.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    pub mode: InputMode,
    #[serde(default)]
    pub kind: InputKind,
}

/// Where a "don't ask again" grant applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrantScope {
    Session,
    Project,
    Workspace,
}

/// A person's answer to a permission prompt.
/// What the auto-mode reviewer decided about a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Verdict {
    Allow {
        risk: Risk,
        reason: String,
    },
    Deny {
        risk: Risk,
        reason: String,
    },
    /// The review itself failed (an error, a timeout, an answer it couldn't read), so the
    /// call didn't run; not a judgment of the call.
    Failed {
        message: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Answer {
    /// Run it. With `remember`, also allow these rules from now on, in that scope.
    Allow {
        #[serde(default)]
        remember: Option<Remember>,
    },
    /// Don't run it. Without a message the agent stops and waits; with one, the message
    /// is passed on and the agent continues.
    Deny {
        #[serde(default)]
        message: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remember {
    pub rules: Vec<String>,
    pub scope: GrantScope,
}

/// A question the agent asks a person, with options to pick from. Clients add a free-text
/// "Other" choice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub question: String,
    /// A short label for it, at most 12 characters.
    pub header: String,
    pub options: Vec<QuestionOption>,
    /// Whether several options can be picked.
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
    /// Something to show beside the option when it's focused, such as a code snippet.
    #[serde(default)]
    pub preview: Option<String>,
}

/// A person's reply to the agent's questions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QuestionReply {
    /// One answer per question, in order: the label picked, several joined with ", ", or
    /// text the person wrote.
    Answered { answers: Vec<String> },
    /// The person won't answer; the agent stops and waits.
    Declined,
}

/// Where a task stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Pending,
    InProgress,
    Completed,
}

/// A task in the agent's task list for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    /// A short imperative title ("Fix the login bug").
    pub subject: String,
    pub description: String,
    /// Shown while it's in progress instead of the subject ("Fixing the login bug").
    pub active_form: Option<String>,
    pub status: TaskStatus,
    /// Tasks that can't start until this one is done.
    pub blocks: Vec<TaskId>,
    /// Tasks this one waits for.
    pub blocked_by: Vec<TaskId>,
}

/// Why a response stopped before it finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbortReason {
    /// The user interrupted. Completed blocks stay in the conversation.
    Interrupted,
    /// The daemon shut down or crashed mid-response. Completed blocks stay in the
    /// conversation.
    Restart,
    /// The request failed; the response is left out of later requests.
    Error,
}

/// How a turn ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TurnOutcome {
    /// The model finished.
    Done,
    /// The user interrupted it, or the daemon shut down or crashed during it.
    Interrupted,
    /// It couldn't continue; `message` says why.
    Failed { message: String },
}

/// Current state of a session, derived from its events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub title: Option<String>,
    pub working_dir: String,
    /// Where the next command starts: `working_dir` unless a command left it elsewhere.
    pub current_dir: String,
    /// Milliseconds since the Unix epoch.
    pub created_at: i64,
    pub archived: bool,
    /// The `seq` of the session's newest event.
    pub last_seq: Seq,
    #[serde(default)]
    pub state: SessionState,

    /// The session's own model (`provider/model`), reasoning level and permission mode, in
    /// place of the config's; `None` follows the config.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub mode: Option<PermissionMode>,
}

/// One stored event with its position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventRecord {
    pub session: SessionId,
    pub seq: Seq,
    pub id: EventId,
    /// Milliseconds since the Unix epoch.
    pub ts: i64,
    pub event: SessionEvent,
}

/// Everything that can happen in a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum SessionEvent {
    #[serde(rename = "session.created")]
    Created {
        title: Option<String>,
        working_dir: String,
    },
    #[serde(rename = "session.renamed")]
    Renamed { title: Option<String> },
    #[serde(rename = "session.archived")]
    Archived,
    #[serde(rename = "session.unarchived")]
    Unarchived,
    #[serde(rename = "input.added")]
    InputAdded { item: InboxItem },
    #[serde(rename = "input.edited")]
    InputEdited { id: InputId, text: String },
    #[serde(rename = "input.mode_changed")]
    InputModeChanged { id: InputId, mode: InputMode },
    #[serde(rename = "input.cancelled")]
    InputCancelled { id: InputId },
    /// The item leaves the inbox and enters the conversation, in one event.
    #[serde(rename = "input.delivered")]
    InputDelivered {
        id: InputId,
        text: String,
        #[serde(default)]
        attachments: Vec<Attachment>,
        mode: InputMode,
        #[serde(default)]
        kind: InputKind,
    },
    /// The folder the session's next command starts in, after a command ended somewhere
    /// else (or back in the session's working directory).
    #[serde(rename = "session.current_dir_changed")]
    CurrentDirChanged { dir: String },
    /// A person's `!` command started in the session's shell.
    #[serde(rename = "shell.started")]
    ShellStarted { id: String, command: String },
    /// It ended. The next message delivered carries the command and its output to the
    /// model.
    #[serde(rename = "shell.ended")]
    ShellEnded {
        id: String,
        /// The start of its output, stdout and stderr together.
        output: String,
        /// Lines left out after `output`.
        lines_left: u64,
        end: ShellEnd,
    },
    /// The session's own model, reasoning level and mode, each `None` to follow the config.
    #[serde(rename = "session.settings_changed")]
    SettingsChanged {
        model: Option<String>,
        reasoning: Option<String>,
        mode: Option<PermissionMode>,
    },
    #[serde(rename = "turn.started")]
    TurnStarted {
        model: String,
        reasoning: Option<String>,
    },
    /// One model response. Its `seq` identifies it to live deltas.
    #[serde(rename = "response.started")]
    ResponseStarted { model: String },
    /// A finished block of the current response.
    #[serde(rename = "block.completed")]
    BlockCompleted { index: usize, block: Block },
    #[serde(rename = "response.completed")]
    ResponseCompleted { stop: StopReason, usage: Usage },
    #[serde(rename = "response.aborted")]
    ResponseAborted { reason: AbortReason },
    #[serde(rename = "tool.result")]
    ToolResult {
        tool_use_id: String,
        content: Vec<Block>,
        is_error: bool,
    },
    #[serde(rename = "turn.ended")]
    TurnEnded { outcome: TurnOutcome },
    /// A tool call needs a person's approval. `detail` is what it would do (the command,
    /// the path), `reason` why it's asking, `suggestions` rules that would allow it.
    #[serde(rename = "permission.requested")]
    PermissionRequested {
        id: PromptId,
        tool_use_id: String,
        tool: String,
        detail: String,
        reason: String,
        suggestions: Vec<String>,
    },
    #[serde(rename = "permission.answered")]
    PermissionAnswered { id: PromptId, answer: Answer },
    /// In auto mode, the reviewer's verdict on a call, made in place of asking a person.
    #[serde(rename = "permission.reviewed")]
    PermissionReviewed {
        tool_use_id: String,
        tool: String,
        detail: String,
        verdict: Verdict,
        /// `provider/model`.
        model: String,
    },
    /// The session's context as the model is told it: the sections that changed since the
    /// last update (all of them the first time; an empty one was removed), and the text
    /// the model sees.
    #[serde(rename = "context.updated")]
    ContextUpdated {
        sections: BTreeMap<String, String>,
        text: String,
    },
    /// The agent asked a person questions; the turn waits for the reply.
    #[serde(rename = "question.asked")]
    QuestionAsked {
        id: PromptId,
        tool_use_id: String,
        questions: Vec<Question>,
    },
    #[serde(rename = "question.answered")]
    QuestionAnswered { id: PromptId, reply: QuestionReply },
    /// A task was added to the session's task list or changed; this is all of it now.
    #[serde(rename = "task.changed")]
    TaskChanged { task: Task },
    /// A task was taken off the list.
    #[serde(rename = "task.deleted")]
    TaskDeleted { id: TaskId },
    /// The conversation so far was summarized: the next request starts from `summary`
    /// instead of everything before this event (docs/architecture/models.md#compaction).
    /// `raw` is the provider's own compaction block, when the provider wrote it.
    #[serde(rename = "session.compacted")]
    Compacted {
        summary: String,
        #[serde(default)]
        raw: Option<Raw>,
        usage: Usage,
    },
    /// An event type from a newer daemon that this build doesn't know.
    #[serde(other)]
    Unknown,
}

/// The schema version of every stored event type.
pub const EVENT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventDecodeError {
    #[error("event type `{0}` is unknown")]
    UnknownType(String),
    #[error("event `{kind}` is version {version}; this build reads version {EVENT_VERSION}")]
    Version { kind: String, version: u32 },
    #[error("invalid `{kind}` payload: {message}")]
    Invalid { kind: String, message: String },
}

impl SessionEvent {
    /// The attachments this event refers to.
    pub fn attachments(&self) -> Vec<&Attachment> {
        match self {
            SessionEvent::BlockCompleted { block, .. } => block.attachments(),
            SessionEvent::ToolResult { content, .. } => {
                content.iter().flat_map(Block::attachments).collect()
            }
            SessionEvent::InputAdded { item } => item.attachments.iter().collect(),
            SessionEvent::InputDelivered { attachments, .. } => attachments.iter().collect(),
            _ => Vec::new(),
        }
    }

    /// Splits an event into `(type, version, payload)` for storage. `None` for
    /// [`SessionEvent::Unknown`], which has no stored form.
    pub fn encode(&self) -> Option<(String, u32, Value)> {
        if *self == SessionEvent::Unknown {
            return None;
        }
        let mut payload = serde_json::to_value(self).expect("events serialize to JSON");
        let kind = payload
            .as_object_mut()
            .and_then(|object| object.remove("type"))
            .expect("events serialize to objects tagged with their type");
        let kind = kind.as_str().expect("event types are strings").to_string();

        Some((kind, EVENT_VERSION, payload))
    }

    /// Rebuilds an event from storage.
    pub fn decode(kind: &str, version: u32, payload: Value) -> Result<Self, EventDecodeError> {
        let invalid = |message: String| EventDecodeError::Invalid {
            kind: kind.to_string(),
            message,
        };
        if version != EVENT_VERSION {
            return Err(EventDecodeError::Version {
                kind: kind.to_string(),
                version,
            });
        }
        let Value::Object(mut object) = payload else {
            return Err(invalid(format!("expected an object, got {payload}")));
        };
        object.insert("type".into(), Value::String(kind.to_string()));

        match serde_json::from_value(Value::Object(object)) {
            Ok(SessionEvent::Unknown) => Err(EventDecodeError::UnknownType(kind.to_string())),
            Ok(event) => Ok(event),
            Err(e) => Err(invalid(e.to_string())),
        }
    }
}

/// One item of a `session.subscribe` stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum SubscriptionItem {
    /// The stored events that follow start at `from_seq`. With `gap`, events between the
    /// last one sent (or the cursor) and `from_seq` were skipped: `session.history` has them.
    Head { from_seq: Seq, gap: bool },
    /// A stored event, in `seq` order.
    Event { record: Box<EventRecord> },
    /// Everything stored up to `seq` has been sent; what follows is live.
    CaughtUp { seq: Seq },
    /// Live: a block of the response that started at `response` began streaming.
    BlockStarted {
        response: Seq,
        index: usize,
        kind: LiveKind,
        /// For tool calls: the tool's name and call id.
        tool: Option<LiveTool>,
    },
    /// Live: more text for a streaming block. `delta_seq` counts deltas per block from 1.
    Delta {
        response: Seq,
        index: usize,
        text: String,
        delta_seq: u64,
    },
    /// Live: everything streamed so far of the current response, sent after `CaughtUp`.
    /// Deltas with a `delta_seq` the snapshot already covers are to be ignored.
    Snapshot {
        response: Seq,
        blocks: Vec<LiveBlock>,
    },
    /// Live: a request failed and will be retried at `retry_at` (ms since the epoch).
    /// Gone once the next stored event arrives.
    Retrying {
        attempt: u32,
        max_attempts: u32,
        retry_at: i64,
        message: String,
    },
    /// An item kind from a newer daemon that this build doesn't know.
    #[serde(other)]
    Unknown,
}

/// What a streaming block holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveKind {
    Text,
    Reasoning,
    /// Tool input, as partial JSON.
    ToolInput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveTool {
    pub id: String,
    pub name: String,
}

/// A block in a [`SubscriptionItem::Snapshot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveBlock {
    pub index: usize,
    pub kind: LiveKind,
    pub tool: Option<LiveTool>,
    pub text: String,
    /// The last delta included in `text`.
    pub delta_seq: u64,
}

/// Creates a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCreate {
    #[serde(default)]
    pub title: Option<String>,
    /// The folder the session works in. It must be in a project you've added.
    pub working_dir: String,
}

impl Method for SessionCreate {
    type Service = Control;
    const NAME: &'static str = "session.create";
    type Output = SessionInfo;
}

/// Lists sessions, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionList {
    #[serde(default)]
    pub include_archived: bool,
}

impl Method for SessionList {
    type Service = Control;
    const NAME: &'static str = "session.list";
    type Output = Sessions;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sessions {
    pub sessions: Vec<SessionInfo>,
}

/// Renames a session; `None` clears its title.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRename {
    pub session: SessionId,
    pub title: Option<String>,
}

impl Method for SessionRename {
    type Service = Control;
    const NAME: &'static str = "session.rename";
    type Output = SessionInfo;
}

/// Archives a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionArchive {
    pub session: SessionId,
}

impl Method for SessionArchive {
    type Service = Control;
    const NAME: &'static str = "session.archive";
    type Output = SessionInfo;
}

/// Brings an archived session back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUnarchive {
    pub session: SessionId,
}

impl Method for SessionUnarchive {
    type Service = Control;
    const NAME: &'static str = "session.unarchive";
    type Output = SessionInfo;
}

/// A session's events after a cursor: the newest page of them, `CaughtUp`, then live
/// events. Older events after the cursor are skipped, as `Head` says, and paged backward
/// with `session.history`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSubscribe {
    pub session: SessionId,
    /// The newest event the client already has; 0 for none.
    #[serde(default)]
    pub after_seq: Seq,
}

impl Method for SessionSubscribe {
    type Service = Control;
    const NAME: &'static str = "session.subscribe";
    type Output = Done;
}

impl Streaming for SessionSubscribe {
    type Item = SubscriptionItem;
}

/// The page of a session's events just before `before_seq`, newest first, going back no
/// further than `until_seq`: the newest event the client already has, or 0.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHistory {
    pub session: SessionId,
    pub before_seq: Seq,
    #[serde(default)]
    pub until_seq: Seq,
}

impl Method for SessionHistory {
    type Service = Control;
    const NAME: &'static str = "session.history";
    type Output = History;
}

/// A page of history, newest first. The gap is closed when it reaches `until_seq`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct History {
    pub events: Vec<EventRecord>,
}

/// A session's task list, in order of creation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionTasks {
    pub session: SessionId,
}

impl Method for SessionTasks {
    type Service = Control;
    const NAME: &'static str = "session.tasks";
    type Output = Tasks;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tasks {
    pub tasks: Vec<Task>,
}

/// Stops the running turn (stream and tools); the inbox is kept.
/// Sets the session's own model and reasoning level; `None` follows the config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSetModel {
    pub session: SessionId,
    /// `provider/model`.
    pub model: Option<String>,
    pub reasoning: Option<String>,
}

impl Method for SessionSetModel {
    type Service = Control;
    const NAME: &'static str = "session.set_model";
    type Output = SessionInfo;
}

/// Sets the session's own permission mode; `None` follows the config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSetMode {
    pub session: SessionId,
    pub mode: Option<PermissionMode>,
}

impl Method for SessionSetMode {
    type Service = Control;
    const NAME: &'static str = "session.set_mode";
    type Output = SessionInfo;
}

/// How a `!` command ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ShellEnd {
    Exited {
        code: Option<i32>,
        signal: Option<i32>,
    },
    /// Stopped by an interrupt.
    Interrupted,
    /// Stopped at the time limit.
    TimedOut,
    /// The process supervisor stopped while it ran.
    Lost,
    /// It couldn't start.
    Failed { message: String },
}

/// Runs a person's `!` command in the session's shell and folder, recorded as
/// `shell.started` and `shell.ended`. Answered once it has started; an interrupt stops it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellRun {
    pub session: SessionId,
    pub command: String,
}

impl Method for ShellRun {
    type Service = Control;
    const NAME: &'static str = "session.shell";
    type Output = ShellRunning;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellRunning {
    pub id: String,
}

/// Moves the session's current folder, inside its project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSetDir {
    pub session: SessionId,
    pub dir: String,
}

impl Method for SessionSetDir {
    type Service = Control;
    const NAME: &'static str = "session.set_dir";
    type Output = SessionInfo;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInterrupt {
    pub session: SessionId,
}

/// Summarizes the session's conversation so far, once the turn running ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCompact {
    pub session: SessionId,
}

impl Method for SessionCompact {
    type Service = Control;
    const NAME: &'static str = "session.compact";
    type Output = InputSent;
}

impl Method for SessionInterrupt {
    type Service = Control;
    const NAME: &'static str = "session.interrupt";
    type Output = Done;
}

/// How a sent message is delivered (docs/architecture/agent-loop.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SendMode {
    /// After the agent fully stops, as a new turn.
    Queue,
    /// At the next safe point inside the current turn.
    Steer,
    /// Interrupt the running turn and deliver it immediately.
    Now,
}

/// Adds a message to a session's inbox, or delivers it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSend {
    pub session: SessionId,
    pub text: String,
    /// Images stored with `blob.put`.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    pub mode: SendMode,
}

impl Method for InputSend {
    type Service = Control;
    const NAME: &'static str = "input.send";
    type Output = InputSent;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSent {
    pub id: InputId,
}

/// Changes a waiting message's text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputEdit {
    pub session: SessionId,
    pub id: InputId,
    pub text: String,
}

impl Method for InputEdit {
    type Service = Control;
    const NAME: &'static str = "input.edit";
    type Output = Done;
}

/// Switches a waiting message between queue and steer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSetMode {
    pub session: SessionId,
    pub id: InputId,
    pub mode: InputMode,
}

impl Method for InputSetMode {
    type Service = Control;
    const NAME: &'static str = "input.set_mode";
    type Output = Done;
}

/// Removes a waiting message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputCancel {
    pub session: SessionId,
    pub id: InputId,
}

impl Method for InputCancel {
    type Service = Control;
    const NAME: &'static str = "input.cancel";
    type Output = Done;
}

/// Allows or declines a tool call waiting for approval; the first answer wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionAnswer {
    pub session: SessionId,
    pub id: PromptId,
    pub answer: Answer,
}

impl Method for PermissionAnswer {
    type Service = Control;
    const NAME: &'static str = "permission.answer";
    type Output = Done;
}

/// Answers the agent's questions; the first reply wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnswer {
    pub session: SessionId,
    pub id: PromptId,
    pub reply: QuestionReply,
}

impl Method for QuestionAnswer {
    type Service = Control;
    const NAME: &'static str = "question.answer";
    type Output = Done;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_event_reads_back_as_written() {
        for event in [
            SessionEvent::Created {
                title: Some("t".into()),
                working_dir: "/w".into(),
            },
            SessionEvent::Renamed { title: None },
            SessionEvent::Archived,
            SessionEvent::Unarchived,
            SessionEvent::InputAdded {
                item: InboxItem {
                    id: Uuid::nil(),
                    text: "hi".into(),
                    attachments: Vec::new(),
                    mode: InputMode::Steer,
                    kind: InputKind::Notice,
                },
            },
            SessionEvent::InputEdited {
                id: Uuid::nil(),
                text: "hello".into(),
            },
            SessionEvent::InputModeChanged {
                id: Uuid::nil(),
                mode: InputMode::Queue,
            },
            SessionEvent::InputCancelled { id: Uuid::nil() },
            SessionEvent::InputDelivered {
                id: Uuid::nil(),
                text: "hello".into(),
                attachments: Vec::new(),
                mode: InputMode::Queue,
                kind: InputKind::Message,
            },
            SessionEvent::CurrentDirChanged {
                dir: "/w/src".into(),
            },
            SessionEvent::TurnStarted {
                model: "m".into(),
                reasoning: Some("high".into()),
            },
            SessionEvent::ResponseStarted { model: "m".into() },
            SessionEvent::BlockCompleted {
                index: 0,
                block: Block::text("hi"),
            },
            SessionEvent::ResponseCompleted {
                stop: StopReason::EndTurn,
                usage: Usage::default(),
            },
            SessionEvent::ResponseAborted {
                reason: AbortReason::Interrupted,
            },
            SessionEvent::ToolResult {
                tool_use_id: "t".into(),
                content: vec![Block::text("ok")],
                is_error: false,
            },
            SessionEvent::TurnEnded {
                outcome: TurnOutcome::Failed {
                    message: "no credential".into(),
                },
            },
            SessionEvent::PermissionRequested {
                id: Uuid::nil(),
                tool_use_id: "t".into(),
                tool: "Bash".into(),
                detail: "cargo build".into(),
                reason: "run `cargo build`".into(),
                suggestions: vec!["Bash(cargo build *)".into()],
            },
            SessionEvent::PermissionReviewed {
                tool_use_id: "t".into(),
                tool: "Bash".into(),
                detail: "cargo build".into(),
                verdict: Verdict::Deny {
                    risk: Risk::High,
                    reason: "not asked for".into(),
                },
                model: "anthropic/claude-sonnet-5".into(),
            },
            SessionEvent::PermissionAnswered {
                id: Uuid::nil(),
                answer: Answer::Allow {
                    remember: Some(Remember {
                        rules: vec!["Bash(cargo build *)".into()],
                        scope: GrantScope::Project,
                    }),
                },
            },
            SessionEvent::TaskChanged {
                task: Task {
                    id: "2".into(),
                    subject: "Run the tests".into(),
                    description: "All of them".into(),
                    active_form: Some("Running the tests".into()),
                    status: TaskStatus::InProgress,
                    blocks: vec!["3".into()],
                    blocked_by: vec!["1".into()],
                },
            },
            SessionEvent::TaskDeleted { id: "2".into() },
            SessionEvent::Compacted {
                summary: "Asked for a parser; it's written and tested.".into(),
                raw: None,
                usage: Usage::default(),
            },
            SessionEvent::ContextUpdated {
                sections: BTreeMap::from([("date".into(), "Today is 2026-12-06.".into())]),
                text: "Context update:\n\nToday is 2026-12-06.".into(),
            },
            SessionEvent::QuestionAsked {
                id: Uuid::nil(),
                tool_use_id: "t".into(),
                questions: vec![Question {
                    question: "Which database?".into(),
                    header: "Database".into(),
                    options: vec![QuestionOption {
                        label: "SQLite".into(),
                        description: "One file".into(),
                        preview: Some("rusqlite".into()),
                    }],
                    multi_select: false,
                }],
            },
            SessionEvent::QuestionAnswered {
                id: Uuid::nil(),
                reply: QuestionReply::Answered {
                    answers: vec!["SQLite".into()],
                },
            },
        ] {
            let (kind, version, payload) = event.encode().unwrap();
            assert!(payload.get("type").is_none(), "type is stored separately");
            assert_eq!(
                SessionEvent::decode(&kind, version, payload).unwrap(),
                event
            );
        }
    }

    #[test]
    fn a_stored_event_this_build_cant_read_is_an_error_not_a_guess() {
        assert!(matches!(
            SessionEvent::decode("session.renamed", 7, json!({})),
            Err(EventDecodeError::Version { .. })
        ));
        assert!(matches!(
            SessionEvent::decode("session.teleported", 1, json!({})),
            Err(EventDecodeError::UnknownType(_))
        ));
    }

    #[test]
    fn an_old_client_reads_a_newer_daemons_events_as_unknown() {
        let record = json!({"session": Uuid::nil(), "seq": 1, "id": Uuid::nil(), "ts": 0,
                            "event": {"type": "tool.called", "name": "Bash"}});
        let parsed: EventRecord = serde_json::from_value(record).unwrap();
        assert_eq!(parsed.event, SessionEvent::Unknown);

        let item: SubscriptionItem =
            serde_json::from_value(json!({"item": "partial_snapshot", "text": "hi"})).unwrap();
        assert_eq!(item, SubscriptionItem::Unknown);
    }

    /// Clients of other versions read these.
    #[test]
    fn subscription_items_keep_their_wire_shape() {
        let snapshot = SubscriptionItem::Snapshot {
            response: 7,
            blocks: vec![LiveBlock {
                index: 0,
                kind: LiveKind::ToolInput,
                tool: Some(LiveTool {
                    id: "t1".into(),
                    name: "Bash".into(),
                }),
                text: "{\"comm".into(),
                delta_seq: 2,
            }],
        };
        let delta = SubscriptionItem::Delta {
            response: 7,
            index: 1,
            text: "he".into(),
            delta_seq: 3,
        };

        assert_eq!(
            serde_json::to_value(SubscriptionItem::CaughtUp { seq: 4 }).unwrap(),
            json!({"item": "caught_up", "seq": 4})
        );
        assert_eq!(
            serde_json::to_value(delta).unwrap(),
            json!({"item": "delta", "response": 7, "index": 1, "text": "he", "delta_seq": 3})
        );
        let text = serde_json::to_string(&snapshot).unwrap();
        assert_eq!(
            serde_json::from_str::<SubscriptionItem>(&text).unwrap(),
            snapshot
        );
    }
}
