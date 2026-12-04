//! Store behavior: sequencing, persistence, migrations, the derived sessions table,
//! subscriptions under concurrency, and history paged backward.

use std::sync::Arc;

use std::time::Duration;

use hame_proto::control::session::{Seq, SessionEvent, SessionId, SessionInfo};
use hame_store::{Item, SCHEMA_VERSION, Store, StoreError, StoreOptions, Subscription};

fn temp_db() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hame.db");
    (dir, path)
}

fn rename(title: &str) -> SessionEvent {
    SessionEvent::Renamed {
        title: Some(title.to_string()),
    }
}

async fn new_session(store: &Arc<Store>) -> SessionId {
    store
        .write(move |w| w.sessions().create(Some("test".into()), "/work".into()))
        .await
        .unwrap()
        .session
        .id
}

/// Reads the next item, failing the test instead of hanging forever.
async fn next(sub: &mut Subscription) -> Item {
    tokio::time::timeout(Duration::from_secs(10), sub.next())
        .await
        .expect("subscription stalled")
        .unwrap()
        .expect("store closed")
}

/// What a subscription sent before going live: its `Head`s, its events' seqs and the
/// caught-up seq.
#[derive(Debug, PartialEq)]
struct Start {
    heads: Vec<(Seq, bool)>,
    seqs: Vec<Seq>,
    caught_up: Seq,
}

/// Collects items until `CaughtUp`.
async fn catch_up(sub: &mut Subscription) -> Start {
    let (mut heads, mut seqs) = (Vec::new(), Vec::new());
    loop {
        match next(sub).await {
            Item::Head { from, gap } => heads.push((from, gap)),
            Item::Event(record) => seqs.push(record.seq),
            Item::CaughtUp(caught_up) => {
                return Start {
                    heads,
                    seqs,
                    caught_up,
                };
            }
        }
    }
}

fn start(heads: &[(Seq, bool)], seqs: &[Seq], caught_up: Seq) -> Start {
    Start {
        heads: heads.to_vec(),
        seqs: seqs.to_vec(),
        caught_up,
    }
}

/// Rebuilds a session's state from its events, to check the derived table.
fn fold(
    events: &[hame_proto::control::session::EventRecord],
) -> (Option<String>, String, bool, Seq) {
    let mut state = (None, String::new(), false, 0);
    for record in events {
        match &record.event {
            SessionEvent::Created { title, working_dir } => {
                state.0 = title.clone();
                state.1 = working_dir.clone();
            }
            SessionEvent::Renamed { title } => state.0 = title.clone(),
            SessionEvent::Archived => state.2 = true,
            SessionEvent::Unarchived => state.2 = false,
            SessionEvent::Unknown => panic!("unknown event in store"),
            // Agent loop events don't touch these columns (tests/inbox.rs covers theirs).
            _ => {}
        }
        state.3 = record.seq;
    }
    state
}

fn projection(info: &SessionInfo) -> (Option<String>, String, bool, Seq) {
    (
        info.title.clone(),
        info.working_dir.clone(),
        info.archived,
        info.last_seq,
    )
}

#[tokio::test]
async fn sessions_list_newest_first_and_hide_archived_ones() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).unwrap();

    let created = store
        .write(move |w| w.sessions().create(None, "/a".into()))
        .await
        .unwrap();
    assert_eq!(created.session.last_seq, 1);
    assert_eq!(created.record.as_ref().unwrap().seq, 1);

    let id = created.session.id;
    let renamed = store
        .write(move |w| w.sessions().append(id, rename("named")))
        .await
        .unwrap();
    assert_eq!(renamed.session.title.as_deref(), Some("named"));
    assert_eq!(renamed.session.last_seq, 2);

    let second = new_session(&store).await;
    let listed: Vec<_> = store
        .read(move |r| r.sessions().list(false))
        .await
        .unwrap()
        .iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(listed, vec![second, id], "newest first");

    store
        .write(move |w| w.sessions().append(id, SessionEvent::Archived))
        .await
        .unwrap();
    let active: Vec<_> = store
        .read(move |r| r.sessions().list(false))
        .await
        .unwrap()
        .iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(active, vec![second]);
    assert_eq!(
        store
            .read(move |r| r.sessions().list(true))
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn archiving_twice_appends_nothing() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).unwrap();
    let id = new_session(&store).await;

    assert!(
        store
            .write(move |w| w.sessions().append(id, SessionEvent::Archived))
            .await
            .unwrap()
            .record
            .is_some()
    );
    let again = store
        .write(move |w| w.sessions().append(id, SessionEvent::Archived))
        .await
        .unwrap();
    assert!(again.record.is_none());
    assert_eq!(again.session.last_seq, 2);
    assert!(
        store
            .write(move |w| w.sessions().append(id, SessionEvent::Unarchived))
            .await
            .unwrap()
            .record
            .is_some()
    );
    assert!(
        store
            .write(move |w| w.sessions().append(id, SessionEvent::Unarchived))
            .await
            .unwrap()
            .record
            .is_none()
    );
}

