//! Live output: what's streaming right now, broadcast to subscribers and kept as a
//! snapshot for clients that join mid-response. Never stored (D72).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Mutex;

use hame_proto::control::session::{
    LiveBlock, LiveKind, LiveTool, Seq, SessionEvent, SubscriptionItem,
};
use tokio::sync::broadcast;

/// Live items buffered per session before a slow subscriber lags (and gets a fresh
/// snapshot instead).
const LIVE_BUFFER: usize = 1024;

#[derive(Debug)]
pub(crate) struct Live {
    tx: broadcast::Sender<SubscriptionItem>,
    current: Mutex<Option<Partial>>,
}

#[derive(Debug)]
struct Partial {
    response: Seq,
    blocks: BTreeMap<usize, LiveBlock>,
}

impl Live {
    pub(crate) fn new() -> Self {
        Self {
            tx: broadcast::channel(LIVE_BUFFER).0,
            current: Mutex::new(None),
        }
    }

    /// Subscribe before reading stored events, so nothing streamed meanwhile is missed.
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<SubscriptionItem> {
        self.tx.subscribe()
    }

    /// Whether a client is subscribed, so a prompt can be answered.
    pub(crate) fn watched(&self) -> bool {
        self.tx.receiver_count() > 0
    }

    /// What's streaming now, if anything.
    pub(crate) fn snapshot(&self) -> Option<SubscriptionItem> {
        let current = self.lock();
        let partial = current.as_ref()?;
        Some(SubscriptionItem::Snapshot {
            response: partial.response,
            blocks: partial.blocks.values().cloned().collect(),
        })
    }

    pub(crate) fn response_started(&self, response: Seq) {
        *self.lock() = Some(Partial {
            response,
            blocks: BTreeMap::new(),
        });
    }

    pub(crate) fn block_started(&self, index: usize, kind: LiveKind, tool: Option<LiveTool>) {
        let mut current = self.lock();
        let Some(partial) = current.as_mut() else {
            return;
        };
        partial.blocks.insert(
            index,
            LiveBlock {
                index,
                kind,
                tool: tool.clone(),
                text: String::new(),
                delta_seq: 0,
            },
        );
        let _ = self.tx.send(SubscriptionItem::BlockStarted {
            response: partial.response,
            index,
            kind,
            tool,
        });
    }

    pub(crate) fn delta(&self, index: usize, text: &str) {
        let mut current = self.lock();
        let Some(partial) = current.as_mut() else {
            return;
        };
        let response = partial.response;
        let Some(block) = partial.blocks.get_mut(&index) else {
            return;
        };
        block.text.push_str(text);
        block.delta_seq += 1;
        let _ = self.tx.send(SubscriptionItem::Delta {
            response,
            index,
            text: text.to_string(),
            delta_seq: block.delta_seq,
        });
    }

    /// A block finished (and was stored); it's no longer partial.
    pub(crate) fn block_done(&self, index: usize) {
        if let Some(partial) = self.lock().as_mut() {
            partial.blocks.remove(&index);
        }
    }

