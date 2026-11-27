//! Sessions and their events.
//!
//! Events are stored as `(type, version, payload)`. Reading always produces the current
//! version: older versions are upgraded on read by a chain of pure functions, and stored
//! rows are never rewritten (see docs/architecture/event-log.md).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::conversation::{Block, StopReason, Usage};

pub type SessionId = Uuid;
pub type EventId = Uuid;
/// Position of an event within its session: 1, 2, 3, ... with no gaps.
pub type Seq = u64;
/// An inbox item.
pub type InputId = Uuid;
/// A permission prompt.
pub type PromptId = Uuid;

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

/// A message waiting in a session's inbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItem {
    pub id: InputId,
    pub text: String,
    pub mode: InputMode,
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PermissionAnswer {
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

/// Why a response stopped before it finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbortReason {
    /// The user interrupted. Completed blocks stay in the conversation.
    Interrupted,
    /// The daemon stopped mid-response. Completed blocks stay in the conversation.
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
    /// The user interrupted it, or the daemon stopped during it.
    Interrupted,
    /// It couldn't continue; `message` says why.
    Failed { message: String },
}

/// Current state of a session, derived from its events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub title: Option<String>,
    pub working_dir: Option<String>,
    /// Milliseconds since the Unix epoch.
    pub created_at: i64,
    pub archived: bool,
    /// The `seq` of the session's newest event.
    pub last_seq: Seq,
    #[serde(default)]
    pub state: SessionState,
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

/// Everything that can happen in a session. Later systems add variants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum SessionEvent {
    #[serde(rename = "session.created")]
    Created {
        title: Option<String>,
        working_dir: Option<String>,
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
        mode: InputMode,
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
    PermissionAnswered {
        id: PromptId,
        answer: PermissionAnswer,
    },
    /// An event type from a newer daemon that this build doesn't know.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventDecodeError {
    #[error("event type `{0}` is unknown")]
    UnknownType(String),
    #[error("event `{kind}` version {version} is newer than this build supports ({current})")]
    TooNew {
        kind: String,
        version: u32,
        current: u32,
    },
    #[error("event `{kind}` v{version} has no upgrade path")]
    NoUpgrade { kind: String, version: u32 },
    #[error("invalid `{kind}` payload: {message}")]
    Invalid { kind: String, message: String },
}

/// Upgrades a payload of `kind` at `from_version` to `from_version + 1`.
pub type Upcaster = fn(Value) -> Result<Value, String>;

/// One step in an event type's upgrade chain.
#[derive(Debug, Clone, Copy)]
pub struct UpcastStep {
    pub kind: &'static str,
    pub from_version: u32,
    pub upcast: Upcaster,
}

/// Upgrade steps for stored events. Empty while every type is at version 1; a type that
/// changes shape gets a step here instead of a migration of stored rows.
pub const UPCASTS: &[UpcastStep] = &[];

impl SessionEvent {
    /// The stored type name, e.g. `session.renamed`. `None` for [`SessionEvent::Unknown`].
    pub fn kind(&self) -> Option<&'static str> {
        Some(match self {
            SessionEvent::Created { .. } => "session.created",
            SessionEvent::Renamed { .. } => "session.renamed",
            SessionEvent::Archived => "session.archived",
            SessionEvent::Unarchived => "session.unarchived",
            SessionEvent::InputAdded { .. } => "input.added",
            SessionEvent::InputEdited { .. } => "input.edited",
            SessionEvent::InputModeChanged { .. } => "input.mode_changed",
            SessionEvent::InputCancelled { .. } => "input.cancelled",
            SessionEvent::InputDelivered { .. } => "input.delivered",
            SessionEvent::TurnStarted { .. } => "turn.started",
            SessionEvent::ResponseStarted { .. } => "response.started",
            SessionEvent::BlockCompleted { .. } => "block.completed",
            SessionEvent::ResponseCompleted { .. } => "response.completed",
            SessionEvent::ResponseAborted { .. } => "response.aborted",
            SessionEvent::ToolResult { .. } => "tool.result",
            SessionEvent::TurnEnded { .. } => "turn.ended",
            SessionEvent::PermissionRequested { .. } => "permission.requested",
            SessionEvent::PermissionAnswered { .. } => "permission.answered",
            SessionEvent::Unknown => return None,
        })
    }

    /// The current schema version of each known type.
    pub fn current_version(kind: &str) -> Option<u32> {
        match kind {
            "session.created"
            | "session.renamed"
            | "session.archived"
            | "session.unarchived"
            | "input.added"
            | "input.edited"
            | "input.mode_changed"
            | "input.cancelled"
            | "input.delivered"
            | "turn.started"
            | "response.started"
            | "block.completed"
            | "response.completed"
            | "response.aborted"
            | "tool.result"
            | "turn.ended"
            | "permission.requested"
            | "permission.answered" => Some(1),
            _ => None,
        }
    }

    /// Splits an event into `(type, version, payload)` for storage.
    pub fn encode(&self) -> Option<(&'static str, u32, Value)> {
        let kind = self.kind()?;
        let mut value = serde_json::to_value(self).ok()?;
        if let Value::Object(map) = &mut value {
            map.remove("type");
        }
        Some((kind, Self::current_version(kind)?, value))
    }

    /// Rebuilds an event from storage, upgrading old versions with [`UPCASTS`].
    pub fn decode(kind: &str, version: u32, payload: Value) -> Result<Self, EventDecodeError> {
        Self::decode_with(UPCASTS, kind, version, payload)
    }

    /// Like [`SessionEvent::decode`] with an explicit upgrade table.
    pub fn decode_with(
        upcasts: &[UpcastStep],
        kind: &str,
        mut version: u32,
        mut payload: Value,
    ) -> Result<Self, EventDecodeError> {
        let current = Self::current_version(kind)
            .ok_or_else(|| EventDecodeError::UnknownType(kind.to_string()))?;
        if version > current {
            return Err(EventDecodeError::TooNew {
                kind: kind.to_string(),
                version,
                current,
            });
        }
        while version < current {
            let step = upcasts
                .iter()
                .find(|s| s.kind == kind && s.from_version == version)
                .ok_or_else(|| EventDecodeError::NoUpgrade {
                    kind: kind.to_string(),
                    version,
                })?;
            payload = (step.upcast)(payload).map_err(|message| EventDecodeError::Invalid {
                kind: kind.to_string(),
                message,
            })?;
            version += 1;
        }
        let mut object = match payload {
            Value::Object(map) => map,
            Value::Null => serde_json::Map::new(),
            other => {
                return Err(EventDecodeError::Invalid {
                    kind: kind.to_string(),
                    message: format!("expected an object, got {other}"),
                });
            }
        };
        object.insert("type".into(), Value::String(kind.to_string()));
        serde_json::from_value(Value::Object(object)).map_err(|e| EventDecodeError::Invalid {
            kind: kind.to_string(),
            message: e.to_string(),
        })
    }
}

