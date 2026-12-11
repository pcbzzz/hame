//! Building the model's view of a session from its events.
//!
//! Events hold facts; the words the model sees for them (steers, interrupts, cut-offs) are
//! rendered here, following Claude Code's conventions in our own wording (see
//! docs/architecture/agent-loop.md). The same events always build the same messages, so a
//! growing conversation keeps an identical prefix for the prompt cache.

use std::collections::{HashMap, HashSet};

use hame_proto::control::session::{
    AbortReason, Answer, InputKind, InputMode, PromptId, QuestionReply, SessionEvent, ShellEnd,
    TurnOutcome, Verdict,
};
use hame_proto::conversation::{Block, Message, Role, StopReason};

use crate::tools::INTERRUPTED_TOOL;

/// Wraps a message the user sent while the agent was working.
pub(crate) fn steer_text(text: &str) -> String {
    format!(
        "The user sent this message while you were working:\n{text}\n\nThis is how messages \
         sent mid-turn reach you: inside the running turn, alongside the latest tool results, \
         rather than as a new turn. Take it into account as you continue."
    )
}

/// A person's `!` command and its output, as the model is told it.
fn shell_text(command: &str, output: &str, lines_left: u64, end: &ShellEnd) -> String {
    let mut shown = format!("$ {command}");
    let output = output.trim_end_matches('\n');
    if !output.is_empty() {
        shown = format!("{shown}\n{output}");
    }
    if lines_left > 0 {
        shown = format!("{shown}\n[{lines_left} more lines not shown]");
    }
    let how = match end {
        ShellEnd::Exited { code: Some(0), .. }
        | ShellEnd::Exited {
            code: None,
            signal: None,
        } => String::new(),
        ShellEnd::Exited {
            code: Some(code), ..
        } => format!("\nIt exited with code {code}."),
        ShellEnd::Exited {
            signal: Some(signal),
            ..
        } => {
            format!("\nIt was ended by signal {signal}.")
        }
        ShellEnd::Interrupted => "\nThe user stopped it.".to_string(),
        ShellEnd::TimedOut => "\nIt was stopped at the time limit.".to_string(),
        ShellEnd::Lost => "\nIt was lost: the process supervisor stopped while it ran.".to_string(),
        ShellEnd::Failed { message } => format!("\nIt couldn't start: {message}"),
    };

    format!(
        "The user ran this command in the session's shell:\n<user-shell>\n{shown}\n</user-shell>{how}"
    )
}

/// The note added after an interrupted turn.
const INTERRUPTED_TURN: &str = "[The user interrupted the request]";

/// The note after a response was cut off by the output token limit.
const CUT_OFF: &str = "Output token limit reached. Resume directly where you stopped, without \
     apologizing or recapping what you were doing.";

/// What the model is told in place of the conversation a compaction summarized.
fn summary_text(summary: &str) -> String {
    format!(
        "This session continues from an earlier part of the conversation, which was \
         summarized to save space. The summary:\n<summary>\n{summary}\n</summary>\n\nCarry on \
         from where it leaves off, without recapping it."
    )
}

/// The note after a response was cut off while still reasoning.
const CUT_OFF_REASONING: &str = "Output token limit reached while you were still reasoning, \
     before any text or tool call. That reasoning wasn't kept, so there's nothing to resume: \
     continue from the last message, and reach a text answer or tool call sooner.";

/// The messages for the next request: every delivered input, response and tool result,
/// in order.
pub(crate) fn messages<'a>(events: impl IntoIterator<Item = &'a SessionEvent>) -> Vec<Message> {
    let mut builder = Builder::default();
    for event in events {
        builder.event(event);
    }
    builder.finish()
}

#[derive(Default)]
struct Builder {
    messages: Vec<Message>,
    /// Blocks of the response being read, if one is open.
    response: Option<Vec<Block>>,
    /// Tool calls that have a result.
    answered: HashSet<String>,
    /// Whether a turn is running. A steer delivered outside one (it started the turn) is
    /// an ordinary message.
    in_turn: bool,
    /// Running `!` commands, by id.
    shells: HashMap<String, String>,
    /// Ended `!` commands, carried by the next delivered message so they never land
    /// between a tool call and its result.
    shell_runs: Vec<Block>,
}

