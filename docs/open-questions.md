# Open questions

Grouped by area. When one is settled, record it in [decisions.md](decisions.md) and remove it here. "Lean" is the current preference, not a decision.

## Identity

- **Where does the user key live?** Every device, one or two admin devices, or offline with an everyday intermediate key? See [identity.md](architecture/identity.md).
- **Recovery:** recovery phrase, multiple devices, social recovery, or a combination?
- **Per-device scopes:** what's the initial set of scopes? (e.g. chat, approve, admin)
- **Grant format:** biscuit-auth, or something simpler and custom?

## Daemon

- **Handover protocol** between old and new daemons, and the supervisor protocol: message shapes and versioning.
- **Auto-mode reviewer:** default model per provider and exactly what context it sees. See [tools.md](architecture/tools.md).
- **Tool details:** rule pattern syntax, shell parser for splitting commands, default timeouts and truncation limits.
- **Session migration** between nodes: wanted? (The address design allows it.)
- **Agent loop:** queue delivery (one per turn or all at once), TUI key bindings, and the wording of "continue" after a cut-off. See [agent-loop.md](architecture/agent-loop.md).
- **MCP:** daemon-wide servers, per-session servers, or both? Not discussed yet.
- **Event log details:** whether to write crash checkpoints and how often, the phase 1 event type list, and whether long sessions need snapshots. See [event-log.md](architecture/event-log.md).

## Networking

- **Browser access to a remote daemon:** iroh over relays, `iroh-webrtc-transport` for direct connections, or a WebSocket bridge? See [protocol.md](architecture/protocol.md).
- **Envelope encoding** for daemon-to-daemon payloads (inside the RPC layer's JSON or CBOR). See [networking.md](architecture/networking.md).
- **Protocol limits:** maximum frame size and per-stream buffer sizes. See [protocol.md](architecture/protocol.md).
- **Replicated state:** gossip messages plus local storage, or a replicated document layer like iroh-docs? Check maturity first.
- **Default entry points:** all nodes (lean) vs only always-on nodes.
- **Service node:** when to build it, and whether we run a public one.

## Messaging

- **Outbound cross-user messages:** human approval by default with per-contact auto-allow (lean), or something else?
- **Default inbox policy** per source (own sessions vs other users).
- **Budget units** for loop protection: hops, tokens, cost, time?

## Workers and projects

- **Worker model:** one worker session per node and project probably won't work well (parallel tasks, unrelated tasks sharing one context). Revisit before phase 5, keeping the goal that the daemon tracks which sessions exist and what they're doing. See [messaging.md](architecture/messaging.md).
- **Worker lifecycle:** when are idle workers archived? Default model and tools for a worker? Does it start empty or with a briefing from its creator?
- **Capability advertisement:** what exactly does a node announce, and how is "any x86_64 Linux node" chosen?
- **Projects:** single files outside any project, nested projects, and git-host access on other nodes when a session there needs it. See [projects.md](architecture/projects.md).
- **Config sync** between your nodes (phase 5), and the full list of settings at each level. See [config.md](architecture/config.md).
- **Port forwarding** between nodes (like `ssh -L`), e.g. open a dev server running on x86-box from your phone. Wanted?
- **Plain SSH hosts** without a daemon: later, or never?

## Model providers

- **Crate name:** `llm` is a working name.
- **Pool presentation:** how pools and switches show up in clients, and the default failover order.
- **Credential encryption:** which scheme for wrapping data keys to nodes (e.g. HPKE with X25519), and whether nodes derive the encryption key from their device key or keep a separate one.
- **A second compaction method: a summary tree.** To design when compaction is built, as a per-session choice next to provider compaction. Taelin's UniiChat design ([gist](https://gist.github.com/VictorTaelin/91837951a5ce5b38f341ec1ba1df6449)) keeps the raw log, builds a binary tree of summaries of at most 512 bytes over it, and sends a view of tree lines (dense near now, coarse in the past) instead of history; merges come in batches so the view only grows at its end and stays cached, and a `zoom` tool opens a line back down to raw messages. Fits the event log (tree nodes and merge batches as stored derived data), but questions to settle: it replaces raw-history replay rather than adding a compaction point (D20, D23), drops reasoning between turns, costs a small-model call per long message and merge, needs per-block cache hints in `Request`, and its cache numbers are the author's simulations, to be measured on real sessions. See [models.md](architecture/models.md#compaction).

## Plugins

- **Distribution:** registry, git URLs or local folders; signing.
- **Syncing** plugins across your nodes.
- **Plugin API versioning** and the exact hook points.
- **Agent backends** (e.g. driving Claude Code): worth designing, and when? See [plugins.md](architecture/plugins.md).

## Clients

- **Rust → Swift build:** xcframework built from an Xcode build phase or a separate script; packaged as a local Swift package or an embedded framework?
- **Desktop GUI for Linux/Windows:** GPUI vs eframe, decided when we get there.

## Project

- **Minimum OS versions** for macOS, iOS and Linux.
- **Product name.** `hame` is a working name; a real name comes later.