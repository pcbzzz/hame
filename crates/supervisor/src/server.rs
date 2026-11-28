//! Serving the daemon: one connection at a time in practice, any number in principle.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use harness_platform::socket::PeerCheck;
use harness_proto::rpc::message::ErrorBody;
use harness_proto::rpc::server::{Handler, Incoming, Items};
use harness_proto::rpc::{Done, Method};
use harness_proto::supervisor::{
    Forget, List, ProcessInfo, Processes, Signal, Spawn, Supervisor, Watch,
};
use interprocess::local_socket::tokio::Stream;
use tokio::sync::broadcast::error::RecvError;
use tracing::debug;

use crate::process::Registry;

/// Counts connected clients for the idle check; decrements when dropped.
pub(crate) struct ConnectionGuard(Arc<AtomicUsize>);

impl ConnectionGuard {
    pub(crate) fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Serves one daemon, once the socket says it's this supervisor's own user.
pub(crate) async fn serve(
    stream: Stream,
    registry: Arc<Registry>,
    owner_uid: Option<u32>,
    guard: ConnectionGuard,
) {
    if !stream.peer_is(owner_uid) {
        return;
    }

    Arc::new(SupervisorHandler {
        registry,
        _guard: guard,
    })
    .serve(stream)
    .await;
}

/// Answers one daemon's supervisor calls; counts as connected while it lives.
struct SupervisorHandler {
    registry: Arc<Registry>,
    _guard: ConnectionGuard,
}

impl Handler for SupervisorHandler {
    type Service = Supervisor;

    async fn handle(&self, call: Incoming) {
        let registry = &self.registry;

        match call.method() {
            Spawn::NAME => call.run(async |p: Spawn| registry.spawn(p).await).await,
            List::NAME => {
                call.run(async |_: List| {
                    Ok(Processes {
                        processes: registry.list(),
                    })
                })
                .await;
            }
            Signal::NAME => {
                call.run(async |p: Signal| {
                    registry.signal(&p.id, p.signal)?;
                    Ok(Done {})
                })
                .await;
            }
            Forget::NAME => {
                call.run(async |p: Forget| {
                    registry.forget(&p.id)?;
                    Ok(Done {})
                })
                .await;
            }
            Watch::NAME => {
                call.run_stream(async |_: Watch, items| self.watch(items).await)
                    .await;
            }
            _ => call.unknown().await,
        }
    }
}

impl SupervisorHandler {
    /// Every command that has ended and isn't forgotten, then each one as it ends, until
    /// cancelled.
    async fn watch(&self, mut items: Items<ProcessInfo>) -> Result<Done, ErrorBody> {
        // Listen before listing, so an exit in between is caught by one or the other.
        let mut exits = self.registry.subscribe();
        let ended: Vec<ProcessInfo> = self
            .registry
            .list()
            .into_iter()
            .filter(ProcessInfo::ended)
            .collect();
        let mut already_sent: HashSet<String> = HashSet::new();
        for info in ended {
            already_sent.insert(info.id.clone());
            if !items.send(&info).await {
                return Ok(Done {});
            }
        }

        loop {
            let info = tokio::select! {
                error = items.cancelled() => return Err(error),
                exit = exits.recv() => match exit {
                    Ok(info) => info,
                    Err(RecvError::Lagged(skipped)) => {
                        // The daemon can re-list to catch up; exits are also on disk.
                        debug!(skipped, "a watcher fell behind on exits");
                        continue;
                    }
                    Err(RecvError::Closed) => return Ok(Done {}),
                },
            };
            if already_sent.remove(&info.id) {
                continue;
            }
            if !items.send(&info).await {
                return Ok(Done {});
            }
        }
    }
}
