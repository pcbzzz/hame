# The daemon

## One per machine

**Decided:** every client on a machine talks to one daemon, however it was opened (CLI, TUI, desktop app).

### A lock file plus the socket (Decided, built)

The socket and lock live in a private runtime folder (`0700`): `$XDG_RUNTIME_DIR/hame` on Linux, the state folder on macOS, a named pipe on Windows ([development.md](../development.md)).

On Windows, "private" means a DACL letting in only the user and SYSTEM, with inherited entries cut off; a folder passes it on to everything inside. The pipe gets the same DACL, since by default any user may open a pipe for reading, and it refuses remote clients. Pipe names are one global namespace, so another user could create the daemon's pipe first; each end of a local connection therefore checks that the other runs as the same user (the client by the server's process, the server by the client's), and refuses it otherwise. On Unix the same check compares the peer's uid.

1. Take an exclusive OS lock on `daemon.lock` (std's file lock), held for the daemon's whole life. If another process holds it, a daemon is already running: exit with "a daemon is already running". Clients don't look at the lock; they connect to the socket.
2. Holding the lock, remove any socket file left by a crashed daemon, then bind the socket (`0600`).
3. On exit, the socket is removed and the lock released. After a crash, the OS releases the lock automatically, so it can never go stale.

Why not the socket alone: two daemons starting at the same moment could each decide the other's socket is stale and delete it. The lock makes exactly one of them win. Connecting clients are also checked against the daemon's own OS user ID, on top of the file permissions.

Socket paths are limited to about 104 bytes on macOS (108 on Linux); a daemon whose socket path is too long fails with a clear error suggesting a shorter `HAME_HOME`.

### Starting it

- **Clients start it when needed.** A client connects; if nothing answers, it starts the daemon detached (a session of its own with no controlling terminal, working in the data folder, output to the daemon log) and retries with a short backoff. The daemon keeps the client's environment and umask: commands get their environment from a snapshot of your shell ([tools.md](tools.md#bash)), and files agents write should get the user's usual permissions.
- **Optionally as a service.** Register with launchd (macOS) or systemd (Linux user service) so the node stays reachable from other devices when no local client is open. Headless nodes (servers, the x86 box) always run this way.

### Restarts and upgrades: drain, then resume

**Decided:** restarting the daemon, for an update or by hand, never interrupts a turn. The old daemon brings every session to a safe point and exits; the new one picks each turn up as if it had never stopped.

- **A restart is asked for explicitly**, with `daemon.restart` (`hame daemon restart`; later also self-update, and a client newer than the daemon). A stop (`hame daemon stop`, ctrl+c, SIGTERM from launchd or systemd) is a shutdown, and a crash is neither: after both, the next daemon ends the turns that were running as interrupted ([agent-loop.md](agent-loop.md#restarts)).
- **Draining:** no new model request, tool batch or turn starts. Responses already streaming finish and are recorded; built-in tools already running finish and record their results. Commands don't hold up a drain: they run under the supervisor and the new daemon waits on them again. A session waiting for a permission answer, or backing off before a retry, is already at a safe point. Messages sent meanwhile wait in the inbox. No timeout: a stalled stream already fails on the HTTP read timeout (300 s), and a live one ends at its output limit.
- **Handing over:** once nothing is in flight, the old daemon writes the sessions it paused to a file in the data folder, answers the restart call and exits, releasing the lock. The client that asked starts the new daemon, from its own binary, the way it auto-starts one.
- **Resuming:** the new daemon reads and deletes that file before anything else, then continues each listed session from its event log: tool calls from the last response without results are checked and run (an open permission prompt is asked again under the same id, and calls already allowed in the batch run without asking again); otherwise the next request is sent; with no turn open, the inbox is delivered as usual. Messages sent while draining, to a session with no turn running, are delivered too: on every start, the daemon delivers waiting messages left after a finished turn.
- **Client connections** drop with the old daemon; the `client` crate resumes each subscription from its cursor, so there are no gaps.
- **Running commands** are owned by the process supervisor (below), which outlives the daemon: draining doesn't wait for them, and the new daemon reattaches.
- Protocol versions are negotiated, so an older client keeps working against a newer daemon within a supported range.

If the daemon crashes mid-drain, the file is never written, and the next daemon ends the running turns as interrupted.

## Process supervisor

**Decided:** commands run under one shared **process supervisor**, not as direct children of the daemon.

```
daemon v1.4 ──► supervisor v1.4 ──► cargo build
                                ├─► npm run dev
                                └─► pytest
```

- **It outlives the daemon.** A daemon update or crash doesn't kill a long build or a dev server; the next daemon reconnects and keeps reading their output.
- **It does almost nothing:** start processes, pass signals, report exit status, as its own service on the same RPC layer, with a small set of methods and its own protocol version ([protocol.md](protocol.md)). Permissions, timeouts, truncation and events all stay in the daemon.
- **Output goes straight to a file (built).** Each command's stdout and stderr share one file, in the order produced, like a terminal shows them. The daemon names the file when it starts a command (the session's tasks folder, [tools.md](tools.md#session-folders), so agents can read it); the supervisor keeps its own records in `state/processes/<id>/`. The process writes there directly; the supervisor never copies output, so output survives even a supervisor crash, and the daemon reads it from any offset. Agents can still separate the streams per command (`2>errors.txt`).
- **Each command runs in its own process group (built),** with stdin closed, so a signal reaches everything it started (`bash -c 'sleep 100 & …'` stops entirely). On Windows, which has no process groups or signals, each command gets its own Job Object instead, and stopping it terminates the job. Terminal support comes later, with the remote terminal.
- **Exits are recorded on disk** (`exit.json`), and a daemon watching for exits (`process.watch`) first gets every command that ended and isn't forgotten, then each one as it ends, so a daemon that was down when a command finished still finds out.
- **It's the same binary,** started as `hame supervisor`.
- **The daemon starts it when needed,** the way clients start the daemon: it connects to the supervisor's socket and, if nothing answers, starts `hame supervisor` detached and retries. The supervisor's lock guarantees one. The daemon keeps one connection and one `process.watch` stream open for the exits.
- **When an update changes the supervisor,** the old one keeps its existing processes, new commands go to a new one, and the old one exits after its last process finishes. At most two exist briefly. The versions folder keeps the old binary on disk until nothing uses it ([development.md](../development.md)).
- **No leaks.** A supervisor exits on its own after 30 seconds with no processes and no daemon connected. Each has a known socket in the runtime folder, so a starting daemon finds the live supervisor and reattaches; finished commands are deleted once the daemon has recorded them, and any left over are cleaned up after 7 days.
- **If the supervisor itself crashes,** its commands keep running: on Unix a parent's death doesn't kill its children, and commands here have no terminal and write to files, not pipes. Each command's pid and OS start time are recorded when it starts. The next supervisor stops any leftover group it can positively identify (same pid *and* start time, so a reused pid is never touched) and reports those commands as lost, with their output intact. Keeping the supervisor tiny is what makes this rare.

## Where sessions live

Sessions belong to projects, which belong to workspaces, with settings cascading from global to workspace to project to session. See [projects.md](projects.md).

## Sessions are event-sourced

**Decided:** a session is an append-only log of events. Everything else (current state, UI views, history) is derived from it.

Example event kinds: user message, model output (streamed in chunks), tool call requested, permission requested, permission answered, tool result, inbound message from another session, outbound message, session metadata change.

Why:

- **Reconnecting is cheap.** A client subscribes with its cursor ("my copy ends at event 4182") and gets the latest content at once; anything older it missed is paged in as it scrolls back. A phone waking from sleep shows the current turn immediately.
- **Many viewers.** The desktop app and the phone can watch the same session live.
- **Crash recovery and history** come from the same log.
- **Permission prompts go to every connected client** of the owner. The first answer wins and is itself an event, so the other clients' prompts disappear.

The table layout, durable vs live-only events, reconnecting mid-stream, compaction and schema evolution are in [event-log.md](event-log.md). In short: only completed blocks are stored; streaming deltas are broadcast live but never written.

## Storage

**Decided:** SQLite per daemon (D41), in WAL mode with one writer task. **Proposed** layout: session event logs ([event-log.md](event-log.md)), projections like the session list, and local caches of the device list, grants and the session directory. Large content goes in a content-addressed blob store instead of event rows.

## Isolation

One crash shouldn't take down every session. Options:

1. **Each session in its own child process,** supervised by the daemon. Strongest isolation, more IPC.
2. **Sessions in-process, commands in separate processes.** Most crashes and hangs come from the programs agents run, so this gets most of the benefit cheaply.
3. **Everything in-process** and rely on Rust's safety plus careful panic handling.

**Decided:** option 2, keeping the session interface clean enough to move to option 1 later. Commands run under the process supervisor (above). Built-in file tools (Read, Write, Edit, Glob, Grep) are our own code and finish quickly, so they run inside the daemon.

## Sessions only act on their own node

A session runs on one node (its **host**): the agent loop, model calls, event log and all of its tool calls. To get work done on another node, it sends a message to a session there, usually that project's manager ([messaging.md](messaging.md#managers-and-subagents)).

Open: should sessions be able to **migrate** between nodes (e.g. move a long-running session from a laptop to a server before closing the lid)? The address design in [networking.md](networking.md) allows it via redirects, so we don't need to decide now.
