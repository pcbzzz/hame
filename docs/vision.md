# Vision

## What this is

An AI agent harness built around a **daemon you can run on any machine you own**, and reach from any device you own.

- Run a daemon on your laptop, your home server, a cloud VPS, a Raspberry Pi, an x86 test box. Each one can host agent sessions.
- Open any client (terminal, desktop app, phone) and use the sessions on any of your daemons, wherever you are.
- Agents can work *across* your machines: sync a project to another node and ask the agent there to run it, without juggling SSH, quoting and host lists.
- Sessions can message each other and send files, across daemons and, when users explicitly allow it, across users.

## Goals

1. **One daemon per machine, many clients.** Every client on a machine talks to the same daemon. Sessions outlive any client.
2. **Reachable from anywhere.** Mobile and remote clients work away from home, through NAT, without port forwarding or a VPN.
3. **Live, shared sessions.** Several clients can watch and drive the same session at once. A phone that slept catches up without gaps.
4. **Your machines form one network.** Sessions on any node can message sessions on any other, and projects sync between nodes efficiently.
5. **Multi-user by consent.** Each user runs their own daemons. Sessions from different users can talk only within grants the users have signed.
6. **No accounts required.** Identity is a keypair. Any server-side infrastructure is optional, self-hostable, and never learns who you are beyond public keys.
7. **Secure by default.** Remote access means remote code execution, so authorization is checked on every connection, and anything from another user is treated as untrusted input.

## Non-goals (for now)

- **A hosted, multi-tenant service.** Users run their own daemons. We may offer a public service node (relay, push), but not hosted agents.
- **Several users sharing one daemon.** A daemon has exactly one owner. (Revisit only if a strong use case appears.)
- **A browser client, for now.** Not planned, but the protocol keeps it possible: JSON over WebSocket, no WebAssembly or iroh needed in the browser ([protocol.md](architecture/protocol.md)).
- **Offline radio meshes** (Bluetooth, Wi-Fi Direct). Nodes are assumed to have IP connectivity to at least one other node.
- **Replacing SSH everywhere.** SSH is used once to install a daemon on a box; after that the daemon network takes over. A plain-SSH adapter is a possible later addition.

## Principles

- **Design before building.** Get the identity model, wire envelope and session model right first; they are expensive to change later.
- **One protocol, many transports.** Clients and nodes speak the same protocol whether over a local socket or iroh.
- **The user key is the root of trust, not a server.** A compromised server must not be able to add devices or forge grants.
- **Every node authorizes for itself.** Reaching a node, or knowing its key, grants nothing.
- **Design in now what is hard to retrofit, build later what is not.** Example: the envelope supports forwarding from day one, even though v1 only connects directly.
- **Shared logic lives in Rust.** Protocol, crypto, transport and reconnect logic are written once and shared with Swift through FFI.
- **Agents shouldn't do plumbing or bookkeeping.** The daemon tracks where projects, sessions and open tasks are and puts that in front of the agent, instead of relying on it to remember.
- **Match the big harnesses where the model can see it.** Tools and prompts follow Claude Code and Codex unless there's a clear reason to differ; models are trained on them.
