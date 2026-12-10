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

### What your devices may do on each node

**Decided:** your devices form one trust domain by default: a device with full access that's compromised can drive sessions, answer prompts and open terminals on every node it reaches, so everything it reaches should be treated as compromised. Guarding the user key keeps a compromise from becoming permanent; these contain it:

- **Each node sets what your other devices may do on it.** Full access is the default (your laptops). A home server or production box can allow only messages from other devices: no client control, no remote terminal, no answering its prompts. Then a compromised laptop can only ask that node's manager, and the work runs under the node's own permission mode.
- **Requests from other sessions are never your authorization** ([messaging.md](messaging.md#untrusted-input)).
- **Approvals that need you present,** opt-in per node: an approval on that node must be signed with a key the approving device unlocks only with Face ID, Touch ID or Windows Hello, which malware on another device can't produce.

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
- **Revocations are final.** A revoked device can't sign itself back in. Two admin devices that revoke each other are both out; you go on from another admin or start over.
- A stolen device of your own can reach your nodes until revoked, within what each node lets it do (above).

## Where the user key lives

**Decided:** on admin devices, each with its own key, used only with you present.

- **Admin devices** hold an admin key each, signed into the device list. The first device you set up is one; any admin can make another device an admin, offered at pairing (yes for your laptops and phone, no for servers). Only admins can change the device list or sign grants, which is rare.
- **Their own keys, not copies of one,** so revoking an admin ends its key and nothing has to be rotated. Devices an admin added stay until revoked too; clients show who added what.
- **Signing needs you present:** Touch ID, Windows Hello or your password, asked by the client. A compromised daemon can't quietly add a device, and a headless box is never an admin.

## Recovery

**Decided:** no recovery phrase by default.

- **One admin lost, another left:** revoke the lost one from the other.
- **Every admin lost:** make a new identity and pair your machines again. Nothing else is lost: sessions, projects and config stay on each node, unlike an account whose loss takes everything.
- **An optional backup** (a key file or words) can be exported from settings for those who want one.
- Social recovery waits for other users (phase 5), if ever.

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
