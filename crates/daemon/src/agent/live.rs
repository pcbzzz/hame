//! Live output: what's streaming right now, broadcast to subscribers and kept as a
//! snapshot for clients that join mid-response. Never stored (D72).

use std::collections::BTreeMap;
use std::sync::Mutex;

use harness_proto::control::session::{LiveBlock, LiveKind, LiveTool, Seq, SubscriptionItem};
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
}
