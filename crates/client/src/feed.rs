//! A connection that comes back after the daemon goes away, and a session subscription that
//! resumes over it from the newest event it delivered (docs/architecture/clients.md).

use std::sync::Arc;
use std::time::Duration;

use hame_proto::control::session::{Seq, SessionId, SessionSubscribe, SubscriptionItem};
use hame_proto::rpc::client;
use tokio::sync::Mutex;

use crate::{Client, ClientError, ConnectOptions, Subscription};

/// First wait between reconnect attempts; it doubles up to [`MAX_BACKOFF`].
const FIRST_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(2);

/// A connection to the daemon that reconnects on the next use once it's lost, e.g. across
/// a daemon restart. A call that was in flight when it was lost fails and isn't repeated.
/// Only the first connection may start the daemon: one stopped on purpose stays stopped.
#[derive(Debug)]
pub struct Connection {
    options: ConnectOptions,
    client: Mutex<Arc<Client>>,
}

impl Connection {
    pub async fn open(options: ConnectOptions) -> Result<Self, ClientError> {
        let client = Client::connect(options.clone()).await?;

        Ok(Self {
            options,
            client: Mutex::new(Arc::new(client)),
        })
    }

    /// The connected client, connecting again first if the connection was lost.
    pub async fn client(&self) -> Result<Arc<Client>, ClientError> {
        let mut client = self.client.lock().await;
        if client.is_closed() {
            let options = ConnectOptions {
                auto_start: None,
                ..self.options.clone()
            };
            *client = Arc::new(Client::connect(options).await?);
        }

        Ok(Arc::clone(&client))
    }

    /// Like [`Connection::client`], retrying with backoff while the daemon can't be reached.
    async fn reconnect(&self) -> Result<Arc<Client>, ClientError> {
        let mut backoff = FIRST_BACKOFF;
        loop {
            match self.client().await {
                Err(e) if e.is_transient() => {
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
                result => return result,
            }
        }
    }
}

impl ClientError {
    /// Whether trying again later can succeed: the daemon is down or restarting, or the
    /// node a tunnel leads to can't be reached.
    fn is_transient(&self) -> bool {
        match self {
            ClientError::NotRunning
            | ClientError::Connect(_)
            | ClientError::StartFailed { .. }
            | ClientError::StartTimedOut { .. }
            | ClientError::Tunnel(_) => true,
            ClientError::Rpc(e) => matches!(
                e,
                client::Error::Disconnected
                    | client::Error::Frame(_)
                    | client::Error::HandshakeTimedOut
            ),
        }
    }
}

/// What a [`SessionFeed`] yields.
#[derive(Debug, Clone, PartialEq)]
pub enum FeedItem {
    Item(SubscriptionItem),
    /// The connection was lost. The next call reconnects and resubscribes after the last
    /// event delivered, starting again with `Head`; live output starts over with a snapshot.
    Lost,
}

/// A session's subscription that survives losing the connection.
#[derive(Debug)]
pub struct SessionFeed {
    connection: Arc<Connection>,
    session: SessionId,
    /// The newest event delivered.
    cursor: Seq,
    subscription: Option<Subscription<SubscriptionItem>>,
}

impl SessionFeed {
    /// A feed of `session`'s events after `after_seq` (0 for the newest page).
    pub fn new(connection: Arc<Connection>, session: SessionId, after_seq: Seq) -> Self {
        Self {
            connection,
            session,
            cursor: after_seq,
            subscription: None,
        }
    }

    /// The next item, waiting for the daemon to come back after [`FeedItem::Lost`]. Errors
    /// are lasting ones: the daemon refused the connection or the subscription.
    pub async fn next(&mut self) -> Result<FeedItem, ClientError> {
        let subscription = match &mut self.subscription {
            Some(subscription) => subscription,
            None => {
                let client = self.connection.reconnect().await?;
                let subscription = client
                    .stream(SessionSubscribe {
                        session: self.session,
                        after_seq: self.cursor,
                    })
                    .await?;
                self.subscription.insert(subscription)
            }
        };

        match subscription.next().await {
            Some(Ok(item)) => {
                if let SubscriptionItem::Event { record } = &item {
                    self.cursor = record.seq;
                }

                Ok(FeedItem::Item(item))
            }
            Some(Err(client::Error::Remote(e))) => {
                self.subscription = None;
                Err(client::Error::Remote(e).into())
            }
            Some(Err(_)) | None => {
                self.subscription = None;
                Ok(FeedItem::Lost)
            }
        }
    }
}
