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
- **Reconstructable sessions:** everything a session needs comes from the event log and inbox, so a restarted daemon continues paused turns ([daemon.md](architecture/daemon.md#restarts-and-upgrades-drain-then-resume)).

## Phase 1: local basics

One machine, one user, terminal only, on macOS, Linux and Windows.

- Daemon with the singleton socket lock, auto-start from clients
- Process supervisor (`hame supervisor`) running commands, so they outlive the daemon; process groups on Unix, Job Objects on Windows
- Control protocol over the local socket (a named pipe on Windows)
- Sessions as event logs in SQLite; subscribe with cursors
- Agent loop through the `llm` crate, with the Anthropic adapter
- Providers: `anthropic` with an API key; models named `provider/model`
- Agent loop: parallel tool calls, queue and steer, interrupting, stop reasons ([agent-loop.md](architecture/agent-loop.md))
- Phase 1 tools: Bash (Git Bash on Windows, where installed), PowerShell (Windows), Read, Write, Edit, Glob, Grep, task list, ask user, and ToolSearch for loading deferred tools on demand ([tools.md](architecture/tools.md))
- Permissions: built-in protections, rules, and the ask, accept-edits, read-only, auto and allow-all modes
- TUI: list sessions, chat, watch streaming output, approve tool calls

Done when: on a Mac and on a Windows machine alike, you can open two terminals on the same session, chat with an agent that edits files, approve its commands from either terminal, close both, and pick up where you left off.

## Phase 2: your machines as one network

The reason for hame: sessions on your Mac and your Windows machine reaching each other.

- User key, device list, pairing by QR code or link; `node add` over SSH, then pairing
- iroh endpoint on the daemon; control protocol over iroh
- The TUI connects to a daemon on another machine
- Gossip: device list, revocation, presence, session directory, node capabilities
- Compaction, which long-lived managers need: the provider's own and our own summary (the summary tree is a later quality-of-life item)
- Messaging between your own sessions: subagents, threads and the ledger on one node, then between nodes through the outbox, then managers
- Project registry and sync
- Provider sync to nodes allowed at pairing, OAuth refresh leases
- **Remote terminal** into any of your nodes from any client

## Phase 3: Apple app

A phone reaching your machines is most of why the network matters, and it needs only phase 2's iroh endpoint and pairing.

- SwiftUI app for macOS (local socket) and iOS (iroh), through `ffi`
- XcodeGen project, xcframework build

## Phase 4: more providers and tools

- Adapters: OpenAI, OpenAI-compatible (local models), Gemini
- Model catalog and per-session model choice
- Retries, fallbacks, usage and cost accounting
- More provider types, and fallback across providers and models
- MCP servers
- Self-update, restarting the daemon onto the new version
- Plugin system (Luau): provider and login plugins, hooks, commands ([plugins.md](architecture/plugins.md))
- Scripted workflows in Luau: a manager's subagents scheduled by the daemon ([messaging.md](architecture/messaging.md#managers-and-subagents))

## Phase 5: other users

- Grants, published addresses, entry points
- Untrusted-input handling, inbox policies, outbound approval

## Phase 6: service node and forwarding

- Self-hostable service node: iroh relay, push gateway, store-and-forward
- Forwarding: unreachable nodes, entry points that forward, offline delivery
- Push notifications to the apps

## Later

- Desktop GUI for Linux and Windows (GPUI or eframe)
- Android app

Possible, not yet decided whether they're wanted ([open-questions.md](open-questions.md)):

- Port forwarding between nodes
- Plain SSH adapter
- Session migration between nodes
