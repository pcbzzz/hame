//! The terminal UI (docs/architecture/clients.md#the-tui): a sessions screen and a chat
//! screen over one connection that carries on across daemon restarts.

mod chat;
mod input;
mod sessions;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use futures_util::StreamExt;
use hame_client::{ConnectOptions, Connection, FeedItem, SessionFeed};
use hame_proto::control::config::ProjectAdd;
use hame_proto::control::session::{
    EventRecord, InputCancel, InputSend, PermissionAnswer, QuestionAnswer, SessionArchive,
    SessionCreate, SessionHistory, SessionId, SessionInfo, SessionInterrupt, SessionList,
    SessionTasks, Task,
};
use hame_proto::rpc::client;
use hame_proto::rpc::message::ErrorCode;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{Event, EventStream, KeyCode, KeyEventKind, KeyModifiers};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use chat::{Chat, ChatAction};
use sessions::{Sessions, SessionsAction};

/// How often the sessions screen reads the list, and the status line's clock ticks.
const TICK: Duration = Duration::from_secs(1);

/// What background calls and the feed report back to the loop.
enum Msg {
    Feed(SessionId, FeedItem),
    Sessions(Vec<SessionInfo>),
    Tasks(SessionId, Vec<Task>),
    History(SessionId, Vec<EventRecord>),
    HistoryFailed(SessionId, String),
    Created(SessionInfo),
    Untrusted(String),
    Failed(String),
    /// The connection can't be made again (e.g. a refused handshake).
    Fatal(String),
}

enum Screen {
    Sessions(Sessions),
    Chat(Box<Chat>),
}

struct App {
    connection: Arc<Connection>,
    tx: mpsc::UnboundedSender<Msg>,
    screen: Screen,
    /// Forwards the open chat's feed into the loop.
    feed: Option<JoinHandle<()>>,
    /// The folder `hame` was started in, where new sessions start.
    here: String,
    quit: Option<anyhow::Result<()>>,
}

/// Runs the TUI until the user quits.
pub async fn run(options: ConnectOptions) -> anyhow::Result<ExitCode> {
    let connection = Arc::new(Connection::open(options).await?);
    let here = std::env::current_dir()
        .context("reading the current folder")?
        .display()
        .to_string();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut app = App {
        connection,
        tx,
        screen: Screen::Sessions(Sessions::default()),
        feed: None,
        here,
        quit: None,
    };

    let mut terminal = ratatui::init();
    let result = app.run(&mut terminal, &mut rx).await;
    ratatui::restore();
    result?;

    Ok(ExitCode::SUCCESS)
}

