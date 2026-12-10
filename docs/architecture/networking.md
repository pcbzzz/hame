# Networking

## Transport: iroh

**Decided:** node-to-node and remote client-to-node traffic uses [iroh](https://iroh.computer) (1.0, stable wire protocol and API).

- **Dial by key, not IP.** A connection is addressed to a device key. iroh finds the current addresses (through its DNS/pkarr discovery) and connects.
- **Through NAT.** iroh connects through a relay server immediately, then upgrades to a direct UDP path when hole punching succeeds. Either way, the connection is end-to-end encrypted to the target's key; relays only pass along packets they can't read.
- **One hop at our level.** Whether iroh uses a direct path or a relay is invisible to us. "Direct connection" in these docs means one iroh connection to the target node, with none of *our* nodes in between.
- **Authenticated, not authorized.** iroh tells us exactly which key is on the other end. Deciding whether to allow it is our job; see [identity.md](identity.md).

Why not WebRTC: needs signaling, STUN and TURN infrastructure, and its main advantage is browser support; a browser client can instead speak the same JSON protocol over WebSocket ([protocol.md](protocol.md)). Why not libp2p: more mesh features than we need, much heavier and harder to get right.

Relay servers: iroh's public relays during development; our own (or users' own) for production, run by the service node.

## Locating sessions

**Proposed:** an address carries a location hint, and a miss falls back to asking.

```
session address = <user key> / <session id>   + hint: <node key>
```

Resolution order:

1. **Own devices** look up the session in the gossip-replicated session directory and dial the host directly.
2. **Otherwise, dial the hint.** Grants carry hints, so the first message from another user already goes straight to the right node.
3. **If the hint is stale or unreachable,** ask any of the user's entry points. It replies with a **signed redirect** ("session X is now on node Y"), signed by a device in the user's device list so it can't be forged. Cache it and dial Y.
4. **Topology hiding (optional):** a user can configure entry points to forward instead of redirect. Same protocol, one setting.

This also allows sessions to migrate between nodes later.

## Entry points: "here are my keys, connect to whatever is fastest"

**Proposed:**

- Each user publishes a signed list of **entry points**: node keys that accept traffic from other users. Default: all nodes; each node can opt out.
- Own devices see all nodes. A grant holder sees whatever entry points the user allows.
- **The dialer races them.** Connect to the entry points (and the target node, if known) in parallel, keep whichever handshake finishes first, and remember latencies to try the likely winner first next time.
- The node that answers forwards internally if it isn't the host.

A user who wants to hide their topology shrinks the list to one or two nodes. That's the "gateway" model as a setting, not a separate mechanism.

## The gossip mesh (shared state)

A user's nodes share state through **iroh-gossip**, which keeps a partial mesh (each node has only a handful of active peers) and spreads updates hop by hop, reaching all nodes in about log(N) rounds.

**Built:** one topic per network, its id derived from the user id, open only to listed devices (a node refuses the gossip ALPN from any other key, and closes a gossip connection when its device is revoked). A node subscribes on start and once it creates or joins a network, with its other nodes as bootstrap peers, and every device list change signed there is broadcast on it. A change that arrives before its parents makes the node catch up with the node that delivered it.

What it carries, built or planned:

- device list changes, including **revocations** (built)
- grant revocations
- presence: which nodes are online (in the snapshot)
- session directory: which session lives on which node (in the snapshot)
- node capabilities: OS and architecture in the snapshot; GPU, Docker and so on later (used to pick a node by requirement, see [messaging.md](messaging.md))
- project registry: which project lives where on which node ([projects.md](projects.md))

### The session directory and presence

**Decided (D101):** each node publishes a **snapshot** of itself: its name, OS and architecture, its trusted projects, and its unarchived sessions (id, title, folder, state, model, when made), the newest 200. Only the node itself writes its snapshot, so there's nothing to merge: the others keep the newest one from each node.

