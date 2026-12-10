# Clients

## Principle: clients are UI only

**Decided:** clients display sessions and send user input and approvals. They don't run agents or tools. All protocol, crypto, transport and reconnect logic lives in one Rust library shared by every client.

## Across machines

**Decided:** a client sees every session on every one of your nodes, and talks to each session's host directly.

- **A client on a node goes through its own daemon (built).** The TUI connects to its daemon's tunnel socket, names the host's key and pipes the control service through it, running the handshake end to end with the host; the host sees that node's key, which is the device asking, so its policy for your other devices applies to the right one ([identity.md](identity.md#what-your-devices-may-do-on-each-node)). One key per machine: a second iroh endpoint with the same key would fight the daemon's over relays and address lookup.
- **A client with no daemon connects directly** with its own device key, over iroh through the `client` crate: the phone, which has none.
- **Forwarding is the fallback** when a client can't reach the host, e.g. a node reachable only over Tailscale and a phone not on the tailnet. One of your nodes that can reach it pipes a stream encrypted end to end between the client's key and the host's, so the host still sees the client and applies its policy, and the forwarder reads nothing ([networking.md](networking.md#forwarding)).
- **The list comes from the session directory** that gossip keeps on every node ([networking.md](networking.md#the-session-directory-and-presence)), so any connected node can supply it. Built: `/resume` lists this machine's sessions, then each other node's with its name (and "offline" when it is), and opening one on another node switches to that node through the tunnel.
- **Grouped by project across nodes:** a workspace's session first, then each project once, with each node that has it and that node's manager and sessions under it ([messaging.md](messaging.md#managers-and-subagents)). An offline node stays in the list, greyed, with its last known state.
- **A new session asks which node,** defaulting to this one; if the project isn't there, it offers to sync it first ([projects.md](projects.md#getting-a-project-onto-another-node)).
- **Prompts from any node reach every client** (the first answer wins, within each node's policy), and a session not on screen that's waiting shows as an indicator, e.g. "windows: 1 waiting for approval".
- **Offline nodes** can be browsed as last known but not sent to until they're back; holding messages for them is store-and-forward (phase 6).
- Running `hame` in a folder still opens this node's latest session there (D90); the rest is `/resume` and the app.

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

### Projects and their sessions

Picking a project shows its manager on that node with every session under it, those it started and those you did ([messaging.md](messaging.md#managers-and-subagents)); you can open any of them, or start a new one.

## TUI and CLI (Rust)

**Decided:** ratatui for the terminal UI, in the single `hame` binary that also runs the daemon (D42, D52).

**Decided:** sessions are used through a client connected to the daemon (the TUI, later the app), not through one-off CLI commands. The CLI only does what needs no client: managing the daemon (`hame daemon`, `daemon stop`, `status`) and setup local to one machine, like `hame credential …` (credential calls are local-only, so on a headless node the CLI is how a key gets there) and later `hame node add …`.

Build it first: it's the fastest way to exercise the daemon and protocol before any GUI exists.

### The TUI

**Proposed** (D90), from a survey of Claude Code, Codex (also ratatui), opencode, Gemini CLI, Crush and pi as of December 2026. What nearly all of them share is the baseline; where they differ, the choice is ours.

**Startup.** `hame` opens the latest session whose folder is the current one, or an empty draft there if none; no list first. A draft is only on screen: the session is created when its first message is sent, so opening and closing `hame` leaves nothing behind. `hame --new` and `/new` open a draft. `/resume` (and `hame --resume`) opens a picker: sessions of this folder first, typing filters, Enter opens. With no provider added, the first screen asks for one (below).

**Screen.** Fullscreen on the alternate screen: the transcript scrolls in its own pane and the composer and footer stay at the bottom. Claude Code, Codex and pi all moved to this default in 2026; writing into native scrollback (Codex's old mode) needs per-terminal workarounds, and Windows Terminal drops rows written through scroll regions. Owning the screen means owning what the terminal gave for free:
- Scrolling with the wheel and PageUp/PageDown; scrolling up stops following, and a "↓ N new" marker jumps back.
- Selecting and copying: mouse capture is on, drag selects, release copies (the system clipboard through arboard, or OSC 52 over SSH). `/raw` hands the mouse back to the terminal for native selection.
- `/export` writes the transcript to a file, and Ctrl+O opens it in a pager.

**Layout,** top to bottom:
- **Transcript.** User messages with a `›` gutter. Assistant text rendered as markdown (pulldown-cmark), code blocks highlighted (syntect with two-face's syntaxes, as Codex does). Each tool call one line, `● Read src/main.rs`, with its result under it: commands and their output capped at 5 lines with `… +N lines`, edits as a colored diff (an edit carries only the text it changes, not where it is in the file, so lines aren't numbered), reads and searches grouped ("Read 3 files, searched 2 patterns"). Ctrl+O expands everything. Reasoning shows as one dim line, expandable. Streaming text commits at newlines, so markdown never re-flows mid-word.
- **Activity line** while a turn runs: `⠋ Running cargo test (12s · esc to interrupt)`, with the retry countdown when there is one.
- **Task list** when the agent keeps one, collapsed to the current task and a count; Ctrl+T shows all.
- **Waiting items,** greyed, above the composer, each with `[send now]`; Up takes the last one back to edit.
- **Composer:** a bordered multi-line box. Its border color shows the permission mode.
- **Footer:** mode, `provider/model` and reasoning level, folder, context used (`42% context`); hints (`? shortcuts`) when the composer is empty. Cost waits on per-model prices, which `provider.models` doesn't carry.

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
- **`/` commands:** a popup above the composer filters as you type (prefix, then substring matches); Tab completes, Enter runs (or completes a command that takes arguments). Custom commands from `.hame/commands/*.md` and the user's commands folder, the file's text sent as a message with `$ARGUMENTS` filled in.
- **`@` files:** a popup of fuzzy matches from the daemon's file search; Enter inserts the path. The message carries the path; the agent reads it.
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
| Shift+Tab | Cycle permission mode: ask, accept edits, read-only (auto and allow all only through /mode) |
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
| /approve | Run the call auto mode last blocked: sends "I approve the blocked … call" as the person's message, which the reviewer sees when the agent tries again | `input.send` |
| /trust | Trust this folder as a project | — |
| /login, /logout | Add or remove a provider: pick a type, paste the key at a hidden prompt | — (`provider.add`/`remove` exist) |
| /devices | Your devices, "Add a device" (shows a link, then the request with its code to approve with your passphrase) "Remove <device>" (for good, with your passphrase) and "Open <node>", which puts that node on screen with its projects to start in and sessions to resume, its name before the folder in the footer; on a machine in no network, start one or join with a link | — (`device.status`, `network.create`, `pair.invite`, `pair.approve`, `network.join`) |
| /status | Daemon, session, model, mode and context | — |
| /tasks, /export, /raw, /help, /exit | As named | — |
| /cd \<dir\> | Move the session's current folder | `session.set_dir` |

/compact, /fork and /rewind come with compaction and forks.

**Daemon calls the TUI uses** beyond sessions, input and prompts:
- `session.set_model`, `session.set_mode` and `provider.models`: a session's own model, reasoning level and mode override the config file's for that session, recorded as `session.settings_changed`.
- `session.set_dir` for /cd.
- `files.search` for `@`, with `files.picked` when a file is chosen: fuzzy matching with typos through fff (`fff-search`). Each project gets one picker: a scan of its files (following ignore files) plus a watcher, so a new file shows up in about 110 ms. A followed session holds its project's picker; once nothing holds it for `stop_watching_after` (default 10 minutes, or never), it's dropped, because fff can't pause a watcher and a 68k-file picker holds 41 MB against 17 MB for a plain walk. A first search waits up to 1 s for the scan and answers `scanning` if it isn't done, so the client asks again. Files the person picks and files the agent reads or edits count as used and rank higher, kept per file in an LMDB database under the data folder; recently changed files rank first for an empty query. `notify` is pinned to 9.0.0-rc.8: fff's debouncer fork asks for `9.0.0-rc.3`, which Cargo also matches to rc.9 and 9.0.0, and it doesn't compile against those.
- `blob.put` for pasted images, then carried by `input.send` as attachments.
- `session.shell` for `!`: the daemon owns the command, not the call, so it outlives the client and a daemon restart (the next daemon waits on it, like a tool call's command). An interrupt stops it, and so does the 10-minute limit, the Bash tool's longest. Its output reaches the model with the next delivered message.

**First run.** No provider: a short screen picks a provider type, takes the key at a hidden field and calls `provider.add` (verified). Folder not trusted: the same screen asks to trust it as a project. Both are also `/login` and `/trust` later.

**Architecture.** The screen is made of a few generic pieces, so a feature is data for one of them, not a view of its own. Codex shows both sides: its small `Renderable` trait composes well, while its bottom-pane view trait grew about 40 feature hooks (`try_consume_approval_request`, `current_patch_approval`, …). The rule here: feature behavior lives in the model and the action handler, never as a new method on a view trait.

- **Model:** the session as the TUI knows it, folded from the feed (transcript entries, live blocks, inbox, tasks, the open prompt, model, mode, usage). Plain data, no drawing, tested without a terminal.
- **Action:** one enum for everything the user can make happen: send (steer, queue, now), interrupt, answer a prompt, set the model or mode, open or close a view, copy, quit. Keys, slash commands, menu picks and clicks all produce actions, and one handler runs them. Views never call the daemon; the handler does, and results come back as model updates.
- **Renderable:** anything drawn: `render(area, buf)`, `height(width)`, `cursor(area)`. Containers compose them (a column, a flex column, an inset), so a screen is a composition, not layout code.
- **Cells:** the transcript is a list of cells, each a renderable that can collapse and gives the text to copy. A tool call's cell asks a **tool renderer** registered by tool name (Bash, Read, Edit and Write as diffs, Glob and Grep grouped, the task tools, a generic one for any other tool), so a new tool is one renderer.
- **Views:** the bottom pane is a stack of views over the composer, with one small trait: a renderable that takes keys and pastes and answers ignored, handled (maybe with an action) or done (maybe with an action). There are four:
  - **Composer:** the text box, with its paste, history and completion triggers.
  - **Menu:** a filterable list of items, each a label, a detail, an optional shortcut letter and the action it runs, with optional multi-select and a row for typing your own answer. The `/` and `@` popups, the model, mode, resume and provider pickers, permission prompts and questions are all menus, built from data.
  - **Form:** labeled fields, secret ones masked: provider setup and /rename.
  - **Pager:** full-screen scrollable text: the expanded transcript, help, the task list.
- **Prompts are derived, not pushed:** while the model has an open prompt, the stack shows the menu built from it; when its answer event arrives from any client, the model drops it and the menu goes.
- **Commands:** a registry of name, description, argument hint, when it's available, and the action it makes. Built-in and custom (file) commands share it; the `/` menu and `/help` read it.
- **Keymap:** a table from context (composer, menu, pager) and key to action. The help screen and the footer hints are generated from it, so they can't drift from the real bindings.
- **Shared renderers:** markdown, highlighted code, diffs and "… +N lines" truncation are functions returning lines, used by cells and the pager alike. Colors come from one theme of named styles (user, tool, error, dim, each mode).
- **Redraws:** anything that needs a frame asks one scheduler, which coalesces requests and draws at most 60 times a second.

Modules: `tui/model`, `tui/action` (with the handler), `tui/keymap`, `tui/commands`, `tui/frame` (the redraw scheduler), `tui/render` (renderable, containers, markdown, code, diff, theme), `tui/screen` (the rows around the transcript), `tui/select` (mouse selection and copy), `tui/burst` (Windows pastes and escape sequences arriving as keys), `tui/transcript` (cells, tool renderers), `tui/views` (composer, popup, menu, form, pager, prompts as menus).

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