impl App {
    async fn run(
        &mut self,
        terminal: &mut DefaultTerminal,
        rx: &mut mpsc::UnboundedReceiver<Msg>,
    ) -> anyhow::Result<()> {
        let mut keys = EventStream::new();
        let mut tick = tokio::time::interval(TICK);
        loop {
            if let Some(result) = self.quit.take() {
                return result;
            }
            let now = now_ms();
            terminal.draw(|frame| match &mut self.screen {
                Screen::Sessions(sessions) => sessions.render(frame, now),
                Screen::Chat(chat) => chat.render(frame, now),
            })?;
            let history = match &mut self.screen {
                Screen::Chat(chat) => chat.wants_history().map(|before| (chat.session.id, before)),
                Screen::Sessions(_) => None,
            };
            if let Some((session, before)) = history {
                self.fetch_history(session, before);
            }

            tokio::select! {
                event = keys.next() => match event {
                    Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => {
                        self.key(key);
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => return Err(e).context("reading the terminal"),
                    None => return Ok(()),
                },
                Some(msg) = rx.recv() => self.message(msg),
                _ = tick.tick() => {
                    if matches!(self.screen, Screen::Sessions(_)) {
                        self.list_sessions();
                    }
                }
            }
        }
    }

    fn key(&mut self, key: ratatui::crossterm::event::KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL {
            self.quit = Some(Ok(()));
            return;
        }

        match &mut self.screen {
            Screen::Sessions(sessions) => match sessions.key(key) {
                Some(SessionsAction::Open(session)) => self.open(session),
                Some(SessionsAction::New) => self.create(false),
                Some(SessionsAction::Trust) => self.create(true),
                Some(SessionsAction::Archive(session)) => self.call(SessionArchive {
                    session: session.id,
                }),
                Some(SessionsAction::Quit) => self.quit = Some(Ok(())),
                None => {}
            },
            Screen::Chat(chat) => {
                let session = chat.session.id;
                match chat.key(key) {
                    Some(ChatAction::Back) => self.back(),
                    Some(ChatAction::Send { text, mode }) => {
                        self.call(InputSend {
                            session,
                            text,
                            attachments: Vec::new(),
                            mode,
                        });
                    }
                    Some(ChatAction::Interrupt) => self.call(SessionInterrupt { session }),
                    Some(ChatAction::Permission { id, answer }) => {
                        self.call(PermissionAnswer {
                            session,
                            id,
                            answer,
                        });
                    }
                    Some(ChatAction::Question { id, reply }) => {
                        self.call(QuestionAnswer { session, id, reply });
                    }
                    Some(ChatAction::TakeBack { id }) => self.call(InputCancel { session, id }),
                    None => {}
                }
            }
        }
    }

    fn message(&mut self, msg: Msg) {
        match (&mut self.screen, msg) {
            (_, Msg::Fatal(error)) => self.quit = Some(Err(anyhow::anyhow!(error))),
            (Screen::Sessions(sessions), Msg::Sessions(list)) => sessions.set(list),
            (Screen::Sessions(sessions), Msg::Untrusted(message)) => {
                sessions.untrusted = Some(message);
            }
            (Screen::Sessions(sessions), Msg::Failed(error)) => sessions.error = Some(error),
            (_, Msg::Created(session)) => self.open(session),
            (Screen::Chat(chat), Msg::Feed(id, item)) if id == chat.session.id => chat.feed(item),
            (Screen::Chat(chat), Msg::Tasks(id, tasks)) if id == chat.session.id => {
                chat.set_tasks(tasks);
            }
            (Screen::Chat(chat), Msg::History(id, events)) if id == chat.session.id => {
                chat.history(events);
            }
            (Screen::Chat(chat), Msg::HistoryFailed(id, error)) if id == chat.session.id => {
                chat.history_failed();
                chat.error = Some(error);
            }
            (Screen::Chat(chat), Msg::Failed(error)) => chat.error = Some(error),
            _ => {}
        }
    }

    /// Opens a session's chat and starts following it.
    fn open(&mut self, session: SessionInfo) {
        let id = session.id;
        self.screen = Screen::Chat(Box::new(Chat::new(session)));

        let (connection, tx) = (Arc::clone(&self.connection), self.tx.clone());
        let mut feed = SessionFeed::new(Arc::clone(&connection), id, 0);
        self.feed = Some(tokio::spawn(async move {
            loop {
                let msg = match feed.next().await {
                    Ok(item) => Msg::Feed(id, item),
                    Err(e) => Msg::Fatal(e.to_string()),
                };
                let fatal = matches!(msg, Msg::Fatal(_));
                if tx.send(msg).is_err() || fatal {
                    return;
                }
            }
        }));
        self.spawn(move |client| async move {
            let tasks = client.call(SessionTasks { session: id }).await?;
            Ok(Some(Msg::Tasks(id, tasks.tasks)))
        });
    }

    fn back(&mut self) {
        if let Some(feed) = self.feed.take() {
            feed.abort();
        }
        self.screen = Screen::Sessions(Sessions::default());
        self.list_sessions();
    }

    fn list_sessions(&self) {
        self.spawn(|client| async move {
            let list = client
                .call(SessionList {
                    include_archived: false,
                })
                .await?;
            Ok(Some(Msg::Sessions(list.sessions)))
        });
    }

    /// Starts a session in the folder `hame` was started in, trusting it first if asked.
    fn create(&self, trust: bool) {
        let here = self.here.clone();
        self.spawn(move |client| async move {
            if trust {
                client.call(ProjectAdd { path: here.clone() }).await?;
            }
            let created = client
                .call(SessionCreate {
                    title: None,
                    working_dir: here,
                })
                .await;

            match created {
                Ok(session) => Ok(Some(Msg::Created(session))),
                Err(client::Error::Remote(e)) if e.code == ErrorCode::NotTrusted => {
                    Ok(Some(Msg::Untrusted(e.message)))
                }
                Err(e) => Err(e.into()),
            }
        });
    }

    fn fetch_history(&self, session: SessionId, before_seq: u64) {
        let tx = self.tx.clone();
        let connection = Arc::clone(&self.connection);
        tokio::spawn(async move {
            let page = async {
                let client = connection.client().await?;
                let history = client
                    .call(SessionHistory {
                        session,
                        before_seq,
                        until_seq: 0,
                    })
                    .await?;
                anyhow::Ok(history.events)
            };
            let _ = tx.send(match page.await {
                Ok(events) => Msg::History(session, events),
                Err(e) => Msg::HistoryFailed(session, format!("{e:#}")),
            });
        });
    }

    /// Makes a call whose only answer that matters is a failure.
    fn call<M>(&self, method: M)
    where
        M: hame_proto::rpc::Method<Service = hame_proto::control::Control> + Send + Sync + 'static,
        M::Output: Send,
    {
        self.spawn(move |client| async move {
            client.call(method).await?;
            Ok(None)
        });
    }

    /// Runs `work` with the connected client and reports its message, or its failure.
    fn spawn<F, Fut>(&self, work: F)
    where
        F: FnOnce(Arc<hame_client::Client>) -> Fut + Send + 'static,
        Fut: Future<Output = anyhow::Result<Option<Msg>>> + Send,
    {
        let tx = self.tx.clone();
        let connection = Arc::clone(&self.connection);
        tokio::spawn(async move {
            let result = match connection.client().await {
                Ok(client) => work(client).await,
                Err(e) => Err(e.into()),
            };
            let msg = match result {
                Ok(Some(msg)) => msg,
                Ok(None) => return,
                Err(e) => Msg::Failed(format!("{e:#}")),
            };
            let _ = tx.send(msg);
        });
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