#[tokio::test]
async fn events_only_the_store_writes_are_refused() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).unwrap();
    let id = new_session(&store).await;

    let created_again = SessionEvent::Created {
        title: None,
        working_dir: "/work".into(),
    };
    assert!(matches!(
        store
            .write(move |w| w.sessions().append(id, created_again))
            .await,
        Err(StoreError::InvalidEvent(_))
    ));
    assert!(matches!(
        store
            .write(move |w| w.sessions().append(id, SessionEvent::Unknown))
            .await,
        Err(StoreError::InvalidEvent(_))
    ));
    let missing = uuid::Uuid::now_v7();
    assert!(matches!(
        store.write(move |w| w.sessions().append(missing, rename("x"))).await,
        Err(StoreError::NotFound(m)) if m == missing
    ));
    assert!(matches!(
        store.subscribe(missing, 0).await,
        Err(StoreError::NotFound(_))
    ));
    assert_eq!(
        store
            .read(move |r| r.sessions().get(id))
            .await
            .unwrap()
            .unwrap()
            .last_seq,
        1,
        "failed appends leave no trace"
    );
}

/// A write that fails partway keeps none of its changes and broadcasts none of its events,
/// so the next write takes the `seq` it would have used.
#[tokio::test]
async fn a_failed_write_keeps_and_broadcasts_none_of_its_events() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).unwrap();
    let id = new_session(&store).await;
    let mut sub = store.subscribe(id, 0).await.unwrap();
    assert_eq!(catch_up(&mut sub).await, start(&[(1, false)], &[1], 1));

    let failed = store
        .write(move |w| {
            w.sessions().append(id, rename("lost"))?;
            w.sessions().append(id, SessionEvent::Unknown)
        })
        .await;
    store
        .write(move |w| w.sessions().append(id, rename("kept")))
        .await
        .unwrap();

    assert!(matches!(failed, Err(StoreError::InvalidEvent(_))));
    match next(&mut sub).await {
        Item::Event(record) => assert_eq!((record.seq, &record.event), (2, &rename("kept"))),
        other => panic!("expected the kept event, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_appends_get_gapless_seqs() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).unwrap();
    let id = new_session(&store).await;

    let tasks: Vec<_> = (0..20)
        .map(|t| {
            let store = store.clone();
            tokio::spawn(async move {
                for i in 0..50 {
                    store
                        .write(move |w| w.sessions().append(id, rename(&format!("{t}-{i}"))))
                        .await
                        .unwrap();
                }
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap();
    }

    let events = store
        .read(move |r| r.sessions().events_after(id, 0, 10_000))
        .await
        .unwrap();
    let seqs: Vec<Seq> = events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (1..=1001).collect::<Vec<_>>());
    assert_eq!(
        store
            .read(move |r| r.sessions().get(id))
            .await
            .unwrap()
            .unwrap()
            .last_seq,
        1001
    );
}

#[tokio::test]
async fn events_after_pages_in_order() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).unwrap();
    let id = new_session(&store).await;
    for i in 0..9 {
        store
            .write(move |w| w.sessions().append(id, rename(&i.to_string())))
            .await
            .unwrap();
    }
    let page: Vec<Seq> = store
        .read(move |r| r.sessions().events_after(id, 3, 4))
        .await
        .unwrap()
        .iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(page, vec![4, 5, 6, 7]);
    assert!(
        store
            .read(move |r| r.sessions().events_after(id, 10, 4))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn sessions_table_matches_the_events() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).unwrap();
    let id = new_session(&store).await;
    store
        .write(move |w| w.sessions().append(id, rename("one")))
        .await
        .unwrap();
    store
        .write(move |w| w.sessions().append(id, SessionEvent::Archived))
        .await
        .unwrap();
    store
        .write(move |w| {
            w.sessions()
                .append(id, SessionEvent::Renamed { title: None })
        })
        .await
        .unwrap();
    store
        .write(move |w| w.sessions().append(id, SessionEvent::Unarchived))
        .await
        .unwrap();

    let events = store
        .read(move |r| r.sessions().events_after(id, 0, 100))
        .await
        .unwrap();
    let info = store
        .read(move |r| r.sessions().get(id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(projection(&info), fold(&events));
}

#[tokio::test]
async fn data_persists_across_reopen_and_migrations_rerun_safely() {
    let (_dir, path) = temp_db();
    let id = {
        let store = Store::open(&path).unwrap();
        let id = new_session(&store).await;
        store
            .write(move |w| w.sessions().append(id, rename("kept")))
            .await
            .unwrap();
        id
    };
    // Reopening runs migrations again; they must be a no-op on an up-to-date database.
    let store = Store::open(&path).unwrap();
    let info = store
        .read(move |r| r.sessions().get(id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.title.as_deref(), Some("kept"));
    assert_eq!(info.last_seq, 2);
    store
        .write(move |w| w.sessions().append(id, rename("more")))
        .await
        .unwrap();
    assert_eq!(
        store
            .read(move |r| r.sessions().get(id))
            .await
            .unwrap()
            .unwrap()
            .last_seq,
        3
    );

    let conn = rusqlite::Connection::open(&path).unwrap();
    let version: u32 = conn
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(version, SCHEMA_VERSION);
}

#[tokio::test]
async fn a_newer_schema_is_refused() {
    let (_dir, path) = temp_db();
    {
        let _store = Store::open(&path).unwrap();
    }
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
            .unwrap();
    }

    assert!(matches!(Store::open(&path), Err(StoreError::NewerSchema)));
}

#[tokio::test]
async fn a_subscriber_gets_history_then_live_events() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).unwrap();
    let id = new_session(&store).await;
    store
        .write(move |w| w.sessions().append(id, rename("a")))
        .await
        .unwrap();
    store
        .write(move |w| w.sessions().append(id, rename("b")))
        .await
        .unwrap();

    let mut sub = store.subscribe(id, 0).await.unwrap();
    assert_eq!(catch_up(&mut sub).await, start(&[(1, false)], &[1, 2, 3], 3));

    store
        .write(move |w| w.sessions().append(id, rename("live")))
        .await
        .unwrap();
    match next(&mut sub).await {
        Item::Event(record) => {
            assert_eq!(record.seq, 4);
            assert_eq!(record.event, rename("live"));
        }
        other => panic!("expected a live event, got {other:?}"),
    }

    // Starting from a cursor skips what came before it.
    let mut from_cursor = store.subscribe(id, 3).await.unwrap();
    assert_eq!(catch_up(&mut from_cursor).await, start(&[(4, false)], &[4], 4));
}

#[tokio::test]
async fn a_subscriber_only_sees_its_own_session() {
    let (_dir, path) = temp_db();
    let store = Store::open(&path).unwrap();
    let a = new_session(&store).await;
    let b = new_session(&store).await;
    let mut sub = store.subscribe(a, 0).await.unwrap();
    assert_eq!(catch_up(&mut sub).await, start(&[(1, false)], &[1], 1));

    store
        .write(move |w| w.sessions().append(b, rename("other")))
        .await
        .unwrap();
    store
        .write(move |w| w.sessions().append(a, rename("mine")))
        .await
        .unwrap();
    match next(&mut sub).await {
        Item::Event(record) => assert_eq!((record.session, record.seq), (a, 2)),
        other => panic!("unexpected {other:?}"),
    }
}

/// The core guarantee: while events are being written, subscribers that start at any
/// moment, from any cursor, never get an event twice or out of order, and every event they
/// skip is announced by a `Head` with a gap, so it can be fetched.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subscriber_never_repeats_or_silently_skips_an_event_while_writing() {
    const TOTAL: Seq = 3000;
    let (_dir, path) = temp_db();
    // A page of a few events makes subscribers skip history and reread pages often.
    let store = Store::open_with(
        &path,
        StoreOptions {
            page_bytes: 100,
            ..StoreOptions::default()
        },
    )
    .unwrap();
    let id = new_session(&store).await;

    let writer = {
        let store = store.clone();
        tokio::spawn(async move {
            for i in 2..=TOTAL {
                store
                    .write(move |w| w.sessions().append(id, rename(&i.to_string())))
                    .await
                    .unwrap();
            }
        })
    };

    let subscribers: Vec<_> = (0..64)
        .map(|n| {
            let store = store.clone();
            tokio::spawn(async move {
                // Stagger start times and cursors across the run.
                tokio::time::sleep(Duration::from_micros(n * 400)).await;
                let after = (n * 13) % 40;
                let mut sub = store.subscribe(id, after).await.unwrap();
                let mut expected = after + 1;
                let mut caught_up = false;
                while expected <= TOTAL {
                    match next(&mut sub).await {
                        Item::Head { from, gap } => {
                            if gap {
                                assert!(from > expected, "subscriber {n}: gap that skips nothing");
                            } else {
                                assert_eq!(from, expected, "subscriber {n}: unannounced gap");
                            }
                            expected = from;
                        }
                        Item::Event(record) => {
                            assert_eq!(record.seq, expected, "subscriber {n}: gap or duplicate");
                            expected += 1;
                        }
                        Item::CaughtUp(seq) => {
                            assert!(!caught_up, "subscriber {n}: CaughtUp sent twice");
                            assert_eq!(seq, expected - 1, "subscriber {n}: CaughtUp at wrong seq");
                            caught_up = true;
                        }
                    }
                }
                caught_up
            })
        })
        .collect();

    writer.await.unwrap();
    for subscriber in subscribers {
        subscriber.await.unwrap();
    }
}