impl Builder {
    fn event(&mut self, event: &SessionEvent) {
        match event {
            SessionEvent::InputDelivered {
                kind: InputKind::Compact,
                ..
            } => {}
            SessionEvent::InputDelivered {
                text,
                attachments,
                mode,
                kind,
                ..
            } => {
                let text = match (kind, mode) {
                    (InputKind::Message, InputMode::Steer) if self.in_turn => steer_text(text),
                    _ => text.clone(),
                };
                let images = attachments.iter().map(|attachment| Block::Image {
                    attachment: attachment.clone(),
                });
                let shell_runs = std::mem::take(&mut self.shell_runs);
                let blocks = shell_runs
                    .into_iter()
                    .chain(images)
                    .chain([Block::text(text)]);
                self.push(Role::User, blocks.collect());
            }
            SessionEvent::ShellStarted { id, command } => {
                self.shells.insert(id.clone(), command.clone());
            }
            SessionEvent::ShellEnded {
                id,
                output,
                lines_left,
                end,
            } => {
                if let Some(command) = self.shells.remove(id) {
                    let text = shell_text(&command, output, *lines_left, end);
                    self.shell_runs.push(Block::text(text));
                }
            }
            SessionEvent::ResponseStarted { .. } => self.response = Some(Vec::new()),
            SessionEvent::BlockCompleted { block, .. } => {
                if let Some(blocks) = &mut self.response {
                    blocks.push(block.clone());
                }
            }
            SessionEvent::ResponseCompleted { stop, .. } => {
                let Some(mut blocks) = self.response.take() else {
                    return;
                };
                let cut_off = matches!(stop, StopReason::MaxTokens);
                if cut_off || matches!(stop, StopReason::Refusal { .. }) {
                    // Calls from a cut-off or refused response never run.
                    blocks.retain(|b| !matches!(b, Block::ToolUse { .. }));
                }
                let produced_output = blocks
                    .iter()
                    .any(|b| matches!(b, Block::Text { .. } | Block::ToolUse { .. }));
                self.push(Role::Assistant, blocks);
                if cut_off {
                    let note = if produced_output {
                        CUT_OFF
                    } else {
                        CUT_OFF_REASONING
                    };
                    self.push(Role::User, vec![Block::text(note)]);
                }
            }
            SessionEvent::ResponseAborted { reason } => {
                let Some(blocks) = self.response.take() else {
                    return;
                };
                match reason {
                    // What was completed before the stop stays, so the model knows what it
                    // already said and did.
                    AbortReason::Interrupted | AbortReason::Restart => {
                        self.push(Role::Assistant, blocks);
                    }
                    // A failed request is retried as if it never happened.
                    AbortReason::Error => {}
                }
            }
            SessionEvent::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => {
                self.answered.insert(tool_use_id.clone());
                self.push(
                    Role::User,
                    vec![Block::ToolResult {
                        tool_use_id: tool_use_id.clone(),
                        content: content.clone(),
                        is_error: *is_error,
                    }],
                );
            }
            SessionEvent::ContextUpdated { text, .. } => {
                self.push(Role::User, vec![Block::text(text.clone())]);
            }
            // Ended `!` commands not yet carried by a message stay pending: the summary
            // didn't see them.
            SessionEvent::Compacted { summary, .. } => {
                self.messages.clear();
                self.push(Role::User, vec![Block::text(summary_text(summary))]);
            }
            SessionEvent::TurnStarted { .. } => self.in_turn = true,
            SessionEvent::TurnEnded { outcome } => {
                self.in_turn = false;
                if *outcome == TurnOutcome::Interrupted {
                    self.push(Role::User, vec![Block::text(INTERRUPTED_TURN)]);
                }
            }
            SessionEvent::Created { .. }
            | SessionEvent::TaskChanged { .. }
            | SessionEvent::TaskDeleted { .. }
            | SessionEvent::QuestionAsked { .. }
            | SessionEvent::QuestionAnswered { .. }
            | SessionEvent::CurrentDirChanged { .. }
            | SessionEvent::SettingsChanged { .. }
            | SessionEvent::Renamed { .. }
            | SessionEvent::Archived
            | SessionEvent::Unarchived
            | SessionEvent::InputAdded { .. }
            | SessionEvent::InputEdited { .. }
            | SessionEvent::InputModeChanged { .. }
            | SessionEvent::InputCancelled { .. }
            | SessionEvent::PermissionRequested { .. }
            | SessionEvent::PermissionAnswered { .. }
            | SessionEvent::PermissionReviewed { .. }
            | SessionEvent::Unknown => {}
        }
    }

