# Session event log

**Proposed**, based on research into how existing harnesses store sessions (Claude Code, Codex CLI, opencode, Zed, Goose) and standard event-sourcing practice. Sources are listed at the end.

## What others learned

- **Everyone has moved to SQLite** (opencode, Goose, Zed), away from JSONL or JSON file trees.
- **Nobody stores individual tokens.** Codex, opencode and Claude Code all drop streaming deltas and persist only completed blocks.
- **Parent-pointer chains are fragile.** Claude Code links each message to its parent by ID with no total order; many reported "resume lost most of my session" bugs come from broken chains. The order of the log should *be* the order of the conversation.
- **Never copy history into compaction records.** Codex embeds the full replacement history in every compaction record; sessions reached hundreds of MB to GBs, with images duplicated hundreds of times.
- **opencode is closest to this design:** an event table per session with sequence numbers, projections into session/message tables, and events marked either durable or ephemeral ("stream fragments are live-only").

## Table

```sql
events(
  pos      INTEGER PRIMARY KEY,   -- global position (across all sessions)
  session  BLOB    NOT NULL,      -- session id
  seq      INTEGER NOT NULL,      -- per-session, gapless: the client cursor
  id       BLOB    NOT NULL,      -- UUIDv7, for idempotency / dedup
  type     TEXT    NOT NULL,
  version  INTEGER NOT NULL,      -- event schema version
  ts       INTEGER NOT NULL,
  payload  TEXT    NOT NULL,      -- JSON, readable with the sqlite3 command
  UNIQUE(session, seq)
)
```

**Built** (in the `store` crate), together with a derived `sessions` table (title, working directory, created and archived times, last `seq`) updated in the same transaction as each event. Migrations are tracked with SQLite's `user_version` (by `rusqlite_migration`); a database written by a newer version of hame is refused rather than misread. Until the first release, schema changes edit the initial migration and development databases are deleted; after it, migrations are append-only.

- **Clients use `seq` as their cursor:** where their copy of a session ends, for subscribing, and where to page back from, for history. `pos` serves global feeds (e.g. "anything new in any session").
- **One writing connection** in the daemon: each write runs as a closure in one transaction under its lock, so `seq` has no gaps or races, and a failed write keeps and broadcasts nothing. Reads use separate read-only connections and never wait on it.
- **Event IDs aren't the order.** UUIDv7 IDs exist for deduplication (e.g. a client retrying a command); ordering always comes from `seq`.
- **Projections** (session list, current state) are derived tables updated in the same transaction, and can be rebuilt by replaying.

## Durable vs live-only events

| Kind | Stored? | Examples |
|---|---|---|
| Durable | yes | `MessageStarted`, `BlockCompleted`, `MessageCompleted{usage, stop_reason}`, user input, tool calls and results, permission requests and answers, inbound and outbound messages, compaction |
| Live-only | no, broadcast only | `Delta{message, block, delta_seq, text}` for streaming text, reasoning and tool input |

- **`BlockCompleted` holds the provider's exact payload:** thinking text with its signature, compaction blocks, and the tool input string exactly as it arrived (not re-serialized JSON).
- **Requests are rebuilt by concatenating stored raw blocks in order,** never by re-encoding parsed structs. That keeps them byte-identical, which preserved reasoning blocks need and which keeps prompt caches warm ([models.md](models.md)).

## Phase 1 event types

**Decided:** the agent loop's events. Conversation blocks are the canonical blocks from [models.md](models.md), raw provider payload included.

| Type | Holds | Notes |
|---|---|---|
| `input.added` | inbox item: id, text, attachments, mode (queue or steer) | |
| `input.edited` | item id, new text | only while it's in the inbox |
| `input.mode_changed` | item id, mode | only while it's in the inbox |
| `input.cancelled` | item id | only while it's in the inbox |
| `input.delivered` | item id, text, attachments, mode | leaves the inbox and enters the conversation in one event, so delivery is atomic |
| `session.settings_changed` | the session's own model, reasoning level and permission mode, each unset to follow the config | projected onto the session; `session.set_model` and `session.set_mode` |
| `session.current_dir_changed` | folder | where tools run next; `session.set_dir` moves it within the project |
| `shell.started` | id, command | a person's `!` command (`session.shell`), run under the supervisor in the session's shell and folder |
| `shell.ended` | id, start of the output, lines left out, how it ended (exit code or signal, interrupted, timed out, lost, failed to start) | the next delivered message carries the command and output to the model, so it never lands between a tool call and its result |
| `turn.started` | model, reasoning level | the session is running |
| `response.started` | model | one model response; its `seq` identifies it to live deltas |
| `block.completed` | index, block | a finished block of the current response |
| `response.completed` | stop reason, usage | |
| `response.aborted` | reason: interrupted, restart or error | interrupted and restart keep the completed blocks; an errored response is left out of later requests |
| `tool.result` | tool use id, content, error flag | |
| `turn.ended` | outcome: done, interrupted or failed (with the reason) | failed puts the session in the error state |
| `permission.requested` | prompt id, tool call, what it would do, why it asks, suggested rules | the session waits for approval |
| `permission.answered` | prompt id, the answer (allow, maybe remembering rules in a scope, or decline with an optional message) | |
| `permission.reviewed` | tool call, what it would do, the auto-mode reviewer's verdict (allow or deny with a risk and reason, or a failed review) and its model | |

