# Roadmap

**Decided:** start with the basics on one machine and work outward. Each phase should be usable on its own before the next starts.

**Proposed:** the phases and their order below.

## Designed in from the start, built later

Some things are cheap now and painful to retrofit, so phase 1 gets their shape right even though their features come later:

- **Device key:** the daemon generates its keypair on first start, even before there's any networking.
- **Session event log:** the final event format from day one, including room for message and thread events.
- **Envelope format:** defined in `proto` before anything is sent between nodes.
- **Append-only history** in the agent loop ([models.md](architecture/models.md)).
- **Transport-independent control protocol:** local clients use the same protocol remote clients will.
- **Reconstructable sessions:** everything a session needs comes from the event log and inbox, so in-place upgrades (handover between daemon versions, [daemon.md](architecture/daemon.md)) can be added without redesign. The handover itself comes in phase 2.

## Phase 1: local basics

One machine, one user, terminal only.

- Daemon with the singleton socket lock, auto-start from clients
- Process supervisor (`hame supervisor`) running commands, so they outlive the daemon
- Control protocol over the Unix socket
- Sessions as event logs in SQLite; subscribe with cursors
- Agent loop through the `llm` crate, with the Anthropic adapter
- Providers: `anthropic` with an API key; models named `provider/model`
- Agent loop: parallel tool calls, queue and steer, interrupting, stop reasons ([agent-loop.md](architecture/agent-loop.md))
- Phase 1 tools: Bash, Read, Write, Edit, Glob, Grep, task list, ask user, and ToolSearch for loading deferred tools on demand ([tools.md](architecture/tools.md))
- Permissions: built-in protections, rules, and the ask, accept-edits, read-only and allow-all modes (auto mode right after, once the reviewer is designed)
- TUI: list sessions, chat, watch streaming output, approve tool calls

Done when: you can open two terminals on the same session, chat with an agent that edits files, approve its commands from either terminal, close both, and pick up where you left off.

## Phase 2: more providers and tools

- Adapters: OpenAI, OpenAI-compatible (local models), Gemini
- Model catalog and per-session model choice
- Retries, fallbacks, usage and cost accounting
- More provider types, and fallback across providers and models (single node)
- MCP servers
- In-place upgrades: handover between daemon versions
- Plugin system (Luau): provider and login plugins, hooks, commands ([plugins.md](architecture/plugins.md))

## Phase 3: identity and remote clients

- User key, device list, pairing by QR code or link
- iroh endpoint on the daemon; control protocol over iroh
- The TUI connects to a daemon on another machine
- Revocation (local only until phase 5 adds gossip)
- Provider sync to nodes allowed at pairing, OAuth refresh leases

## Phase 4: Apple app

- SwiftUI app for macOS (local socket) and iOS (iroh), through `ffi`
- XcodeGen project, xcframework build
- Push notifications wait for the service node (phase 7); until then the app catches up when opened

## Phase 5: your machines as one network

- `node add` over SSH, then pairing
- Gossip: device list, revocation, presence, session directory, node capabilities
- Messaging between your own sessions; workers, threads and the ledger
- Project registry and sync
- **Remote terminal** into any of your nodes from any client

## Phase 6: other users

- Grants, published addresses, entry points
- Untrusted-input handling, inbox policies, outbound approval
- Loop budgets across users

## Phase 7: service node and forwarding

- Self-hostable service node: iroh relay, push gateway, store-and-forward
- Forwarding: unreachable nodes, entry points that forward, offline delivery

## Later

- Desktop GUI for Linux and Windows (GPUI or eframe)
- Android app

Possible, not yet decided whether they're wanted ([open-questions.md](open-questions.md)):

- Port forwarding between nodes
- Plain SSH adapter
- Session migration between nodes