/// One item of a `session.subscribe` stream.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "item", rename_all = "snake_case")]
pub enum SubscriptionItem {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encode_decode_round_trip() {
        for event in [
            SessionEvent::Created {
                title: Some("t".into()),
                working_dir: Some("/w".into()),
            },
            SessionEvent::Renamed { title: None },
            SessionEvent::Archived,
            SessionEvent::Unarchived,
            SessionEvent::InputAdded {
                item: InboxItem {
                    id: Uuid::nil(),
                    text: "hi".into(),
                    mode: InputMode::Steer,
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
                mode: InputMode::Queue,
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
            SessionEvent::PermissionAnswered {
                id: Uuid::nil(),
                answer: PermissionAnswer::Allow {
                    remember: Some(Remember {
                        rules: vec!["Bash(cargo build *)".into()],
                        scope: GrantScope::Project,
                    }),
                },
            },
        ] {
            let (kind, version, payload) = event.encode().unwrap();
            assert!(payload.get("type").is_none(), "type is stored separately");
            assert_eq!(SessionEvent::decode(kind, version, payload).unwrap(), event);
        }
    }

    #[test]
    fn unit_events_store_an_empty_payload() {
        let (_, _, payload) = SessionEvent::Archived.encode().unwrap();
        assert_eq!(payload, json!({}));
        assert_eq!(
            SessionEvent::decode("session.archived", 1, Value::Null).unwrap(),
            SessionEvent::Archived
        );
    }

    #[test]
    fn old_versions_are_upgraded_on_read() {
        // A pretend history: `session.renamed` v0 called the field `name`.
        fn rename_name_to_title(mut v: Value) -> Result<Value, String> {
            let obj = v.as_object_mut().ok_or("not an object")?;
            let name = obj.remove("name").ok_or("missing name")?;
            obj.insert("title".into(), name);
            Ok(v)
        }
        let table = [UpcastStep {
            kind: "session.renamed",
            from_version: 0,
            upcast: rename_name_to_title,
        }];
        let event = SessionEvent::decode_with(&table, "session.renamed", 0, json!({"name": "old"}))
            .unwrap();
        assert_eq!(
            event,
            SessionEvent::Renamed {
                title: Some("old".into())
            }
        );

        let missing = SessionEvent::decode_with(&[], "session.renamed", 0, json!({"name": "old"}));
        assert!(matches!(missing, Err(EventDecodeError::NoUpgrade { .. })));
    }

    #[test]
    fn newer_or_unknown_stored_events_are_errors() {
        assert!(matches!(
            SessionEvent::decode("session.renamed", 7, json!({})),
            Err(EventDecodeError::TooNew { .. })
        ));
        assert!(matches!(
            SessionEvent::decode("session.teleported", 1, json!({})),
            Err(EventDecodeError::UnknownType(_))
        ));
    }

    #[test]
    fn clients_decode_unknown_types_and_items_as_unknown() {
        let record = json!({"session": Uuid::nil(), "seq": 1, "id": Uuid::nil(), "ts": 0,
                            "event": {"type": "tool.called", "name": "Bash"}});
        let parsed: EventRecord = serde_json::from_value(record).unwrap();
        assert_eq!(parsed.event, SessionEvent::Unknown);

        let item: SubscriptionItem =
            serde_json::from_value(json!({"item": "partial_snapshot", "text": "hi"})).unwrap();
        assert_eq!(item, SubscriptionItem::Unknown);
    }

    #[test]
    fn live_item_wire_shapes() {
        assert_eq!(
            serde_json::to_value(SubscriptionItem::Delta {
                response: 7,
                index: 1,
                text: "he".into(),
                delta_seq: 3,
            })
            .unwrap(),
            json!({"item": "delta", "response": 7, "index": 1, "text": "he", "delta_seq": 3})
        );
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
        let text = serde_json::to_string(&snapshot).unwrap();
        assert_eq!(
            serde_json::from_str::<SubscriptionItem>(&text).unwrap(),
            snapshot
        );
    }

    #[test]
    fn subscription_item_wire_shape() {
        assert_eq!(
            serde_json::to_value(SubscriptionItem::CaughtUp { seq: 4 }).unwrap(),
            json!({"item": "caught_up", "seq": 4})
        );
    }
}