/// A subscriber that falls far behind the live buffer recovers from the database.
#[tokio::test]
async fn lagging_subscriber_recovers_without_gaps() {
    let (_dir, path) = temp_db();
    let store = Store::open_with(
        &path,
        StoreOptions {
            broadcast_capacity: 2,
            ..StoreOptions::default()
        },
    )
    .unwrap();
    let id = new_session(&store).await;
    let mut sub = store.subscribe(id, 0).await.unwrap();
    assert_eq!(catch_up(&mut sub).await, start(&[(1, false)], &[1], 1));

    // Write far more than the broadcast buffer holds while the subscriber isn't reading.
    for i in 0..50 {
        store
            .write(move |w| w.sessions().append(id, rename(&i.to_string())))
            .await
            .unwrap();
    }
    assert_eq!(
        next(&mut sub).await,
        Item::Head {
            from: 2,
            gap: false
        }
    );
    for expected in 2..=51 {
        match next(&mut sub).await {
            Item::Event(record) => assert_eq!(record.seq, expected),
            other => panic!("expected event {expected}, got {other:?}"),
        }
    }

    // And it's live again afterwards.
    store
        .write(move |w| w.sessions().append(id, rename("after")))
        .await
        .unwrap();
    assert!(matches!(next(&mut sub).await, Item::Event(r) if r.seq == 52));
}