- The `sessions` table gains the session's **state** (idle, running, waiting for approval, error), and an `inbox` table holds the items waiting, both updated in the same transaction as their events. The store refuses edits, mode changes, cancellations and deliveries of items no longer in the inbox.
- What the model sees is rendered from these events when each request is built (steers wrapped as messages sent while the agent was working, interrupted tool calls answered, the continue note after a cut-off; [agent-loop.md](agent-loop.md)), so events hold facts, not prompt text.

## Current state comes from queries

**Decided:** a client never builds what it shows about a session *now* by replaying events. Current state (title, archived, state, the inbox, a pending permission prompt) comes from the session's derived tables, read when the client opens the session; the subscription only applies changes on top. A client that has seen only the latest page of history still shows the session correctly.

## Live subscriptions and reconnecting

**Built** (the store's `Subscription` and `history`, `session.subscribe` and `session.history`): latest content first. A subscription sends at most one page of history, the newest; older events are a gap the client fills backward on demand, the way chat clients load history as you scroll up (Matrix's limited sync timeline works this way). A session left alone for a week opens at its latest turn instead of replaying the week.

SQLite can't notify other processes of changes, but the daemon is the only writer, so it just broadcasts each commit in-process.

Subscribing from a cursor, without gaps or duplicates:

1. Subscribe to the in-process broadcast first.
2. Read the newest page of stored events with `seq > cursor` and send it, oldest to newest, after `Head{from_seq, gap}`: `gap` says whether older events between the cursor and `from_seq` weren't sent. A short absence fits in one page, so nothing is missing.
3. Drain the broadcast, skipping anything already sent, send `CaughtUp`, then live events.

If a subscriber falls behind the broadcast buffer, it gets a fresh newest page and `Head` the same way, rather than a replay. The database is the source of truth; the broadcast is only a wake-up signal.

**History pages:** `session.history {session, before_seq, until_seq}` returns the page of events just before `before_seq`, newest first, stopping at `until_seq` (the newest event the client already has, or 0). Scrolling up asks for the next page; the gap is closed when a page reaches `until_seq`.

**Pages are sized by bytes:** a page holds events until the next would exceed its byte budget of 128 KiB of payload, and always at least one, so an event larger than the budget is a page of its own. The budget comes from 175,000 events of 32 local Claude Code sessions, a log of similar shape: the newest 128 KiB held a median of 59 events (10th percentile 17), more than a screen of history. Attachments are outside events (below), so events stay small and pages predictable.

**A client's copy is a window, not a mirror.** The daemon keeps the whole history, and any page can be fetched again, so a client keeps what it's showing plus a budget of its own choosing: it may fill backward while idle up to that budget and drop the pages farthest from view. A phone keeps less than a desktop.

**Reconnecting mid-stream:** the daemon keeps an in-memory accumulator for each block that's still streaming. After `CaughtUp`, it sends a `snapshot` (the response's `seq` and, per streaming block, its index, kind, text so far and `delta_seq`), then live `delta` items. Live items reach a subscription on their own channel, so the daemon drops, per subscriber, any delta whose `delta_seq` the snapshot already covers and any delta for a block already stored; a client applies what it gets. A phone that reconnects halfway through a long answer sees everything so far, with no delta rows ever stored.

