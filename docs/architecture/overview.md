# Architecture overview

## The shape of the system

```
 ┌───────────── one user's network ─────────────────────────────────────┐
 │                                                                      │
 │   ┌─ node: macbook ─┐   ┌─ node: home-server ─┐   ┌─ node: x86-box ─┐ │
 │   │ sessions        │◄─►│ sessions            │◄─►│ sessions        │ │
 │   │ tools · MCP     │   │ tools · MCP         │   │ tools · MCP     │ │
 │   └──▲──────────────┘   └──────────▲──────────┘   └─────────────────┘ │
 │      │ local socket                │ iroh (P2P, through NAT)         │
 │   CLI / TUI / Mac app           iPhone app                           │
 └──────────────────────────────────────────────────────────────────────┘
                 ▲
                 │ iroh, only within signed grants
                 ▼
          another user's nodes

 Optional service node (self-hostable): iroh relay · push gateway · store-and-forward
```

- Each machine runs **one daemon**. It owns that machine's sessions, tool execution, MCP servers, credentials and storage. See [daemon.md](daemon.md).
- **Clients** only display and drive. They connect to the local daemon over a Unix socket (named pipe on Windows), or to any of the user's nodes over iroh. See [clients.md](clients.md).
- **Nodes talk to each other** over iroh: session messages, project sync and files, and gossip about shared state. See [networking.md](networking.md).
- **Identity is key-based.** A user key signs the list of the user's devices. No accounts. See [identity.md](identity.md).

## Kinds of traffic

One iroh endpoint per node serves several protocols, told apart by ALPN: our two RPC protocols, plus iroh's own gossip and blobs protocols.

| Traffic | Protocol (ALPN names proposed) | Between | Carries |
|---|---|---|---|
| Control | `harness/client/1` | client ↔ node | drive sessions, stream session events, answer permission prompts |
| Peer | `harness/peer/1` | node ↔ node | envelopes: session messages, redirects, receipts |
| Gossip | iroh-gossip | node ↔ node (own nodes) | device list, revocations, presence, session directory, node capabilities |
| Blobs | iroh-blobs | node ↔ node | file and directory transfer |

Local clients use the same control protocol over the Unix socket. Both control and peer traffic use one RPC layer; see [protocol.md](protocol.md). The daemon doesn't care which transport a client arrived on, only who it is and what it's allowed to do.

## Planes

It helps to think in three layers:

1. **Shared state (gossip mesh).** What every one of your nodes must know: device list, revocations, presence, which session lives where, what each node can do. Spread through a partial mesh, so it scales with the number of nodes without full connectivity.
2. **Traffic (direct connections).** Messages, files and control streams go straight to the node that needs them, over one iroh connection.
3. **Forwarding (our protocol).** Only when direct connection is impossible: unreachable nodes, offline recipients, users who hide their topology. Built on the envelope format, which every node can forward but not read.

## Crate layout

**Decided:** a crate is created only when there is code to put in it, never scaffolded empty ahead of time. Phase 1 needs `proto`, `platform`, `store`, `supervisor`, `config`, `shell`, `permissions`, `llm`, `daemon`, `client` and `harness`; the others appear in later phases. Folders are unprefixed; Cargo package names carry the project prefix (`harness-proto`). **Proposed:** the split into crates below.

There is one `harness` binary (D42, D52), built by the `harness` crate: no arguments opens the TUI, subcommands are the CLI, and `harness daemon` and `harness supervisor` run the daemon library and the process supervisor. The TUI is part of that crate, not a crate of its own.

```
crates/
  proto             # everything that crosses the wire: framing, handshake, envelope, calls, and their payloads. No I/O.
  identity          # user/device keys, device lists, grants, signatures
  net               # iroh endpoint, ALPN routing, address resolution, gossip, forwarding
  llm               # model provider interface and adapters (Anthropic, OpenAI, Gemini, OpenAI-compatible)
  daemon            # the daemon library: sessions, agent loop, tools, credentials
  store             # SQLite event store: sessions, events, subscriptions, credential metadata, projects
  config            # config files: parsing, layering with sources, finding the workspace and project. No I/O
  shell             # reading shell commands with tree-sitter: plain parts, words, wrappers, redirects. Describes, decides nothing
  permissions       # permission decisions: rules, modes, protected paths, policy on commands read by shell. No I/O
  supervisor        # the process supervisor and the client the daemon uses
  platform          # OS plumbing: where harness keeps its files, singleton lock, private files, local sockets, detached processes
  client            # client library: connect (local or iroh), auth, subscribe, reconnect
  ffi               # UniFFI bindings over client, for Swift (and later Kotlin)
  harness           # the `harness` binary: CLI, TUI, and entry points for daemon and supervisor
apps/
  apple/            # one SwiftUI multiplatform app (iOS + macOS)
service/            # later: self-hostable service node (relay, push gateway, store-and-forward)
```

Dependency direction: `proto` ← `identity` ← `net` ← `daemon` / `client` ← `ffi` / `harness`. The daemon also depends on `llm`, which depends only on `proto`, where the canonical conversation types live (session events store them). Client code never depends on the daemon crate; only the binary's entry point links it.

## Where things live

| Concern | Lives in |
|---|---|
| Agent loop, model provider calls | daemon (session host), through the `llm` crate ([models.md](models.md)) |
| Tool execution | daemon, only on the node the session lives on |
| Workers, threads, project registry | daemon (registry replicated across a user's nodes) |
| Session history | daemon, as an append-only event log |
| Permission decisions | daemon asks; any connected client of the owner can answer |
| Network protocol, crypto, reconnect | Rust, shared by daemon and all clients |
| UI only | clients |
