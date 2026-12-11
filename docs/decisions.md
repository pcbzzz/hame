# Decisions

A running log of decisions, newest at the bottom. Each entry says what was decided and why. When a decision changes, edit its entry so the log always describes the current design.

### D1. One daemon per machine, many clients
All clients on a machine talk to a single daemon. Sessions, tools, MCP servers, credentials and storage live in the daemon; clients are UI only.
**Why:** one owner for state; several clients can share a session; sessions outlive clients.

### D2. Sessions are append-only event logs
**Why:** gap-free reconnects with cursors, many simultaneous viewers, history and crash recovery from one mechanism, permission prompts answered from any client.

### D3. Rust for the daemon, shared client library and terminal client
**Why:** reliable long-running daemon, strong networking ecosystem (iroh), one shared client core for every platform.

### D4. iroh for remote and node-to-node transport
**Why:** dial by key, NAT traversal with relay fallback, end-to-end encryption, stable 1.0 protocol and API, multiple protocols (ALPNs) on one endpoint. WebRTC adds signaling/TURN infrastructure and mainly pays off for browser clients, which can instead use the same JSON protocol over WebSocket (D55); libp2p is heavier than needed.

### D5. Mobile and remote access must work away from home
No requirement for same network, port forwarding or a VPN. (Follows from D4.)

### D6. Every user runs their own daemons; a daemon has one owner
Multi-user means users connecting their own networks through grants, not users sharing a daemon.

### D7. No accounts; identity is a user keypair that signs a device list
**Why:** a server can't add devices or forge grants; nothing about the user beyond public keys is stored anywhere; any server-side infrastructure becomes optional and self-hostable.

### D8. Every node authorizes every connection itself
Own device (current device list, not revoked) → that device's scopes; valid grant → only what it covers; otherwise close. Knowing or reaching a node grants nothing.

### D9. Cross-user access through signed, narrowable, revocable grants
The same mechanism covers a user's own sessions with a broad default grant.

### D10. Node-to-node messages use an envelope that supports forwarding from day one
Routing header readable by forwarders; payload end-to-end signed and encrypted. v1 only sends directly, but forwarding, gateways and store-and-forward can be added without a protocol change.

### D11. Messages from other users are untrusted input
Marked as untrusted to the model, can't trigger tool use without approval, limited by grants.

### D12. One SwiftUI multiplatform app for iOS and macOS, using the Rust client through UniFFI
**Why:** one Apple codebase; no second implementation of networking and security in Swift.

### D13. ratatui for the terminal client, built first
**Why:** fastest way to exercise the daemon and protocol.

### D14. Sessions interact only by sending messages; no remote exec
A session runs tools only on its own node. Work on another node happens by messaging a session there. The daemon, not the agent, keeps track of which sessions exist and what they're doing; the exact shape (managers, subagents, threads, the ledger) is in [messaging.md](architecture/messaging.md) (D95).
**Why:** remote exec is remote code execution, while a message leaves the decision with the node doing the work, under its own policy. Agents are bad at remembering where things are, so the daemon tracks it instead. Delegation, chat and cross-user collaboration become one mechanism.

### D15. Design thoroughly before building
Write the design down in `docs/` and settle the expensive-to-change parts (identity, envelope, session model) before scaffolding code.

### D16. XcodeGen for the Apple project
The Xcode project is generated from a checked-in `project.yml`; the `.xcodeproj` is not committed.
**Why:** reviewable, merge-friendly project definition; no hand-edited project files.

### D17. The daemon tracks projects across nodes; agents refer to them by name
Sync destinations come from the project registry, so repeated syncs are no-ops and always land in the same place. Git repos sync the git way, with your own node as the remote (D69).
**Why:** agents re-download, copy to new locations and look in the wrong places when they have to remember paths.

### D18. Build in phases, starting with local basics
One machine and a terminal client first, then outward: more providers, remote clients, the Apple app, multi-node, multi-user, the service node. See [roadmap.md](roadmap.md). Shapes that are hard to retrofit (device key, event log format, envelope, append-only history) are designed in from phase 1.

### D19. A remote terminal into your own nodes
Any of your clients can open a terminal on any of your nodes. It's a human at a keyboard, not an agent, so it fits with D14. Planned for phase 2.

### D20. Session history sent to models is append-only
Requests are built from the event log and earlier turns are never rewritten; new context (like the per-turn ledger) is appended as new messages. Only a compaction, which the session's history strategy decides (D23), starts a request from somewhere new.
**Why:** keeps prompt caches warm and keeps providers' opaque reasoning blocks valid; newer Claude models check that earlier history wasn't edited.

### D21. Our own `llm` crate for model providers
One canonical conversation model, one trait, one adapter per API. See [models.md](architecture/models.md).
**Why:** generic multi-provider crates flatten raw reasoning blocks, cache-stable requests and provider-specific controls, which this project depends on.

