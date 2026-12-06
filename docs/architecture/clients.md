# Clients

## Principle: clients are UI only

**Decided:** clients display sessions and send user input and approvals. They don't run agents or tools. All protocol, crypto, transport and reconnect logic lives in one Rust library shared by every client.

## `client` crate (Rust)

The shared client library:

- connect to the local daemon (Unix socket / named pipe) or to any of the user's nodes over iroh, through the same API
- authenticate with the device key
- race entry points and pick the fastest ([networking.md](networking.md))
- subscribe to sessions from a cursor (latest content first, older history paged in on demand) and fetch attachments when shown ([event-log.md](event-log.md))
- send input, answer permission prompts

## Apple app (Swift)

**Decided:** one SwiftUI multiplatform app for iOS and macOS.

- **Uses the `client` crate through UniFFI** (via the `ffi` crate), not a Swift reimplementation. Without this there would be a second, slightly different copy of the networking and security code. iroh itself already uses UniFFI for its official Swift bindings, so this path is proven.
- On macOS it connects to the local daemon over the socket; on iOS over iroh. Same API.
- **The Xcode project is generated with XcodeGen** from a checked-in `project.yml`, so the `.xcodeproj` isn't committed or hand-edited.
- The Rust side ships to Swift as an xcframework (iOS device, iOS simulator, macOS). Open: whether to build it from an Xcode build phase or a separate script, and how to package it (local Swift package vs embedded framework).

### iOS constraints

- iOS suspends apps in the background and their connections die. Don't rely on a persistent connection.
- **Push notifications** for "agent needs approval" and "task done," through the push gateway on the service node ([networking.md](networking.md)).
- When the app opens, reconnect and catch up from the event log with the saved cursor.

## TUI and CLI (Rust)

**Decided:** ratatui for the terminal UI, in the single `hame` binary that also runs the daemon (D42, D52).

**Decided:** sessions are used through a client connected to the daemon (the TUI, later the app), not through one-off CLI commands. The CLI only does what needs no client: managing the daemon (`hame daemon`, `daemon stop`, `status`) and setup local to one machine, like `hame credential …` (credential calls are local-only, so on a headless node the CLI is how a key gets there) and later `hame node add …`.

Build it first: it's the fastest way to exercise the daemon and protocol before any GUI exists.

### The TUI

**Built** (`hame` with no arguments): two screens over one [`Connection`](event-log.md#live-subscriptions-and-reconnecting), so a daemon restart shows "reconnecting" and carries on.

- **Sessions:** the sessions, newest first, with their state and folder, read with `session.list` every second while shown (there's no list subscription). Enter opens one, `n` starts one in the current folder (asking first to trust it as a project if it isn't in one), `a` archives, `q` quits.
- **Chat:** the transcript, built from the session's `SessionFeed`: user messages, the assistant's text, reasoning dimmed, each tool call as its name and main argument with a short result, and the turn's outcome. Live blocks stream in under it and are replaced by the stored block when it completes. PageUp at the top fetches the previous page with `session.history`.
- **State on top of the transcript:** queued and steering items (greyed, from the inbox events), the task list (from `session.tasks` when the session opens, then `task.changed` and `task.deleted`), a status line (state, model, a retry countdown) and the open prompt. If the session is waiting and the open prompt is older than the page received, the TUI pages back until it finds it.
- **Prompts:** a permission prompt shows the tool, what it would do and why it asks: `y` allows, `a` allows and remembers the suggested rules for the project, `n` declines. A question shows its options: arrows move, space picks (for multi-select), Enter goes on, and the last entry types an answer of your own; Esc declines. The first answer from any terminal wins; the prompt closes everywhere when its answer event arrives.
- **Keys** (settling agent-loop.md's open question): Enter queues the message (starting a turn when idle), Tab sends it as a steer, Ctrl+G sends it now (interrupting), Alt+Enter or Shift+Enter adds a line. Up in an empty input takes back the last waiting item to edit. Esc interrupts a running turn, otherwise goes back to the list; Ctrl+C quits.

**Decided:** the file picker for @-mentions (fuzzy, typo-tolerant, recently used files first) runs in the daemon, on [fff](https://github.com/dmtrKovalenko/fff), and clients ask it through the protocol. Files live on the daemon's machine, so remote clients and the app get the same picker. The agent's own Glob and Grep stay on ripgrep's crates ([tools.md](tools.md)).

## Desktop GUI for Linux and Windows (Open, low priority)

The Swift app covers macOS, so a Rust GUI would only serve Linux and Windows. That makes it the lowest-priority client, and the decision can wait.

| | eframe (egui) | GPUI |
|---|---|---|
| Maturity | Stable, on crates.io, widely used | No official crates.io release from Zed yet (as of late 2026); third-party packagings are pre-1.0 and break between releases |
| Look | Functional, tool-like; hard to make polished | Polished; built for text-heavy, fast-updating UI like Zed's |
| Streaming chat, markdown, diffs | Workable, more manual effort | Very good fit |
| Risk | Low | High churn; tracking Zed's internals |

Lean: GPUI if it has an official release by the time we get there, otherwise eframe.

## Android (later)

UniFFI also generates Kotlin, so an Android app could share the `client` crate the same way.