    /// Appends blocks, merging with the previous message when it has the same role.
    fn push(&mut self, role: Role, blocks: Vec<Block>) {
        if blocks.is_empty() {
            return;
        }
        match self.messages.last_mut() {
            Some(last) if last.role == role => last.content.extend(blocks),
            _ => self.messages.push(Message {
                role,
                content: blocks,
            }),
        }
    }

    fn finish(mut self) -> Vec<Message> {
        // Every tool call needs a result before anything else. Events normally record one
        // for each; this keeps the request valid if they don't.
        let mut fixed = Vec::with_capacity(self.messages.len());
        let mut messages = std::mem::take(&mut self.messages).into_iter().peekable();
        while let Some(message) = messages.next() {
            let missing: Vec<String> = match message.role {
                Role::Assistant => message
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        Block::ToolUse { id, .. } if !self.answered.contains(id) => {
                            Some(id.clone())
                        }
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            };
            fixed.push(message);
            if missing.is_empty() {
                continue;
            }
            let results: Vec<Block> = missing
                .into_iter()
                .map(|id| Block::ToolResult {
                    tool_use_id: id,
                    content: vec![Block::text(INTERRUPTED_TOOL)],
                    is_error: true,
                })
                .collect();
            match messages.peek_mut() {
                Some(next) if next.role == Role::User => {
                    let mut content = results;
                    content.append(&mut next.content);
                    next.content = content;
                }
                _ => fixed.push(Message {
                    role: Role::User,
                    content: results,
                }),
            }
        }
        // Tool results must come first in a user message.
        for message in &mut fixed {
            if message.role == Role::User {
                message
                    .content
                    .sort_by_key(|b| !matches!(b, Block::ToolResult { .. }));
            }
        }
        fixed
    }
}

/// The conversation's size in tokens after its last response, what that response read
/// and wrote, which the next request carries. `None` when nothing has been said since the
/// last compaction.
pub(crate) fn size<'a>(events: impl IntoIterator<Item = &'a SessionEvent>) -> Option<u64> {
    let mut size = None;
    for event in events {
        match event {
            SessionEvent::ResponseCompleted { usage, .. } => {
                size = Some(
                    usage.input_tokens
                        + usage.cache_read_tokens
                        + usage.cache_write_tokens
                        + usage.output_tokens,
                );
            }
            SessionEvent::Compacted { .. } => size = None,
            _ => {}
        }
    }

    size
}

/// Whether the open turn is a compaction asked for with `session.compact`, and if so
/// whether its summary is recorded. `None` when no such turn is open.
pub(crate) fn open_compaction<'a>(
    events: impl IntoIterator<Item = &'a SessionEvent>,
) -> Option<bool> {
    let (mut asked, mut open) = (false, None);
    for event in events {
        match event {
            SessionEvent::InputDelivered { kind, .. } => asked = *kind == InputKind::Compact,
            SessionEvent::TurnStarted { .. } => open = asked.then_some(false),
            SessionEvent::Compacted { .. } if open.is_some() => open = Some(true),
            SessionEvent::TurnEnded { .. } => open = None,
            _ => {}
        }
    }

    open
}

/// What a turn left unfinished, for recovering after a daemon stop: whether a response
/// is still open, and tool calls without results.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Unfinished {
    pub response: bool,
    pub tool_calls: Vec<String>,
}