### D22. Each model defines its own reasoning levels
Each model's levels come from its provider's model list; clients show those, and with none chosen the model's own default applies. On a model change, the level maps to the nearest one by position.

### D23. Pluggable history strategies decide how history becomes a request
A session's strategy builds each request from its events and its own derived data, keeps that data up after each turn, may give the agent tools, and does `/compact`. Built in: the provider's own compaction (the default where it exists), our own summary with nothing replayed after it, and later a summary tree with a `zoom` tool. The ledger and the rest of the context state are rebuilt in full after any compaction. See [models.md](architecture/models.md#compaction).
**Why:** a summary adds a compaction point while a summary tree replaces history replay altogether, so the pluggable part has to be the whole of how a request is built; keeping the ledger out of summaries means a manager's threads and subagents survive whatever a summary drops.

### D24. Providers sync between nodes, chosen per node at pairing
A new node gets all, selected or no providers. Their secrets are encrypted per node; revoking a node prompts rotating the keys it held. See [providers.md](architecture/providers.md).

### D25. Fallback is an ordered list of models
An optional list of `provider/model` entries, set like any setting; a session moves to the next on a rate or quota limit and back when an earlier one resets, with entry state shared across nodes. Each provider is one account, so several accounts, a subscription then API credits, or another model entirely are all the same list. See [providers.md](architecture/providers.md).
**Why:** one mechanism covers every failover case, and nothing needs configuring until you want it.

### D26. Phase 1 starts with Anthropic, API key only
Other login types come later through provider plugins (D33).
**Why:** Anthropic does not allow third-party apps to offer Claude subscription login or handle its tokens; the API key is the supported route. See [providers.md](architecture/providers.md).

### D27. The project is called `hame`
Cargo package names carry the prefix (`hame-proto`); crate folders don't. The command is `hame` too, with no alias for now. A real product name comes later.

### D28. Crates are created only when they have code
No empty crates scaffolded ahead of time. Phase 1 needs `proto`, `llm`, `daemon`, `client` and `hame` (the binary, which also holds the TUI).

### D29. Sessions and file tools run in the daemon; commands run under a process supervisor
One shared supervisor runs every command and outlives the daemon, so updates and daemon crashes don't kill running builds or servers. It exits once it has no processes and no daemon. See [daemon.md](architecture/daemon.md).

### D30. macOS, Linux and Windows from phase 1
The daemon, supervisor and tools work on all three before anything goes between machines. Local connections use the `interprocess` crate (a Unix socket, or a named pipe on Windows); commands stop through process groups on Unix and Job Objects on Windows.
**Why:** the main use is sessions on a Mac and a Windows machine reaching each other, so a Windows node can't be an afterthought.

### D31. The control protocol is typed
Message types are defined in Rust in `proto` and shared by the daemon and every client. Encoding and framing are in D55.

### D32. The phase 1 tool set follows Claude Code's tools
Claude Code's tools are the baseline list; each is built once hame has what it needs (e.g. web tools, subagents and skills come later).
**Why:** models are heavily trained on tools of this shape, and it's a proven, complete set for coding work.

### D33. Plugins are written in Luau; tools come from MCP
Luau, embedded through `mlua`, for providers and login flows, hooks and commands. Plugins reach the outside world only through host functions that enforce what the user approved. Tools are added through MCP servers. Provider plugins plug into the daemon's agent loop at the provider boundary (auth only, adjustments, or a full adapter); they never run the loop. See [plugins.md](architecture/plugins.md).
**Why:** a sandbox built for untrusted code, small and easy to write, readable before approval; the daemon holds credentials and conversations, so plugins must not get ambient access.

### D34. Workspaces hold projects; projects hold sessions
A workspace is a root folder (e.g. `~/Projects`) that groups projects and supplies defaults; a project is a folder you've added (trusted, D57), inside a workspace or on its own; a session is one conversation in a project, and every session belongs to one. Settings cascade global → workspace → project → session. See [projects.md](architecture/projects.md).

### D35. Privately licensed for now
No open-source license; the code is private. Can be revisited later.

### D36. Edit is exact string replacement, and requires a Read first
The edit is refused if the file changed since the session last read it.
**Why:** models are trained on this shape, and agents never overwrite changes they haven't seen.

### D37. Bash behaves like Claude Code's Bash tool
Parameters `command`, `description`, `timeout`, `run_in_background`, with companion tools for background processes. The working directory carries over between calls while it stays inside the project; environment variables and other shell state don't.
**Why:** models are trained on this exact shape.

### D38. Permission modes: ask, accept edits, auto, read-only, allow all
Built-in protections, then deny rules, then ask rules, then allow rules, then the mode. Allow rules and looser modes come only from your global config and your approvals (D68). Auto mode uses a reviewer model through the `llm` crate. See [tools.md](architecture/tools.md).

### D39. No OS sandbox for commands
Safety comes from permission rules, modes, the auto-mode reviewer and the built-in protections. Can be revisited later.

### D40. Follow the big harnesses on the model-facing side
Tool names, parameters, descriptions, behaviors and prompt conventions follow what Claude Code and Codex do, unless there's a clear reason to differ.
**Why:** models are trained heavily on those harnesses, so matching them gets better behavior for free.

### D41. Toolchain: edition 2024, tokio, rusqlite, thiserror/anyhow, tracing, clap, interprocess
SQLite over RocksDB: the data is relational, write volume is small, and it builds everywhere. See [development.md](development.md).

### D42. One `hame` binary for the CLI and TUI
No arguments opens the TUI; subcommands are the CLI.

### D43. Three layers of tests
Recorded provider traffic for adapters, a scripted fake model for the agent loop, and end-to-end tests that drive a real daemon through `client`.

### D44. The daemon makes and keeps the device key
Generated on first start and kept in the daemon's secret store; `hame-identity` defines the key type and checks the device list.

### D45. Tool calls from one response run in parallel
All results are recorded and sent back together in one message.

### D46. Messages sent mid-turn steer by default, with send now and queue as options
Steer delivers at the next safe point in the turn (after the whole tool batch), as Claude Code does; send now interrupts the turn and delivers at once; queue delivers after the agent fully stops. See [agent-loop.md](architecture/agent-loop.md).

### D47. Stop reasons, interrupting and session states as in agent-loop.md
Max tokens and refusals aren't errors; retryable errors retry or fail over; permanent errors put the session in a retryable error state. Interrupting records partial output as aborted and gives unfinished tool calls an "interrupted" result. Sessions have explicit states (idle, running, waiting for approval or answer, retrying, paused, error).

### D48. Changing context is appended, never written into the prompt
Tools, base instructions and instruction files form a fixed prefix. The environment (directory, date, git, model, permission mode) starts as the first message, and changes are appended as small updates against that baseline, like Codex. Switching modes never invalidates the cache. See [context.md](architecture/context.md).

### D49. Base instructions per model family
Claude-family models get a Claude Code–style prompt, GPT-family models a Codex-style one, others a generic default. Written by us, not copied.

### D50. Instruction files: AGENTS.md first, CLAUDE.md as fallback
Per folder: `AGENTS.override.md`, then `AGENTS.md`, then `CLAUDE.md`. Global file, then the workspace root down to the working directory; subfolders load lazily; `@path` imports; 32 KiB default budget.

### D51. XDG folders on Linux and macOS
`~/.config/hame`, `~/.local/share/hame`, `~/.local/state/hame`, `~/.cache/hame`, with a `HAME_HOME` override. No new dot folder in the home directory. See [development.md](development.md).

### D52. One binary everywhere, installed in one place
The daemon is the same `hame` binary (`hame daemon`). The Mac app and the CLI installer install it into the same versions folder and share whatever is already there. Adding it to the PATH is done by the CLI installer or an option in the app's settings.

### D53. Edited instruction files become one squashed update
Compared against the last version the model saw when the next request is built, so several saves become one update and a reverted edit becomes none. The agent's own edits produce no update.

### D54. Updates hand sessions over in place
The new daemon starts alongside the old one, takes over the listening socket, and takes each session at its next safe point; a session mid-response moves once that response finishes. Each session has one owner at a time. Running sessions keep going during an update.

### D55. One RPC layer for client and daemon-to-daemon traffic
Our own, over any byte stream (local socket, iroh streams, WebSocket later). Shaped like JSON-RPC without the strict spec, with streams built in. JSON by default, CBOR negotiable. Additive-only versioning within a protocol version. See [protocol.md](architecture/protocol.md).
**Why:** irpc only runs over QUIC, uses postcard (fragile across versions) and is hard to use from a browser; using it only between daemons would mean two RPC systems.

### D56. TOML config files at every level
`~/.config/hame/config.toml` globally; `.hame/config.toml` in workspaces and projects (committable), plus `.hame/config.local.toml` for personal project overrides. Session settings live in the database. Workspaces are registered in the global config. See [config.md](architecture/config.md).

### D57. Projects define trust; adding a project is trusting it
Nothing in a project folder is read until it's added, and sessions only run in added projects. Projects synced from your own nodes arrive trusted; folders from elsewhere ask, wherever they are. Trust is stored in the daemon, never in the repo. See [config.md](architecture/config.md).
**Why:** an agent can clone anything; a cloned folder must stay inert until you decide otherwise.

### D58. Tests run with cargo-nextest
`cargo nextest run --workspace`, never `cargo test`; doctests, when there are any, run with `cargo test --doc`.

### D59. Every request ends with exactly one response; streams send items before it
Cancelling a request ends it with a `cancelled` error response. See [protocol.md](architecture/protocol.md).

### D61. Tool calls from a response cut off by max tokens or a refusal are never run
The adapter marks every tool call in such a response incomplete, even when its input parses, as well as any tool call whose input isn't valid JSON or whose block was never closed. See [models.md](architecture/models.md).
**Why:** a truncated input can still be valid JSON that isn't what the model meant.

### D62. Secrets in the OS keychain, or a private file where there is none
Provider metadata in the database; the secret in the keychain, or `credentials.json` readable only by the user. Keys are checked with a free call when added; calls that add or remove providers are local-only. See [providers.md](architecture/providers.md).
**Why:** headless servers, where daemons often run, usually have no keychain; encrypting the file with a key stored next to it would add nothing.

### D63. Session data and logs are private to the user
The daemon creates the data and state folders readable only by its user.
**Why:** session history and logs hold whole conversations.

### D64. A command's stdout and stderr go to one file, in the order produced
The process writes straight to the file, so the supervisor never copies output and output survives a supervisor crash. Agents separate the streams per command when needed.
**Why:** the order between the two streams can't be rebuilt from separate files, and keeping them on one file descriptor is what lets the process write directly.

### D65. A new supervisor stops commands left running by a crashed one
Each command's pid and OS start time are recorded; a leftover group is stopped only when both match, then reported lost.
**Why:** children outlive their parent on Unix; the start time check means a reused pid is never killed by mistake.

### D66. Hame processes started by other hame processes inherit their environment
The CLI works out its folders from the environment, and the daemon and supervisor it starts inherit that environment, so they work out the same folders. Folders are set only through the XDG variables and `HAME_HOME`.
**Why:** one way to set folders. A process starter that took a folder layout and handed down only part of it would let a child silently use different folders (a test once started a supervisor in the real home folder that way).

### D67. Sessions are used through clients, not CLI commands
The CLI manages the daemon and machine-local setup (providers, later adding nodes); everything about sessions goes through a client connected to the daemon. See [clients.md](architecture/clients.md).

### D68. Only you grant permissions
Allow rules and looser permission modes come only from your global config and from approvals you make in a client, which are stored in the daemon. Workspace and project files can only restrict permissions, and set everything else. See [config.md](architecture/config.md).
**Why:** a repo file, or a `git pull`, must never be able to loosen what an agent may do.

### D69. Git repos sync between your nodes the git way
Your own node is the git remote (a `git-remote-hame` helper over iroh): unpushed commits and branches come along, uncommitted changes follow as a patch, and the target needs no git-host access. Ignored files are never copied unless a project lists them (secrets included, sent encrypted and written private). Folders that aren't repos use file sync. See [projects.md](architecture/projects.md).

### D70. The node with git-host access does the pushing
Work from other nodes comes back to it by fetching over iroh. No keys are copied and no SSH agent is forwarded by default.

### D71. Config changes apply live
The daemon watches the global config always and project and workspace config only while a project is active (a client subscribed, or a session running or with queued input); it re-checks a project's files before a turn starts, so changes made while unwatched still apply. Effective settings stream to clients with `config.subscribe`, and sessions pick changes up at their next turn. See [config.md](architecture/config.md).

### D72. Streaming output isn't stored
Deltas reach subscribers as live items without sequence numbers; a block is stored when it's complete. A client joining mid-response gets a snapshot of the partial response, then the remaining deltas. See [agent-loop.md](architecture/agent-loop.md).
**Why:** the event log stays small and replayable, and late or reconnecting clients still see the response as it's written.

### D73. A restart drains and resumes turns; a shutdown or crash interrupts them
A restart (asked for with `daemon.restart`) stops starting new requests, tool batches and turns, lets what's in flight finish, records the paused sessions and exits; the next daemon continues each from its event log as if it had never stopped. After a shutdown or crash, the next daemon records the partial response as aborted, gives open tool calls an "interrupted" result and leaves the inbox alone. See [daemon.md](architecture/daemon.md#restarts-and-upgrades-drain-then-resume).
**Why:** an update shouldn't cost anyone their turn, and a turn paused at a safe point continues exactly; one daemon at a time keeps a single writer and works the same on every platform. After a crash, a tool's effect is unknown, so the turn can't safely continue.

### D74. Tools load on demand, like Claude Code
Core tools are loaded upfront; other built-ins and every MCP tool are deferred: the model sees their names and loads them with a ToolSearch tool we run ourselves, sent to Anthropic as `defer_loading` definitions and `tool_reference` results. Tools appearing or going away mid-session are added or removed with system messages, so the cached prefix never changes. See [tools.md](architecture/tools.md).
**Why:** MCP servers can bring hundreds of tools; loading them all wastes context and makes the model choose worse. Claude Code and Codex both moved from a size threshold to always deferring, so behavior doesn't depend on how many tools are installed.

### D75. Built-in tools match Claude Code's current tools
Names, input schemas, limits and result shapes follow Claude Code (checked against its binary); descriptions and messages are our own wording. See [tools.md](architecture/tools.md).
**Why:** models are trained on these tools, so matching them gets the best behavior for free.

### D76. Permission rules use Claude Code's syntax and matching
Bash wildcards with a word boundary, gitignore-style paths with `//`, `~/` and `/` anchors, shell commands parsed with the login shell's tree-sitter grammar (bash or zsh) and checked part by part, a fixed read-only command list and protected paths. See [tools.md](architecture/tools.md).
**Why:** a syntax people already know, and its edge cases have been worked through in a heavily used product.

### D77. Methods are types, and every service shares one RPC layer
Each method is a type whose fields are its params, declaring its name and output (and items, for a stream). The control, supervisor and peer services share framing, envelope, handshake and errors, and differ only in their methods. See [protocol.md](architecture/protocol.md).
**Why:** a call can't be paired with the wrong result type, each method's name is written once, and the supervisor stops being a second, differently built protocol.

### D78. A project is moved through hame, not detected after the fact
Moving a project goes through the daemon, which moves the folder and rewrites every path-keyed record in one transaction; a session whose folder disappeared asks where it went. See [projects.md](architecture/projects.md).
**Why:** following a folder automatically needs per-platform identity lookups (file IDs, inodes, volume UUIDs) and still has to ask for moves across disks or on filesystems without stable IDs. Asking covers every case the same way on every platform.

### D79. Subscriptions start at the latest content; history is paged backward
Subscribing sends only the newest page of events after the client's cursor, then live events; older events are fetched backward a page at a time as the client scrolls or idles. Pages are sized by bytes, with at least one event each. Clients never derive current state by replaying events: it comes from the session's derived tables. See [event-log.md](architecture/event-log.md).
**Why:** replaying everything since the cursor makes a long-unvisited session slow to open, especially over the network; chat protocols (e.g. Matrix) solved the same problem this way.

### D80. Attachments live outside the event log
Images and documents are stored once as files named by their BLAKE3 hash in the data directory, written before the event that refers to them; events refer to them by hash, clients fetch them when shown, and requests to the model resolve them when built. See [event-log.md](architecture/event-log.md).
**Why:** attachments are what make events large (screenshots and PDFs run to megabytes); keeping them out of events keeps subscriptions and history pages small, and nothing large is sent until someone looks at it. Files rather than SQLite because SQLite is faster only for blobs under about 100 KB, and BLAKE3 because iroh-blobs uses it.

### D81. Conversation types are wire types; each provider defines its own API types
The canonical conversation types stay in `proto`, since session events store them and clients receive them. `llm` adds only the request, streaming events and the `Provider` trait. Each adapter's module defines its API's wire types as typed serde structs and enums, keeping raw JSON only for blocks it must replay exactly. See [models.md](architecture/models.md).
**Why:** what crosses the wire belongs in the wire crate; typed provider types replace hand-built JSON and `Value` walking, so malformed input is a serde error and request bytes are fixed by the type.

### D82. `llm` builds providers from a shared HTTP client, and callers drive the stream
`llm`'s `Connector` builds an adapter from a provider's definition and secret over the daemon's one HTTP client. A provider's stream is read when the agent loop asks for the next event, with no background task or channel; the server-sent events format is parsed by `eventsource-stream`. See [models.md](architecture/models.md).
**Why:** a client per turn opened a new connection to the API every turn; provider choice in the daemon meant editing it for every new provider; and a caller-driven stream has fewer moving parts and stops reading when the caller stops.

### D83. Models come from the providers' APIs, cached by the daemon
Each provider lists its models (limits and reasoning levels included); the daemon caches the list per provider and refreshes it when the provider is added, daily, and when a session names a model it lacks. The only model id in code is each provider type's default. See [models.md](architecture/models.md#model-catalog).
**Why:** a hardcoded list goes stale with every release and can't cover providers like OpenRouter or a local server; the providers already report what their models can do.

### D84. Providers report quota: plan windows, credits and spend limits
A provider reports what's left of its account's allowance from response headers or stream events, from an optional endpoint call, or as a reset time on a limit error; plugins get the same three hooks. The daemon keeps the latest per provider in memory, shares it over gossip, polls only while a client shows it, and fallback skips entries known to be used up. Throughput limits aren't quota. See [providers.md](architecture/providers.md#quota).
**Why:** providers expose allowance in different places (headers, endpoints, only errors), and users with several accounts need to see what's left and have fallback avoid spending a request to find out an account is out.

### D85. Commands run from a per-session snapshot of the user's shell
On a session's first Bash call the daemon sources the user's rc file in a login shell, once, and keeps the shell options, functions, aliases and whole exported environment in the state folder; each command is a plain `$SHELL -c` that sources the snapshot first. Permission checks use the snapshot's `PATH`. See [tools.md](architecture/tools.md#bash).
**Why:** an interactive startup measured 891 ms here (oh-my-zsh), too slow for every command, and a non-interactive login shell alone skips `.zshrc`, where most PATH changes, aliases and functions live. Codex and Claude Code both snapshot the same way. The whole environment is kept, not just `PATH` as in Claude Code, because the daemon's own environment depends on whoever started it.

### D86. A command's id is its tool call's id, and the daemon starts the supervisor
The daemon starts `hame supervisor` when none answers, as clients start the daemon, and names each command's output file in the session's tasks folder. A restart doesn't wait for foreground commands: the next daemon finds a call without a result by its id and waits on it again, never running it twice.
**Why:** the id ties a running command to its call across restarts without another mapping, and output in the tasks folder is readable by agents, unlike the supervisor's own records.

### D87. Bash runs bash or zsh (Git Bash on Windows), and Windows also gets a PowerShell tool
Bash uses `$SHELL` when it's bash or zsh, else zsh or bash from the usual places; on Windows it uses Git Bash, and the tool exists only where one of these is found. Windows sessions also get a PowerShell tool (PowerShell 7, else Windows PowerShell 5.1), whose permission checks use PowerShell's own parser. The daemon looks for shells once, at start: a restart picks up a new install or `PATH`. See [tools.md](architecture/tools.md#bash).
**Why:** permission checks parse only bash, zsh and PowerShell, and models write bash; a `/bin/sh` fallback would be parsed as bash but could run as dash. Claude Code makes the same choices. Watching for installs and registry `PATH` changes would be a lot of code for something a restart already does.

### D88. PowerShell permissions read the cmdlet, not the spelling
PowerShell rules are `PowerShell(...)`, matched without regard to case after built-in aliases and abbreviated parameters are resolved to their full names. Code that can't be judged before it runs (`Invoke-Expression`, .NET method calls, `Start-Process`, a script block given to an unknown cmdlet, ...) asks, and paths outside the file system ask. One long-running PowerShell parser per daemon parses every command. Bash and PowerShell rules stay separate. See [tools.md](architecture/tools.md#rules).
**Why:** `rm`, `del` and `Remove-Item -Rec` are one command, so text matching would let a deny miss it. PowerShell reaches the registry and .NET through the same commands, so anything a static check can't see has to ask. A parser process per check would pay PowerShell's startup on every command. Claude Code also keeps the two tools' rules apart.

### D89. On Windows, private means only the user and SYSTEM, and both ends of the pipe check the user
Private folders and files get a protected DACL letting in only the user and SYSTEM, and private files are created with it, never briefly open to others. The daemon's and supervisor's pipes get the same DACL and refuse remote clients. A client checks the user that the server's process runs as, and the server checks the client's. See [daemon.md](architecture/daemon.md#a-lock-file-plus-the-socket-decided-built).
**Why:** folders inherit their parent's entries, so a `HAME_HOME` outside the user's profile would let other users read secrets and logs; the default pipe DACL lets everyone read. Pipe names are global and predictable, so without the client's check another user could create the pipe first and receive API keys from `hame provider add`. SYSTEM stays in because Windows services such as roaming profiles and backup run as it, as root can read `0700` folders on Unix.

### D90. A fullscreen TUI that opens the folder's latest session
`hame` opens the latest session in the current folder (or a draft, created as a session only when its first message is sent) on the alternate screen, with `/` commands, `@` files, `!` shell commands, inline numbered prompts, and provider setup in the TUI. See [clients.md](architecture/clients.md#the-tui).
**Why:** the harnesses surveyed in December 2026 (Claude Code, Codex, pi, Crush, opencode) default to fullscreen; writing into native scrollback needs per-terminal workarounds and Windows Terminal drops rows written through scroll regions.

### D91. One auto-mode reviewer, its model chosen per provider
Auto mode has one reviewer: the same gate, context, policy and output on every provider, with the model defaulting per provider (Sonnet 5 for Anthropic, `gpt-5.6-luna` for OpenAI) and overridable in the global config. See [tools.md](architecture/tools.md#auto-mode).
**Why:** Claude Code's auto mode and Codex's auto-review share their shape (rules first, safe calls skipped, a denial back to the agent, fail closed, a cap on denials) and differ mainly in the model and what it sees, so a reviewer per provider would be two copies of one design.

### D92. A project's identity is an id that copies keep
A project gets an id when added; copies hame makes on other nodes keep it and land in that node's default workspace under the project's name, and copies made outside hame are offered a link when their first commits match. A session at a workspace's root is fixed in read-only mode and coordinates the projects' sessions by message. See [projects.md](architecture/projects.md#project-identity).
**Why:** paths and folder names differ between machines (`~/Projects` on a Mac, `~/Developer` on Windows), and a new project may have no git history or remote to match on, so neither can say two copies are one project. A coordinating session that could edit or run commands would do work across every project; read-only keeps the work, and its checks, in each project's own session.

### D93. Global config syncs, machine config doesn't
`config.toml` syncs to your nodes that accept it, each node choosing at any time with `[sync] config` in its own `machine.toml`, which never syncs and holds machine-only settings (shell, workspaces, files) and per-node overrides. A project copy brings its id, its personal config file and its grants; workspace config and grants stay per node. See [config.md](architecture/config.md#syncing-between-your-nodes).
**Why:** your model, instructions and rules are the same wherever you work, but Git Bash paths and workspace folders differ per machine; two files mean the daemon never merges into a file you edit by hand and each machine has a place for exceptions. The choice sits on the receiving node because receiving config means receiving permissions.

### D94. Sync makes the target match the source, when asked
Syncing a project from one node to another makes the target's copy match the source's (branch, commit and uncommitted changes) and refuses if the target changed since hame last wrote it. It runs only when the agent, a person or a message asks; your other nodes appear as git remotes named after them; sending to your own node doesn't ask, and the receiving node may require approval. See [projects.md](architecture/projects.md#getting-a-project-onto-another-node).
**Why:** one rule both ways covers the loop of editing on one machine and testing on another, and brings fixes back, without hame ever merging or overwriting someone's changes; conflicts go to git, which already settles them. Continuous sync would test half-made edits and let both copies change at once.

### D95. A manager per project per node, with subagents as child sessions
Messages to `node/project` reach that project's one long-lived manager on that node, which is fixed in read-only mode and starts subagents for any work that changes files or runs commands. Every session in a project sits under its manager, which exists only once messaged or opened; sessions you start are ordinary, and subagents, the ones the manager starts, take their task as a message and report back in its thread. All of them have the project's permissions on that node. The manager and your own sessions can start subagents; subagents can't. Scripted workflows for managers wait for Luau. Compaction comes into phase 2 for long-lived managers. See [messaging.md](architecture/messaging.md#managers-and-subagents).
**Why:** one session per node and project mixed parallel and unrelated tasks into one context; a session per task lost the standing contact that knows the node. A manager that delegates keeps both, matches how the workspace session talks to projects, keeps every change in a subagent's own transcript and leaves the session that receives messages unable to change anything, and child sessions survive restarts and can be watched and steered, which a subagent inside one turn can't.

### D96. Admin keys without a recovery phrase; each node limits your other devices
The user key is a set of admin keys, one per admin device, used only with you present (Touch ID, Windows Hello, password); headless boxes are never admins, revocations are final, and there's no recovery phrase by default: losing every admin means a new identity and pairing again. Each node sets what your other devices may do on it, requests from other sessions never count as your authorization, and nodes can require approvals signed with you present. See [identity.md](architecture/identity.md#where-the-user-key-lives).
**Why:** a compromised device with full access already reaches every node, so guarding the key can't contain a compromise, only stop it becoming permanent; containment comes from what each node lets other devices do and from not treating an agent's message as yours. Losing the identity loses no data, so a phrase someone must keep safe costs more than it saves.

### D97. Clients connect straight to each session's host
A client lists every session on your nodes from the gossip session directory, grouped by project, then node, then the manager and its sessions, and opens a session by connecting directly to its host. New sessions ask which node and offer a sync if the project isn't there; waiting prompts elsewhere show as an indicator; offline nodes are shown but can't be sent to until store-and-forward. See [clients.md](architecture/clients.md#across-machines).
**Why:** the phone has no daemon of its own, and a host that sees the real device can apply its policy for that device; forwarding through another node would make the host trust that node's word about who's asking.

### D98. Hardware admin keys, a signed operation log, and pairing by link or QR code
Admin keys are hardware keys held by clients (Secure Enclave, Windows Hello's TPM, a passphrase file on Linux). The device list is a log of signed add and revoke operations from a genesis, where a revocation voids the revoked device's operations it doesn't build on; records and envelopes are postcard. Pairing uses a link or QR code with a node's key and a one-time token, a matching code on both screens, and approval on an admin device with you present. The device key, missing from phase 1, is made on first start in the keychain. See [identity.md](architecture/identity.md#adding-a-device-pairing).
**Why:** a key that can't leave the device limits malware to using it while you approve; operations rather than versions let concurrent admins both count and make revocations final; the shared code catches a link someone else used first.

### D99. Admin keys are passphrase files until hame ships signed
Every platform keeps its admin key in a file encrypted with a passphrase (Argon2id, XChaCha20-Poly1305) held by the client. `/devices` starts a network from a machine in none: it makes the key, signs the genesis and hands it to the daemon. See [identity.md](architecture/identity.md#where-the-user-key-lives).
**Why:** the Secure Enclave only makes keys for a signed build with a keychain entitlement, and Windows Hello's key algorithm is unconfirmed; one software key works everywhere now, and hardware backends implement the same `AdminSigner`.

### D100. Clients on a node reach other nodes through their own daemon
The TUI pipes its control connection through its local daemon, which dials the host as that node. A client with no daemon (the phone) dials directly with its own key, and when it can't reach a node, another node forwards a stream encrypted end to end between the client and the host. See [clients.md](architecture/clients.md#across-machines).
**Why:** the node's key is the device asking, so the host's policy applies to it; a second endpoint with the same key would fight the daemon's over relays and address lookup, and a separate client key per machine would mean pairing every machine twice. Forwarding end to end keeps the host's view of who's asking and leaves the forwarder blind.

### D101. The session directory is each node's own signed snapshot
Each node gossips a snapshot of its projects, unarchived sessions, OS and architecture, signed with its device key and numbered upwards, when it changes and at least once a minute; a node is online while its newest snapshot is under three minutes old. Nodes keep the newest snapshot per listed node in the store and swap them in the device list catch-up. See [networking.md](architecture/networking.md#the-session-directory-and-presence).
**Why:** only a node knows its sessions, so one writer per snapshot needs no merging or signed log; gossip shows only direct neighbours, so presence needs a heartbeat every node sees, and the snapshot already reaches them all; signing keeps one device from speaking for another.

### D102. Project sync is git fetch over iroh, done by the target
`git-remote-hame`, the hame binary under a second name, gives git `hame://node/project` remotes through git's `connect` capability: the local daemon pipes the stream to the node on `hame/git/1`, which runs `git upload-pack` in the project. Uncommitted changes go as a commit of the working tree under `refs/hame/worktree`. The target fetches, refuses if its HEAD or working tree moved since hame last wrote it, then checks out the source's commit and working tree. See [projects.md](architecture/projects.md#how-a-sync-works).
**Why:** git already moves only the missing objects, and a working-tree commit carries uncommitted and untracked files through the same path without a separate patch format; the target is the side that can tell whether its own copy changed, and fetch-only means no node can rewrite another's refs.

### D103. A message from another session is an inbox item
It arrives in the recipient's persisted inbox, is delivered at the next steer point or wakes an idle recipient, and is shown to the model in a block naming the sending session, as information rather than your authorization. See [messaging.md](architecture/messaging.md#delivery).
**Why:** the inbox already delivers input atomically at safe points and keeps it across restarts and interrupts; a second path would repeat the bugs it was built to avoid.

### D104. Messages to another node wait in the sender's outbox
The sending daemon stores the message and delivers it over the control service, retrying until the recipient's node has stored it; both nodes record the thread. See [messaging.md](architecture/messaging.md#delivery).
**Why:** your nodes are often not online together, and only the sender has the message until it lands; delivering over the control service reuses the gated connection every other node-to-node call uses.

### D105. Agents send without blocking: SendMessage, StartSubagent and a wait tool
Addresses between your own nodes are a session or a manager (`node/project`); the reply to a message arrives later as a message. See [messaging.md](architecture/messaging.md#sending).
**Why:** a lead that carries on while its subagents work finishes sooner, and a wait tool covers the times it should wait without polling; published and requirement-based addresses only matter once other users and capabilities exist.

### D106. No loop limits between sessions
hame doesn't count hops or cap replies; keeping agents from talking in circles is the operator's responsibility. See [messaging.md](architecture/messaging.md#no-loop-limits).
**Why:** a limit either stops legitimate long work or is set so high it catches nothing; the operator decides what their sessions may start and how they're prompted.

### D107. A subagent's final text answers its thread
When a subagent's turn ends, its last text is the reply; a message in an answered thread opens it again, and closing the thread archives the subagent. See [messaging.md](architecture/messaging.md#threads).
**Why:** the report is what a subagent ends with anyway, so a separate reply call is one more thing for it to forget; reopening on a follow-up keeps one thread per piece of work.

### D108. Subagent blueprints are Markdown files with instructions
A blueprint names a type of subagent: front matter (description, model, reasoning, and only narrowing changes to tools or mode) and instructions for its system prompt, in your config folder or a project's `.hame/agents/`. A subagent's model is the one its starter passes, else the blueprint's, else `[subagent] model`, else the starter's. See [messaging.md](architecture/messaging.md#blueprints).
**Why:** different jobs need different instructions and often a cheaper model, and the starter picks best from a short described list; a repo file mustn't grant what config can't.

### D109. A wait has no timeout and never waits on a session that isn't working
`WaitForReplies` returns on a reply, when its threads are all answered or closed, on interrupt, or when every other session in them is idle or waiting. See [messaging.md](architecture/messaging.md#sending).
**Why:** a timeout is either too short for real work or too long to notice a hang; the cases that hang are a counterpart that has stopped and two sessions waiting on each other, and checking who's working catches both at once.

### D110. Messages from sessions reach a working agent as a notice by default
The agent reads them with `ReadMessages` when it chooses, is reminded after `[messages] reminder_rounds` tool rounds with mail unread, and gets what's left as its next turn; `[messages] delivery = "inline"` delivers them in full instead. Your own steers are always delivered in full. See [messaging.md](architecture/messaging.md#delivery).
**Why:** answering a subagent mid-task can pull an agent off course; a notice lets it finish its step first, and delivering unread mail at turn end means ignoring the notice loses nothing. The default is to be measured.