    /// The text streamed so far for each text block still open, for keeping what the
    /// user already saw when a response is interrupted.
    pub(crate) fn open_text(&self) -> Vec<(usize, String)> {
        self.lock()
            .as_ref()
            .map(|p| {
                p.blocks
                    .values()
                    .filter(|b| b.kind == LiveKind::Text && !b.text.is_empty())
                    .map(|b| (b.index, b.text.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn response_ended(&self) {
        *self.lock() = None;
    }

    pub(crate) fn retrying(&self, attempt: u32, max_attempts: u32, retry_at: i64, message: &str) {
        let _ = self.tx.send(SubscriptionItem::Retrying {
            attempt,
            max_attempts,
            retry_at,
            message: message.to_string(),
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Partial>> {
        self.current.lock().expect("live state poisoned")
    }
}

/// What one subscriber has been sent of the current response. Live items reach a
/// subscriber on their own channel, so some arrive after a snapshot that already holds them,
/// or after their block was stored; those are not sent.
#[derive(Debug, Default)]
pub(crate) struct Sent {
    response: Seq,
    /// The last delta sent per streaming block.
    deltas: HashMap<usize, u64>,
    completed: HashSet<usize>,
}

impl Sent {
    /// Whether to send `item`, noting what it covers.
    pub(crate) fn admit(&mut self, item: &SubscriptionItem) -> bool {
        match item {
            SubscriptionItem::Event { record } => {
                match &record.event {
                    SessionEvent::ResponseStarted { .. } => self.follow(record.seq),
                    SessionEvent::BlockCompleted { index, .. } => {
                        self.completed.insert(*index);
                    }
                    _ => {}
                }

                true
            }
            SubscriptionItem::Snapshot { response, blocks } => {
                self.follow(*response);
                self.deltas = blocks.iter().map(|b| (b.index, b.delta_seq)).collect();

                true
            }
            SubscriptionItem::BlockStarted {
                response, index, ..
            } => {
                if !self.current(*response)
                    || self.completed.contains(index)
                    || self.deltas.contains_key(index)
                {
                    return false;
                }
                self.deltas.insert(*index, 0);

                true
            }
            SubscriptionItem::Delta {
                response,
                index,
                delta_seq,
                ..
            } => {
                if !self.current(*response) || self.completed.contains(index) {
                    return false;
                }
                let sent = self.deltas.entry(*index).or_default();
                if *delta_seq <= *sent {
                    return false;
                }
                *sent = *delta_seq;

                true
            }
            _ => true,
        }
    }

    /// Whether `response` is the current one, moving on if it's newer.
    fn current(&mut self, response: Seq) -> bool {
        self.follow(response);

        response == self.response
    }

    fn follow(&mut self, response: Seq) {
        if response > self.response {
            *self = Sent {
                response,
                ..Sent::default()
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_cover_what_streamed_and_drop_finished_blocks() {
        let live = Live::new();
        let mut rx = live.subscribe();
        assert!(live.snapshot().is_none());
        live.response_started(9);
        live.block_started(0, LiveKind::Text, None);
        live.delta(0, "Hel");
        live.delta(0, "lo");
        live.block_started(
            1,
            LiveKind::ToolInput,
            Some(LiveTool {
                id: "t".into(),
                name: "Bash".into(),
            }),
        );
        live.delta(1, "{\"c");
        live.block_done(1);

        match live.snapshot().unwrap() {
            SubscriptionItem::Snapshot { response, blocks } => {
                assert_eq!(response, 9);
                assert_eq!(blocks.len(), 1);
                assert_eq!(blocks[0].text, "Hello");
                assert_eq!(blocks[0].delta_seq, 2);
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(live.open_text(), vec![(0, "Hello".to_string())]);
        assert!(matches!(
            rx.try_recv().unwrap(),
            SubscriptionItem::BlockStarted { index: 0, .. }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            SubscriptionItem::Delta { delta_seq: 1, .. }
        ));
        live.response_ended();
        assert!(live.snapshot().is_none());
    }

    #[test]
    fn deltas_a_snapshot_already_holds_and_those_of_stored_blocks_are_not_sent_again() {
        let delta = |index, delta_seq| SubscriptionItem::Delta {
            response: 9,
            index,
            text: "x".into(),
            delta_seq,
        };
        let block = |index| LiveBlock {
            index,
            kind: LiveKind::Text,
            tool: None,
            text: "Hello".into(),
            delta_seq: 2,
        };
        let completed = SubscriptionItem::Event {
            record: Box::new(hame_proto::control::session::EventRecord {
                session: uuid::Uuid::now_v7(),
                seq: 11,
                id: uuid::Uuid::now_v7(),
                ts: 0,
                event: SessionEvent::BlockCompleted {
                    index: 1,
                    block: hame_proto::conversation::Block::text("Hello"),
                },
            }),
        };
        let mut sent = Sent::default();

        assert!(sent.admit(&SubscriptionItem::Snapshot {
            response: 9,
            blocks: vec![block(0), block(1)],
        }));
        assert!(sent.admit(&completed));

        assert!(!sent.admit(&delta(0, 2)), "the snapshot holds it");
        assert!(sent.admit(&delta(0, 3)));
        assert!(!sent.admit(&delta(1, 3)), "its block is stored");
        assert!(!sent.admit(&SubscriptionItem::Delta {
            response: 8,
            index: 0,
            text: "x".into(),
            delta_seq: 4,
        }));
    }
}
