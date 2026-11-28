//! Live subscriptions to one session's events, starting from any cursor.
//!
//! The order of operations is what makes catch-up gapless:
//! 1. Subscribe to the writer's broadcast *before* reading anything stored.
//! 2. Read stored events after the cursor, page by page.
//! 3. Drain what the broadcast buffered meanwhile, skipping anything already sent.
//! 4. Report `CaughtUp`, then deliver live events.
//!
//! The writer commits before it broadcasts, so an event is always either in the database
//! when we read it, or in the broadcast buffer, or both (duplicates are skipped by `seq`).
//! If the broadcast buffer overflows, or an event arrives with a gap before it, the
//! subscription falls back to reading the database from its last delivered `seq`.

use std::collections::VecDeque;
use std::sync::Arc;

use hame_proto::control::session::{EventRecord, Seq, SessionId};
use tokio::sync::broadcast::{self, error::RecvError, error::TryRecvError};

use crate::{Store, StoreError, View};

/// One item from a subscription.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Event(Arc<EventRecord>),
    /// Everything stored up to this `seq` has been delivered; what follows is live.
    CaughtUp(Seq),
}

#[derive(Debug)]
pub struct Subscription {
    store: Arc<Store>,
    session: SessionId,
    /// The `seq` of the newest event queued for delivery.
    last: Seq,
    live: broadcast::Receiver<Arc<EventRecord>>,
    queue: VecDeque<Item>,
    mode: Mode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Reading stored history; `CaughtUp` is sent when it's exhausted.
    CatchingUp,
    /// Already caught up once, but fell behind the broadcast: refill from the database
    /// without sending `CaughtUp` again.
    Refilling,
    Live,
}

/// Whether draining the broadcast found everything contiguous.
enum Drain {
    Contiguous,
    NeedsRefill,
}

impl Subscription {
    pub(crate) fn new(
        store: Arc<Store>,
        session: SessionId,
        after: Seq,
        live: broadcast::Receiver<Arc<EventRecord>>,
    ) -> Self {
        Self {
            store,
            session,
            last: after,
            live,
            queue: VecDeque::new(),
            mode: Mode::CatchingUp,
        }
    }

    /// The next item, or `None` once the store has shut down.
    pub async fn next(&mut self) -> Result<Option<Item>, StoreError> {
        loop {
            if let Some(item) = self.queue.pop_front() {
                return Ok(Some(item));
            }
            match self.mode {
                Mode::CatchingUp | Mode::Refilling => {
                    let (session, after, limit) = (self.session, self.last, self.store.page_size());
                    let page = self
                        .store
                        .read(move |r| r.sessions().events_after(session, after, limit))
                        .await?;
                    if !page.is_empty() {
                        for record in page {
                            self.last = record.seq;
                            self.queue.push_back(Item::Event(Arc::new(record)));
                        }
                        continue;
                    }
                    if let Drain::NeedsRefill = self.drain_buffered() {
                        continue;
                    }
                    if self.mode == Mode::CatchingUp {
                        self.queue.push_back(Item::CaughtUp(self.last));
                    }
                    self.mode = Mode::Live;
                }
                Mode::Live => match self.live.recv().await {
                    Ok(record) => {
                        if !self.accept(record) {
                            self.mode = Mode::Refilling;
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => {
                        tracing::debug!(
                            skipped,
                            "subscriber fell behind; refilling from the database"
                        );
                        self.mode = Mode::Refilling;
                    }
                    Err(RecvError::Closed) => return Ok(None),
                },
            }
        }
    }

    /// Queues buffered live events that continue from `last`.
    fn drain_buffered(&mut self) -> Drain {
        loop {
            match self.live.try_recv() {
                Ok(record) => {
                    if !self.accept(record) {
                        return Drain::NeedsRefill;
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Closed) => return Drain::Contiguous,
                Err(TryRecvError::Lagged(_)) => return Drain::NeedsRefill,
            }
        }
    }

    /// Queues `record` if it's the next one for this session. Returns false if there's a
    /// gap before it, meaning stored events need to be read first.
    fn accept(&mut self, record: Arc<EventRecord>) -> bool {
        if record.session != self.session || record.seq <= self.last {
            return true;
        }
        if record.seq != self.last + 1 {
            return false;
        }
        self.last = record.seq;
        self.queue.push_back(Item::Event(record));
        true
    }
}