impl Unfinished {
    pub(crate) fn of<'a>(events: impl IntoIterator<Item = &'a SessionEvent>) -> Self {
        let mut open = Self::default();
        let mut answered = HashSet::new();
        let mut calls = Vec::new();
        for event in events {
            match event {
                SessionEvent::TurnStarted { .. } => {
                    open = Self::default();
                    answered.clear();
                    calls.clear();
                }
                SessionEvent::ResponseStarted { .. } => open.response = true,
                SessionEvent::ResponseCompleted { stop, .. } => {
                    open.response = false;
                    if matches!(stop, StopReason::MaxTokens | StopReason::Refusal { .. }) {
                        // Those calls are dropped, not run.
                        calls.retain(|(_, from_open)| !from_open);
                    }
                    for call in &mut calls {
                        call.1 = false;
                    }
                }
                SessionEvent::ResponseAborted { reason } => {
                    open.response = false;
                    if *reason == AbortReason::Error {
                        calls.retain(|(_, from_open)| !from_open);
                    }
                    for call in &mut calls {
                        call.1 = false;
                    }
                }
                SessionEvent::BlockCompleted {
                    block: Block::ToolUse { id, .. },
                    ..
                } => calls.push((id.clone(), true)),
                SessionEvent::ToolResult { tool_use_id, .. } => {
                    answered.insert(tool_use_id.clone());
                }
                _ => {}
            }
        }
        open.tool_calls = calls
            .into_iter()
            .map(|(id, _)| id)
            .filter(|id| !answered.contains(id))
            .collect();
        open
    }
}

/// Where a turn paused by a restart stands, for continuing it.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Paused {
    /// The last response's blocks, when some of its tool calls haven't run yet.
    pub batch: Option<Vec<Block>>,
    pub prior: Prior,
}

/// What's already settled in a paused batch of tool calls.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Prior {
    /// Whether the batch is continuing after a restart; calls may have started already.
    pub resumed: bool,
    /// Calls with a result.
    pub done: HashSet<String>,
    /// Calls a person or the reviewer allowed.
    pub allowed: HashSet<String>,
    /// The prompt left waiting for an answer, and its call.
    pub prompt: Option<(PromptId, String)>,
    /// Questions a person answered, by call.
    pub answered: HashMap<String, Vec<String>>,
    /// The questions left waiting for a reply, and their call.
    pub question: Option<(PromptId, String)>,
}

