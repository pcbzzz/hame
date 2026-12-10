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

**Decided:** a log of signed operations, not numbered versions.

- **Each change is an operation:** add a device or revoke one, signed by an admin and naming the operations it builds on. An added device's entry holds its device key, encryption key (for receiving synced provider secrets, see [providers.md](providers.md)), display name, kind (node or client), which credentials it may hold, and its admin key if it's an admin.
- **The first operation is the genesis:** your first admin key signs itself in, and its hash is your user id.
- **Concurrent changes don't conflict:** two admins adding devices at once both count, which numbered versions would lose.
- **A revocation voids every operation the revoked device signed that the revocation doesn't build on.** Devices it added before stay; anything it signed concurrently or after, a fight-back revocation included, doesn't count. Two admins that revoke each other are both out.
- **Encoded with postcard,** iroh's own deterministic binary format, so every device signs and checks the same bytes.
- It spreads to all of your nodes through the gossip mesh ([networking.md](networking.md)), and each node checks every operation back to the genesis.

### What your devices may do on each node

**Decided:** your devices form one trust domain by default: a device with full access that's compromised can drive sessions, answer prompts and open terminals on every node it reaches, so everything it reaches should be treated as compromised. Guarding the user key keeps a compromise from becoming permanent; these contain it:

- **Each node sets what your other devices may do on it.** Full access is the default (your laptops). A home server or production box can allow only messages from other devices: no client control, no remote terminal, no answering its prompts. Then a compromised laptop can only ask that node's manager, and the work runs under the node's own permission mode.
- **Requests from other sessions are never your authorization** ([messaging.md](messaging.md#untrusted-input)).
- **Approvals that need you present,** opt-in per node: an approval on that node must be signed with a key the approving device unlocks only with Face ID, Touch ID or Windows Hello, which malware on another device can't produce.

## Adding a device (pairing)

**Decided:** by a link or QR code carrying one node's key and a one-time token, approved on an admin device with you present. Example: the Mac is set up and you add the Windows PC.

1. **On the Mac,** "Add a device" (`/devices` in the TUI, or the app) makes a token: random, single-use, valid 10 minutes, stored only as a hash. It shows a link, `hame:pair/<mac-key>/<token>?at=<ip:port>,…`, and the same as a QR code (drawn in the terminal by the TUI, in a window by the desktop app).
2. **On Windows,** first run asks "Start a new network, or join one?"; join takes the link. Its daemon made its device key on first start.
3. **Windows connects to the Mac by the key in the link** over iroh, through a relay if NAT is in the way. The connection is encrypted to that key, so nothing else can pose as the Mac.
4. **It sends** the token, its name, kind (node or client), encryption key, and its admin key if it can be an admin (a desktop or phone, not a headless box).
5. **The Mac checks the token** (valid, unused, unexpired), marks it used, and shows the request on its clients like a permission prompt: the device, a 6-digit code, and choices for kind, which providers it receives ([providers.md](providers.md)), whether it takes your synced config ([config.md](config.md#syncing-between-your-nodes)), and whether it's an admin.
6. **Both screens show the same code,** derived from both keys and the token. A link someone else photographed and used first shows a code that isn't on your new device's screen.
7. **You approve with Touch ID;** the client signs the add, and the Mac sends the device list and the provider keys wrapped for the new device over the same connection. Windows checks the list back to the genesis and joins the gossip.

- **Each side remembers the other's addresses** from the link and the request, kept in the store, so your nodes reach each other on a network with no lookup service. The rest of your nodes learn of the new device by catching up ([networking.md](networking.md#the-gossip-mesh-shared-state)).
- **Built:** the link and token (`pair.invite`, which streams the link and then the request), joining (`network.join`, which streams the code), the code, the signed add (`pair.approve`) and the device list sent back, over iroh's `hame/pair/1` ALPN with postcard messages; tried between two daemons over iroh's public relays. The request shows on the client that made the link, which picks no providers or config yet; no QR code yet; a joining device is always a node.
- **Either side can show the code;** the one showing it waits and the other connects. The phone scans the code on the desktop's screen and joins as a client; a phone that's the admin scans a code a new desktop shows.
- **Headless boxes:** `hame node add user@host`, run on an admin device, installs over SSH, starts the daemon and passes the link through the SSH session's input, never as an argument. The approval with its code still happens on the admin device.
- **Without internet,** the link's addresses (the Mac's own, at the moment it made the link) let a machine on the same network connect without looking the key up; relays are still found by lookup.
- **First run** offers "Start a new network" too, which makes the genesis.

## Revocation

- **Removing a device (built):** "Remove <device>" in `/devices` signs a revoke operation with this device's admin key (`device.revoke`, local clients only; this machine is removed from another device). It spreads like every change, and a node closes a revoked device's open connections as well as refusing new ones.
- **Revocation must spread fast.** Every change is gossiped to the nodes online at once, and nodes catch up on start and every five minutes ([networking.md](networking.md#the-gossip-mesh-shared-state)).
- **Revocations are final.** A revoked device can't sign itself back in. Two admin devices that revoke each other are both out; you go on from another admin or start over.
- A stolen device of your own can reach your nodes until revoked, within what each node lets it do (above).

## Where the user key lives

**Decided:** on admin devices, each with its own key, used only with you present.

- **Admin keys are hardware keys held by the client, never the daemon:** the Secure Enclave on Apple devices, a TPM key unlocked by Windows Hello on Windows, a passphrase-protected file on Linux. They can't be copied off the device, so malware can only use one while you approve a prompt. Admin signatures use the algorithm the hardware offers (P-256 on Apple); device keys stay ed25519, iroh's. The client signs and hands the signed operation to the daemon.
- **Until hame ships signed, every platform uses the passphrase file.** The Secure Enclave only creates keys for a signed build with a keychain entitlement, so it waits for signed releases; Windows Hello waits until its key algorithm is confirmed. The file (the client's data folder, `admin-key`) holds the P-256 key encrypted with XChaCha20-Poly1305 under an Argon2id key from the passphrase. Malware that catches the passphrase can copy it, which hardware keys prevent.
- **Starting a network:** `/devices` on a machine in no network makes this device's admin key, signs the genesis naming the machine as a node and an admin, and the daemon checks and stores it (`network.create`, local clients only). An admin key file already there is opened, never replaced, since a network may already rely on it.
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