- **Signed by the node's device key,** with a number that only goes up (the time it was made, in milliseconds, or one more than the last). A node keeps a snapshot only if it verifies, its node is in the device list and its number beats the one held; a revoked node's snapshot is dropped.
- **Sent on gossip** when the node's sessions or projects change (checked every two seconds), and at least once a minute as its **heartbeat.** A node is **online** while its newest snapshot is under three minutes old by its own clock; an offline node's sessions stay listed with its last known state.
- **Caught up with the device list:** the sync exchange also swaps each node's snapshot number, and each side sends the snapshots the other lacks or has older.
- **Kept in the store,** so the list is there straight after a restart.
- **Clients read it from their own daemon** (`directory.list`), which adds its own snapshot fresh; `/resume` lists every node's sessions, and opening one on another node goes through the tunnel.

**Catching up (built):** gossip only reaches nodes online at the time, so each node also catches up on the device list with every other node in it: on start and every five minutes. Over the `hame/sync/1` ALPN (listed devices only), the connecting node sends the ids of every operation it has and its addresses; the other answers with the operations it lacks, parents first, the ids it wants back, and its own addresses; the first sends those. Each remembers the other's addresses in the store, so nodes find each other on a network with no lookup service, even after a restart.

This is what makes many nodes practical. Nodes don't hold connections to every other node; iroh connections are opened on demand and closed when idle.

Open: whether to build replicated state (device list, contacts, grants) directly on gossip messages plus local storage, or on a replicated document layer like iroh-docs. Check that layer's maturity and stability promise first; it may not share core iroh's 1.0 guarantees.

## Forwarding

iroh doesn't route across multiple hops, so we add forwarding at our protocol level. It's needed only when a direct connection is impossible:

- **Unreachable nodes:** a box on a private LAN with no internet, an air-gapped machine, a cluster behind a strict firewall. A node that can reach it forwards for it.
- **Offline recipients:** store-and-forward (below).
- **Topology hiding:** entry points forwarding to internal nodes.
- **Clients that can't reach a node,** e.g. a phone not on the tailnet a node is only reachable through ([clients.md](clients.md#across-machines)).

All three use the same mechanism: one of the user's nodes forwards an envelope addressed to another node.

## The envelope

**Decided:** every node-to-node message is an envelope, encoded with postcard like the device list ([identity.md](identity.md#device-list)):

```
routing header:  to=<node key>, hop limit, message id, (ttl)     ← forwarders read this
payload:         signed by sender, encrypted to final recipient   ← forwarders can't read this
```

- End-to-end signed and encrypted, so any node can forward it without reading or altering it.
- The hop limit stops forwarding loops. The message id makes delivery idempotent (safe to retry, deduplicated on arrival).
- v1 only sends envelopes over direct connections, but because the format supports forwarding, forwarding can be added later without a protocol change.

Interactive control streams through a forwarder (e.g. the phone driving a node only reachable through another node) work the same way: the forwarder pipes an inner encrypted stream it can't read.

## Delivery and store-and-forward

- **First: the sending node queues (Decided, D104).** Its outbox keeps the message until the recipient's node has stored it, retrying with backoff and using gossip presence to learn when that node is back ([messaging.md](messaging.md#delivery)).
- **Later, proposed: store-and-forward.** If the recipient has been unreachable for a while, leave the message with any of the recipient's online nodes that accepts storage (or a service node). Nodes can opt out of holding messages (e.g. a Raspberry Pi with a small SD card).

The mailbox only matters when sender and recipient are never online at the same time (e.g. two laptops that are rarely both awake). Sender-side queueing covers everything else.

## Service node (later)

Optional, self-hostable infrastructure, all keyed by public key, no accounts:

- **iroh relay**
- **Push gateway.** Apple's push service only accepts pushes signed with the app developer's credentials, so a daemon can't notify a phone directly. A device registers "this device key → this push token" (signed by the device), and nodes ask the gateway to deliver.
- **Store-and-forward** for users without an always-on node.
- Maybe later: an optional name registry (`@bob` → user key) for discovery. Contacts can always be added by QR code or link instead.

Probably another binary in the same Cargo workspace.

## Build order

1. Direct connections only, with the full envelope format.
2. The gossip mesh: device list, revocation, presence, session directory, capabilities.
3. Forwarding: entry points that forward, store-and-forward, unreachable nodes.
