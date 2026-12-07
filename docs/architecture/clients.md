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

**Proposed** (D90), from a survey of Claude Code, Codex (also ratatui), opencode, Gemini CLI, Crush and pi as of December 2026. What nearly all of them share is the baseline; where they differ, the choice is ours.

**Startup.** `hame` opens the latest session whose folder is the current one, or an empty draft there if none; no list first. A draft is only on screen: the session is created when its first message is sent, so opening and closing `hame` leaves nothing behind. `hame --new` and `/new` open a draft. `/resume` (and `hame --resume`) opens a picker: sessions of this folder first, typing filters, Enter opens. With no provider added, the first screen asks for one (below).

**Screen.** Fullscreen on the alternate screen: the transcript scrolls in its own pane and the composer and footer stay at the bottom. Claude Code, Codex and pi all moved to this default in 2026; writing into native scrollback (Codex's old mode) needs per-terminal workarounds, and Windows Terminal drops rows written through scroll regions. Owning the screen means owning what the terminal gave for free:
- Scrolling with the wheel and PageUp/PageDown; scrolling up stops following, and a "↓ N new" marker jumps back.
- Selecting and copying: mouse capture is on, drag selects, release copies (the system clipboard, or OSC 52 over SSH). `/raw` hands the mouse back to the terminal for native selection.
- `/export` writes the transcript to a file, and Ctrl+O opens it in a pager.

**Layout,** top to bottom:
- **Transcript.** User messages with a `›` gutter. Assistant text rendered as markdown (pulldown-cmark), code blocks highlighted (syntect with two-face's syntaxes, as Codex does). Each tool call one line, `● Read src/main.rs`, with its result under it: commands and their output capped at 5 lines with `… +N lines`, edits as a colored diff with line numbers, reads and searches grouped ("Read 3 files, searched 2 patterns"). Ctrl+O expands everything. Reasoning shows as one dim line, expandable. Streaming text commits at newlines, so markdown never re-flows mid-word.
- **Activity line** while a turn runs: `⠋ Running cargo test (12s · esc to interrupt)`, with the retry countdown when there is one.
- **Task list** when the agent keeps one, collapsed to the current task and a count; Ctrl+T shows all.
- **Waiting items,** greyed, above the composer, each with `[send now]`; Up takes the last one back to edit.
- **Composer:** a bordered multi-line box. Its border color shows the permission mode.
- **Footer:** mode, `provider/model` and reasoning level, folder, context used (`42% context`), session cost; hints (`? shortcuts`) when the composer is empty.

**Prompts** render inline where the composer was, as a numbered menu with letter shortcuts, the way every surveyed harness does:
```
  Allow Bash?  cargo test --workspace
  Runs a command that isn't read-only.
› 1. Yes (y)
  2. Yes, and don't ask again for `cargo test *` in this project (a)
  3. No, and tell the agent what to do instead (esc)
```
Questions use the same menu, one question at a time, with a last row for typing your own answer.

**Composer features:**
- **`/` commands:** a popup above the composer filters as you type (exact, then prefix, then substring matches; recently used first); Tab completes, Enter runs. Custom commands from `.hame/commands/*.md` and the user's commands folder, the file's text sent as a message with `$ARGUMENTS` filled in.
- **`@` files:** a popup of fuzzy matches from the daemon's file search (fff, already decided above); Enter inserts the path. The message carries the path; the agent reads it.
- **`!` shell:** `!cargo test` runs the command in the session's shell through the supervisor, shows it in the transcript, and adds the command and its output to the context for the next message.
- **Pastes** over 800 characters or 3 lines collapse to `[Pasted text +120 lines]`, expanded on send. Windows sends pastes as key events, so a burst of keys arriving under 8 ms apart is read as a paste (Codex's measured thresholds). Ctrl+V pastes an image from the clipboard as `[Image #1]`, sent as an attachment.
- Ctrl+G edits the message in `$EDITOR`. Up on an empty composer recalls earlier messages; Ctrl+R searches them.

**Keys** (the common baseline; while a turn runs, Enter steers, as decided in agent-loop.md):

| Key | Action |
|---|---|
| Enter | Send; while a turn runs, steer: delivered once the running tool calls finish |
| Tab | While a turn runs, queue for after the turn; completes in a popup |
| Ctrl+Enter | Send now: interrupt the turn and deliver at once (where the terminal reports it) |
| Ctrl+G | Edit the message in `$EDITOR` |
| Shift+Enter, Ctrl+J, Alt+Enter | New line (Ctrl+J works in every terminal) |
| Esc | Interrupt; in a popup or prompt, close it |
| Shift+Tab | Cycle permission mode |
| Ctrl+C | Clear the composer; twice exits |
| Ctrl+O / Ctrl+T | Expand the transcript / the task list |
| ? | Shortcuts, on an empty composer |

A waiting item shows a clickable `[send now]`, the same as Ctrl+Enter, for terminals that don't report Ctrl+Enter.

**Slash commands** for phase 1:

| Command | Does | Needs from the daemon |
|---|---|---|
| /new, /resume, /rename, /archive | Sessions (/new opens a draft) | — |
| /model [name] | Pick the session's model and reasoning level from the provider's list | `session.set_model`, `provider.models` |
| /mode [name] | Set the permission mode (Shift+Tab cycles) | `session.set_mode` |
| /trust | Trust this folder as a project | — |
| /login, /logout | Add or remove a provider: pick a type, paste the key at a hidden prompt | — (`provider.add`/`remove` exist) |
| /status | Daemon, session, model, mode, context and cost | — |
| /tasks, /export, /raw, /help, /exit | As named | — |
| /cd \<dir\> | Move the session's current folder | `session.set_dir` |

/compact, /fork and /rewind come with compaction and forks.

**Daemon work this needs:**
- `session.set_model`, `session.set_mode` and `provider.models`: in protocol.md's phase 1 list, not built. A session's own model, reasoning level and mode override the config file's for that session and are recorded as events.
- `session.set_dir` for /cd.
- `files.search`: the fff-backed file picker for `@`.
- `blob.put` and attachments on `input.send`, for pasted images: the image is stored like any other attachment and the message refers to it.
- `session.shell` for `!`: runs a command in the session's shell through the supervisor, records the command and its output as an event, and the next request includes them.

**First run.** No provider: a short screen picks a provider type, takes the key at a hidden field and calls `provider.add` (verified). Folder not trusted: the same screen asks to trust it as a project. Both are also `/login` and `/trust` later.

**Built on:** ratatui 0.30 with crossterm; ratatui-textarea for the composer (undo, word movement, wrapping); pulldown-cmark, syntect and two-face for markdown and code; diffy for diffs; one redraw task coalescing frame requests at up to 60 FPS. Snapshot tests with insta on ratatui's `TestBackend`, like Codex's.

**Windows:** Windows Terminal reports Shift+Enter as `ESC[13;2u`, which crossterm passes as separate keys, so the TUI reassembles it; bracketed paste isn't available there (hence the burst detection); key releases arrive and are ignored. Codex keeps a crossterm fork for Windows paste and non-Latin Ctrl shortcuts; we start on upstream crossterm and measure.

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