**Built** (`Connection` and `SessionFeed` in the client library): a client resumes after losing the connection, e.g. across a daemon restart. The connection reconnects on its next use, retrying with backoff while the daemon is down, but never starts it (a daemon stopped on purpose stays stopped; `daemon restart` starts the new one itself); a call that was in flight fails and isn't repeated, since sends aren't idempotent. The feed yields `Lost`, then resubscribes after the newest event it delivered, so it gets only what it missed (with `Head`, and a gap if that's more than a page).

## Crashes

- Optionally write a `BlockCheckpoint` every few seconds or KB of output, and delete checkpoints once the block completes.
- After a shutdown or crash, an unfinished message becomes `MessageAborted`. Provider streams can't be resumed, and a partial reasoning block without its signature can't be sent back anyway.

## Forks and compaction

- **A fork is a new session** whose first event is `Forked{parent_session, at_seq}`. No parent-pointer chains.
- **Compaction never copies history.** A summary is a `session.compacted` event holding the summary, which replaces everything before it in the log, and a provider's compaction block is stored like any other provider block; both refer back to history. A strategy that keeps its own data, like the summary tree, stores it derived from the log, so it can be rebuilt. Which strategy builds the next request, and from where, is per session ([models.md](models.md#compaction)).

## Attachments

**Built** (the `Blobs` store, the `attachments` table the sweep keeps, `blob.get`, `blob.put`, and Read storing images and PDFs): binary attachments are stored outside the event log and sent only when asked for. An image or PDF read by a tool, or attached by the user, is stored once as a **file named by its BLAKE3 hash** in a `blobs/` folder of the daemon's data directory (e.g. `blobs/3f/a2c1…`); the event holds a reference (hash, media type, size, and for images their dimensions) in place of the content.

- **Files, not SQLite:** SQLite reads blobs faster than files only below about 100 KB; attachments are screenshots and PDFs of megabytes, which would also churn the WAL and swell the database for data written once and read rarely.
- **BLAKE3** is the hash iroh-blobs uses, so the same files can later be served to remote nodes without renaming.
- **The file is in place before its event:** an attachment is written to a temporary file, synced and renamed into place, and only then is the event referring to it committed. A crash leaves at worst a file nothing refers to, never an event pointing at a missing file; a sweep deletes unreferenced files.

- **Clients store before sending:** `blob.put {data}` stores a pasted image (PNG, JPEG, GIF or WebP, scaled down like Read's to 2000 pixels a side) and returns its reference, which `input.send` then carries; the message's images come before its text in the request. A stored image no message refers to is swept at the next start, so `input.send` refuses a reference whose file is gone.
- **Clients fetch on demand:** `blob.get {hash}` returns the content. A client shows a placeholder from the reference and fetches the attachment when it comes into view, so subscribing and paging never carry attachments.
- **Requests to the model resolve references** when they're built, placing the attachment's bytes where the provider expects them. The same hash always yields the same bytes, so requests stay byte-identical for prompt caching.
- **Identical content is stored once,** however many events refer to it.
- Text stays inline: tool output is capped by the tools' own limits ([tools.md](tools.md)), and model text by its output budget.

**Proposed:** compressing attachments (Zed uses zstd), and serving them to remote nodes through iroh-blobs.

## Schema evolution

Every event has a `type` and `version`. Old versions are upgraded **on read** by a chain of pure functions; stored rows are never rewritten. Raw provider payloads are opaque and never upgraded.

## SQLite settings

WAL mode, `synchronous=NORMAL`, a busy timeout, one writing connection behind a lock and a small pool of readers.

## Open

- Whether to write `BlockCheckpoint`s at all, and how often.
- Snapshots: whether loading a long session needs periodic snapshots, or replay from the last compaction is fast enough.

## Sources

- opencode (event store, projector, durable vs ephemeral events): https://github.com/anomalyco/opencode
- Codex CLI persistence policy (drops deltas): https://raw.githubusercontent.com/openai/codex/main/codex-rs/rollout/src/policy.rs
- Codex compaction size problem: openai/codex#24948
- Claude Code resume bugs from broken parent chains: https://github.com/anthropics/claude-code/issues/36583 and community reports
- Zed moving threads to SQLite with zstd: zed-industries/zed#31741
- Goose moving to SQLite: https://goose-docs.ai/docs/guides/sessions/session-management
- Catch-up subscriptions (KurrentDB): https://docs.kurrent.io/clients/rust/v1.2/subscriptions
- Limited sync timelines and backward pagination (Matrix client-server API): https://spec.matrix.org/latest/client-server-api/#syncing
- Internal versus external BLOBs in SQLite: https://www.sqlite.org/intern-v-extern-blob.html
- Preserving thinking blocks: https://platform.claude.com/docs/en/build-with-claude/thinking
