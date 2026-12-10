# Identity, trust and authorization

## No accounts: the user key is the account

**Decided:** identity is key-based. There are no usernames, emails or passwords.

```
User key  (root of trust; kept safe; rarely used)
 ├── signs → node:   macbook      (device key = its iroh key)
 ├── signs → node:   home-server
 ├── signs → node:   x86-box
 ├── signs → client: iPhone
 └── signs → client: iPad
```

- Every node and client has its own **device key**, which is also its iroh endpoint key.
- The **user key** signs a **device list**: which device keys belong to this user, what kind each is (node or client), and optionally what each may do.
- "Is this connection from one of my devices?" means checking the device's key against the current signed device list. No server is asked.

### Why not have the server decide

A server that decides who is who can be compromised into adding an attacker's device. With the user key as the root, a server can store and distribute the device list but can't change it, because it can't sign it. Moving from server-held trust to user-held keys later is painful, so this is designed in from the start.

## Device list

Proposed contents:

- user public key
- a version number that only goes up (newer list always wins)
- for each device: device key (signing), encryption key (for receiving synced provider secrets, see [providers.md](providers.md)), display name, kind (node or client), scopes (see below), which credentials it may hold
- revoked device keys
- signature by the user key

It spreads to all of the user's nodes through the gossip mesh ([networking.md](networking.md)). Nodes keep the newest valid version they've seen.

### Per-device scopes (Proposed)

Not every device needs full power. Example: the phone may chat and approve tool calls but not change node config or add devices. Scopes are part of the signed device list.

## Adding a device (pairing)

Proposed flow:

1. The new device generates its own device key.
2. An existing device that holds the user key (or can reach it, see below) shows a QR code or pairing link, or the new device shows one to be scanned.
3. The user key signs a new device list that includes the new device.
   During this step the user also chooses which providers the new node receives: all, selected, or none ([providers.md](providers.md)), and whether it takes your synced config, which it can change later ([config.md](config.md#syncing-between-your-nodes)).
4. The new list gossips to all nodes.

For headless boxes: `hame node add user@host` uses SSH once to install the daemon, then runs the same pairing over the SSH session. After that, SSH isn't needed.

## Revocation

- Sign a new device list with the device moved to the revoked set. It gossips to every node.
- **Revocation must spread fast.** Nodes should check for newer device lists often, and reject revoked keys on existing connections as well as new ones.
- A stolen device of your own can reach all your nodes until revoked, by design. Mitigations: revocation, per-device scopes, and a second confirmation (on the device or with Face ID) for dangerous actions from a device.

## Where the user key lives (Open)

Options:

1. On every device the user carries (simple, but more copies to lose).
2. On one or two "admin" devices; other devices ask them to sign.
3. Offline only, with a long-lived intermediate key on devices for everyday signing.

The user key is only needed to change the device list or sign grants, which is rare.

## Recovery (Open)

If all devices holding the user key are lost, the identity is gone. Candidates, which can be combined:

- A recovery phrase shown once at setup.
- The user key held on several devices.
- Social recovery (trusted contacts hold shares). Probably later.

## Grants: cross-user authorization

When Alice lets Bob's sessions reach hers, Alice's user key signs a **grant**:

> Bob's user key may message sessions matching `alice/*/research-*`, send files up to 50 MB, at most 100 messages a day, until 2027-01-01. Current location hints: node `home-server`.

- **Nodes check grants themselves,** with no server round-trip.
- **Grants can be narrowed, not widened.** Bob can derive a narrower grant to hand on only if the grant allows delegation at all. (biscuit-auth is a mature Rust crate built for this.)
- **Grants are revocable.** Revocations gossip like device-list updates, and nodes also check expiry.
- **The same mechanism covers a user's own sessions** with a broad default grant, so there's one code path.
- **Grants never let another user create sessions on your nodes by default.** That must be added explicitly. See [messaging.md](messaging.md).

## Every node authorizes for itself

**Decided:** reaching a node, or knowing its key, grants nothing. iroh tells us exactly which key is on the other end of each connection; it doesn't decide who may connect. On every incoming connection a node checks:

1. Is this key one of my user's devices (current device list, not revoked)? Then apply that device's scopes.
2. Otherwise, does it present a valid grant covering what it's asking for, on this node? Then allow only that.
3. Otherwise, close the connection.

An authorized outsider therefore can't use one node as a door into the rest of the network: each node checks the grant against itself, and a grant for `home-server` is useless on `macbook`.

Grants control access, not information. Bob can always pass on what Alice's agent told him.