impl Paused {
    /// `None` when no turn is open.
    pub(crate) fn of<'a>(events: impl IntoIterator<Item = &'a SessionEvent>) -> Option<Self> {
        let mut open = false;
        let mut paused = Self::default();
        let mut blocks = Vec::new();
        let mut prompts = HashMap::new();
        let mut questions = HashMap::new();
        for event in events {
            match event {
                SessionEvent::TurnStarted { .. } => {
                    open = true;
                    paused = Self::default();
                    prompts.clear();
                    questions.clear();
                }
                SessionEvent::TurnEnded { .. } => open = false,
                SessionEvent::ResponseStarted { .. } => {
                    blocks.clear();
                    paused.batch = None;
                }
                SessionEvent::BlockCompleted { block, .. } => blocks.push(block.clone()),
                SessionEvent::ResponseCompleted {
                    stop: StopReason::ToolUse,
                    ..
                } => paused.batch = Some(std::mem::take(&mut blocks)),
                SessionEvent::ResponseCompleted { .. } | SessionEvent::ResponseAborted { .. } => {
                    paused.batch = None;
                }
                SessionEvent::ToolResult { tool_use_id, .. } => {
                    paused.prior.done.insert(tool_use_id.clone());
                }
                SessionEvent::PermissionRequested {
                    id, tool_use_id, ..
                } => {
                    prompts.insert(*id, tool_use_id.clone());
                }
                SessionEvent::PermissionAnswered { id, answer } => {
                    if let Some(call) = prompts.remove(id)
                        && matches!(answer, Answer::Allow { .. })
                    {
                        paused.prior.allowed.insert(call);
                    }
                }
                SessionEvent::PermissionReviewed {
                    tool_use_id,
                    verdict: Verdict::Allow { .. },
                    ..
                } => {
                    paused.prior.allowed.insert(tool_use_id.clone());
                }
                SessionEvent::QuestionAsked {
                    id, tool_use_id, ..
                } => {
                    questions.insert(*id, tool_use_id.clone());
                }
                SessionEvent::QuestionAnswered { id, reply } => {
                    if let Some(call) = questions.remove(id)
                        && let QuestionReply::Answered { answers } = reply
                    {
                        paused.prior.answered.insert(call, answers.clone());
                    }
                }
                _ => {}
            }
        }
        if !open {
            return None;
        }

        let done = &paused.prior.done;
        let ran_all = paused.batch.as_ref().is_some_and(|blocks| {
            blocks.iter().all(|b| match b {
                Block::ToolUse { id, .. } => done.contains(id),
                _ => true,
            })
        });
        if ran_all {
            paused.batch = None;
        }
        paused.prior.prompt = prompts.into_iter().find(|(_, call)| !done.contains(call));
        paused.prior.question = questions.into_iter().find(|(_, call)| !done.contains(call));
        paused.prior.resumed = true;

        Some(paused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hame_proto::conversation::Usage;
    use serde_json::json;
    use uuid::Uuid;

    fn delivered(text: &str, mode: InputMode) -> SessionEvent {
        SessionEvent::InputDelivered {
            id: Uuid::nil(),
            text: text.into(),
            attachments: Vec::new(),
            mode,
            kind: InputKind::Message,
        }
    }

    fn turn_started() -> SessionEvent {
        SessionEvent::TurnStarted {
            model: "m".into(),
            reasoning: None,
        }
    }

    #[test]
    fn a_steer_that_starts_a_turn_is_an_ordinary_message() {
        let events = [delivered("hi", InputMode::Steer), turn_started()];
        assert_eq!(texts(&messages(&events)[0]), ["hi"]);
    }

    fn started() -> SessionEvent {
        SessionEvent::ResponseStarted { model: "m".into() }
    }

    fn block(index: usize, block: Block) -> SessionEvent {
        SessionEvent::BlockCompleted { index, block }
    }

    fn completed(stop: StopReason) -> SessionEvent {
        SessionEvent::ResponseCompleted {
            stop,
            usage: Usage::default(),
        }
    }

    fn tool_use(id: &str) -> Block {
        Block::ToolUse {
            id: id.into(),
            name: "Echo".into(),
            input: json!({}),
            complete: true,
            raw: None,
        }
    }

    fn result(id: &str, text: &str) -> SessionEvent {
        SessionEvent::ToolResult {
            tool_use_id: id.into(),
            content: vec![Block::text(text)],
            is_error: false,
        }
    }

    fn texts(message: &Message) -> Vec<String> {
        message
            .content
            .iter()
            .map(|b| match b {
                Block::Text { text, .. } => text.clone(),
                Block::ToolUse { id, .. } => format!("use:{id}"),
                Block::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => format!("result:{tool_use_id}:{}", texts_of(content)),
                other => format!("{other:?}"),
            })
            .collect()
    }

    fn texts_of(blocks: &[Block]) -> String {
        blocks
            .iter()
            .filter_map(|b| match b {
                Block::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_shell_commands_output_waits_for_the_next_message_instead_of_splitting_a_tool_call_from_its_result()
     {
        let events = [
            delivered("go", InputMode::Queue),
            turn_started(),
            started(),
            block(0, tool_use("a")),
            completed(StopReason::ToolUse),
            SessionEvent::ShellStarted {
                id: "s".into(),
                command: "ls".into(),
            },
            SessionEvent::ShellEnded {
                id: "s".into(),
                output: "file\n".into(),
                lines_left: 0,
                end: ShellEnd::Exited {
                    code: Some(0),
                    signal: None,
                },
            },
            result("a", "done"),
            delivered("more", InputMode::Steer),
        ];

        let messages = messages(&events);

        assert_eq!(messages.len(), 3);
        let after_call = texts(&messages[2]);
        assert_eq!(after_call[0], "result:a:done");
        assert!(after_call[1].contains("$ ls\nfile"), "{after_call:?}");
        assert!(after_call[2].contains("more"), "{after_call:?}");
    }

    #[test]
    fn a_tool_round_trip_with_a_steer() {
        let events = [
            delivered("list files", InputMode::Queue),
            turn_started(),
            started(),
            block(0, Block::text("Looking.")),
            block(1, tool_use("a")),
            block(2, tool_use("b")),
            completed(StopReason::ToolUse),
            result("b", "B"),
            result("a", "A"),
            delivered("only .rs please", InputMode::Steer),
            started(),
            block(0, Block::text("Done.")),
            completed(StopReason::EndTurn),
        ];
        let messages = messages(&events);
        let roles: Vec<Role> = messages.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            [Role::User, Role::Assistant, Role::User, Role::Assistant]
        );
        assert_eq!(texts(&messages[1]), ["Looking.", "use:a", "use:b"]);
        // Results first (in the order they finished), then the steer, wrapped.
        let user = texts(&messages[2]);
        assert_eq!(user[..2], ["result:b:B", "result:a:A"]);
        assert!(user[2].contains("while you were working:\nonly .rs please"));
    }

    #[test]
    fn interrupts_keep_what_was_said_and_answer_open_calls() {
        let events = [
            delivered("go", InputMode::Queue),
            started(),
            block(0, Block::text("Starting")),
            block(1, tool_use("a")),
            completed(StopReason::ToolUse),
            SessionEvent::ToolResult {
                tool_use_id: "a".into(),
                content: vec![Block::text(INTERRUPTED_TOOL)],
                is_error: true,
            },
            SessionEvent::TurnEnded {
                outcome: TurnOutcome::Interrupted,
            },
            delivered("never mind", InputMode::Queue),
        ];
        let messages = messages(&events);
        assert_eq!(messages.len(), 3);
        let last = texts(&messages[2]);
        assert_eq!(
            last,
            [
                format!("result:a:{INTERRUPTED_TOOL}"),
                INTERRUPTED_TURN.to_string(),
                "never mind".to_string()
            ]
        );
    }

    #[test]
    fn aborted_responses() {
        // Interrupted mid-response: completed blocks stay. A failed attempt vanishes.
        let events = [
            delivered("go", InputMode::Queue),
            started(),
            block(0, Block::text("partial answer")),
            SessionEvent::ResponseAborted {
                reason: AbortReason::Error,
            },
            started(),
            block(0, Block::text("half")),
            block(1, tool_use("x")),
            SessionEvent::ResponseAborted {
                reason: AbortReason::Interrupted,
            },
        ];
        let messages = messages(&events);
        assert_eq!(messages.len(), 3);
        assert_eq!(texts(&messages[1]), ["half", "use:x"]);
        // The call that never ran still gets a result, so the history stays valid.
        assert_eq!(
            texts(&messages[2]),
            [format!("result:x:{INTERRUPTED_TOOL}")]
        );
    }

    #[test]
    fn cut_off_responses_drop_their_calls_and_ask_to_resume() {
        let reasoning = Block::Reasoning {
            summary: None,
            raw: hame_proto::conversation::Raw {
                api: hame_proto::conversation::ApiFormat::AnthropicMessages,
                provider: "p".into(),
                model: "m".into(),
                json: json!({"type": "thinking"}),
            },
        };
        let events = [
            delivered("write it", InputMode::Queue),
            started(),
            block(0, Block::text("Here goes")),
            block(1, tool_use("cut")),
            completed(StopReason::MaxTokens),
            started(),
            block(0, reasoning),
            completed(StopReason::MaxTokens),
        ];
        let messages = messages(&events);
        assert_eq!(texts(&messages[1]), ["Here goes"]);
        assert_eq!(texts(&messages[2]), [CUT_OFF]);
        assert_eq!(texts(&messages[4]), [CUT_OFF_REASONING]);
        assert_eq!(Unfinished::of(&events), Unfinished::default());
    }

    #[test]
    fn unfinished_work_after_a_stop() {
        let mid_tools = [
            SessionEvent::TurnStarted {
                model: "m".into(),
                reasoning: None,
            },
            delivered("go", InputMode::Queue),
            started(),
            block(0, tool_use("a")),
            block(1, tool_use("b")),
            completed(StopReason::ToolUse),
            result("a", "A"),
        ];
        assert_eq!(
            Unfinished::of(&mid_tools),
            Unfinished {
                response: false,
                tool_calls: vec!["b".into()]
            }
        );

        let mid_response = [
            SessionEvent::TurnStarted {
                model: "m".into(),
                reasoning: None,
            },
            delivered("go", InputMode::Queue),
            started(),
            block(0, tool_use("c")),
        ];
        assert_eq!(
            Unfinished::of(&mid_response),
            Unfinished {
                response: true,
                tool_calls: vec!["c".into()]
            }
        );
    }
}