/// A session left alone opens at its newest page instead of replaying everything since the
/// cursor; the rest comes backward a page at a time, down to the cursor, with nothing
/// missing or repeated. An event larger than a page still makes a page of its own.
#[tokio::test]
async fn a_long_absence_opens_at_the_newest_page_and_pages_back_to_the_cursor() {
    let (_dir, path) = temp_db();
    let store = Store::open_with(
        &path,
        StoreOptions {
            page_bytes: 60,
            ..StoreOptions::default()
        },
    )
    .unwrap();
    let id = new_session(&store).await;
    for i in 2..=100 {
        let title = if i == 50 { "x".repeat(500) } else { i.to_string() };
        store
            .write(move |w| w.sessions().append(id, rename(&title)))
            .await
            .unwrap();
    }

    let mut sub = store.subscribe(id, 10).await.unwrap();
    let opened = catch_up(&mut sub).await;
    let [(from, gap)] = opened.heads[..] else {
        panic!("one Head expected, got {:?}", opened.heads);
    };
    assert!(gap);
    assert_eq!(opened.seqs, (from..=100).collect::<Vec<_>>());
    assert_eq!(opened.caught_up, 100);

    let mut pages = Vec::new();
    let mut before = from;
    while before > 11 {
        let page: Vec<Seq> = store
            .history(id, before, 10)
            .await
            .unwrap()
            .iter()
            .map(|r| r.seq)
            .collect();
        before = *page.last().unwrap();
        pages.push(page);
    }
    let fetched: Vec<Seq> = pages.concat();

    assert!(pages.iter().any(|page| page.len() > 1), "{pages:?}");
    assert!(pages.contains(&vec![50]), "the large event shares a page: {pages:?}");
    assert_eq!(fetched, (11..from).rev().collect::<Vec<_>>());
}
