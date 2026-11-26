//! Sessions and their events.
//!
//! Events are stored as `(type, version, payload)`. Reading always produces the current
//! version: older versions are upgraded on read by a chain of pure functions, and stored
//! rows are never rewritten (see docs/architecture/event-log.md).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub type SessionId = Uuid;
pub type EventId = Uuid;
/// Position of an event within its session: 1, 2, 3, ... with no gaps.
pub type Seq = u64;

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
            SessionEvent::Unknown => return None,
        })
    }

    /// The current schema version of each known type.
    pub fn current_version(kind: &str) -> Option<u32> {
        match kind {
            "session.created" | "session.renamed" | "session.archived" | "session.unarchived" => {
                Some(1)
            }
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
    Event { record: EventRecord },
    /// Everything stored up to `seq` has been sent; what follows is live.
    CaughtUp { seq: Seq },
    /// An item kind from a newer daemon that this build doesn't know.
    #[serde(other)]
    Unknown,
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
    fn subscription_item_wire_shape() {
        assert_eq!(
            serde_json::to_value(SubscriptionItem::CaughtUp { seq: 4 }).unwrap(),
            json!({"item": "caught_up", "seq": 4})
        );
    }
}
