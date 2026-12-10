# Design docs

Status: **draft**. Nothing here is built yet. These docs capture the design as it has been discussed so far, so it can be reviewed and refined before any code is written.

## How to read these

Start with [vision.md](vision.md), then [architecture/overview.md](architecture/overview.md). The other architecture docs go deeper on one area each.

| Doc | Covers |
|---|---|
| [vision.md](vision.md) | What we're building, goals, non-goals, guiding principles |
| [roadmap.md](roadmap.md) | Build phases, starting with local basics |
| [development.md](development.md) | Toolchain, where files and binaries live, platforms, testing |
| [architecture/overview.md](architecture/overview.md) | The big picture: components, traffic kinds, crate layout |
| [architecture/daemon.md](architecture/daemon.md) | The singleton daemon, in-place upgrades, the process supervisor, isolation |
| [architecture/event-log.md](architecture/event-log.md) | How sessions are stored: the event table, live subscriptions, reconnecting mid-stream |
| [architecture/agent-loop.md](architecture/agent-loop.md) | Turns, parallel tool calls, queue vs steer, interrupting, stop reasons, session states |
| [architecture/context.md](architecture/context.md) | What the model sees: request layout, environment updates, instruction files |
| [architecture/protocol.md](architecture/protocol.md) | The one RPC layer for clients and daemons: messages, JSON/CBOR, streams, handshake, versioning |
| [architecture/identity.md](architecture/identity.md) | Keys instead of accounts, device lists, revocation, recovery, grants |
| [architecture/networking.md](architecture/networking.md) | iroh, address resolution, the gossip mesh, forwarding, store-and-forward |
| [architecture/messaging.md](architecture/messaging.md) | The one way sessions interact: messages to addresses, managers and subagents, threads, the ledger |
| [architecture/projects.md](architecture/projects.md) | Workspaces, projects and sessions; settings cascade; projects across nodes and syncing |
| [architecture/config.md](architecture/config.md) | Config files at each level, registering workspaces, trusting repo config |
| [architecture/tools.md](architecture/tools.md) | The tool set, Edit and Bash behavior, permission rules, modes and auto mode |
| [architecture/models.md](architecture/models.md) | One interface over all model provider APIs |
| [architecture/providers.md](architecture/providers.md) | Providers (one account each): adding them, model names, fallback, syncing between nodes, refresh leases |
| [architecture/plugins.md](architecture/plugins.md) | Luau plugins for providers, login flows, hooks and commands; MCP for tools |
| [architecture/clients.md](architecture/clients.md) | Rust client core, the Swift app, the TUI, the desktop GUI question |
| [decisions.md](decisions.md) | Log of decisions made so far, and why |
| [open-questions.md](open-questions.md) | Things still undecided |

## Conventions

- Each doc marks statements as **Decided**, **Proposed** (the current lean, not yet locked in), or **Open** where it matters.
- When a decision is made, add it to [decisions.md](decisions.md) and remove it from [open-questions.md](open-questions.md).
- "Node" and "daemon" mean the same thing: one running daemon on one machine.

## Glossary

| Term | Meaning |
|---|---|
| **Daemon / node** | The long-running process on a machine. Owns sessions, runs tools, talks to other nodes. One per machine. |
| **Client** | Anything a person uses to talk to a daemon: CLI/TUI, Swift app, desktop GUI. Clients never run agents themselves. |
| **Session** | One agent conversation, hosted by exactly one node at a time. |
| **User key** | The root keypair that *is* a user's identity. Signs the device list. Rarely used day to day. |
| **Device key** | Each node's and client's own keypair (its iroh endpoint key). |
| **Device list** | The user-key-signed list of devices that belong to a user. |
| **Grant** | A signed token from one user letting another user's sessions do specific things (e.g. message certain sessions). |
| **Entry point** | A node a user publishes as reachable by others. By default all of a user's nodes. |
| **Envelope** | The wire format for a message between nodes: a routing header plus an end-to-end signed and encrypted payload. |
| **Service node** | Optional, self-hostable infrastructure: iroh relay, push gateway, store-and-forward. Keyed by public key, no accounts. |
| **Session host** | The node a session lives on (runs the agent loop and model calls). |
| **Manager** | A project's standing session on one node, reached at `node/project`, which hands work to subagents ([messaging.md](architecture/messaging.md#managers-and-subagents)). |
| **Subagent** | A session a manager starts for one task, which reports back in its thread. Every session in a project sits under its manager; those you start don't report to it. |
| **Thread** | A conversation between sessions. Open (waiting for a reply), answered, or closed. A task is an open thread. |
| **Ledger** | The short summary of open threads, managers, subagents and projects the daemon puts in a session's context every turn. |
| **Process supervisor** | A small process (`hame supervisor`) that runs every command for the daemon and outlives it, so updates and crashes don't kill running commands. |
| **Handover** | How an update works: the new daemon takes over the socket and each session at its next safe point, while the old one finishes what's in flight. |
| **Inbox** | A session's saved list of messages sent while the agent works. Each is **queued** (delivered after the agent stops) or **steering** (delivered at the next safe point, after the current batch of tool calls). |
| **Context update** | A small message appended when part of the model's context changes (directory, date, permission mode, an instruction file), instead of editing the prompt. |
| **Provider** | One account hame sends model requests to (an API key, a login, a local server), added once and named; models are `provider/model`. |
| **Fallback** | An ordered list of models a session moves through when one hits a limit, and back when it resets. |
| **Refresh lease** | Which node is allowed to refresh a given OAuth login, so two nodes never refresh it at once. |
| **Published address** | A name a user publishes for other users to message, mapped to one of their sessions. |
| **Plugin** | A Luau script that adds a provider, login flow, hook or command. Tools come from MCP instead. |
| **Trust** | Adding a project is trusting it: nothing in a project folder is read, and no session runs there, until then. Projects synced from your own nodes arrive trusted. |
| **Workspace** | A root folder that holds projects, e.g. `~/Projects`. Sets defaults for everything inside. |
| **Project** | A folder you've added (and so trusted), inside a workspace or on its own. Holds many sessions; can exist on several nodes, and the daemon tracks where. |
