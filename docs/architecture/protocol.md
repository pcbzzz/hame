# Protocol

## One RPC layer for everything

**Decided:** a single RPC layer of our own carries every kind of traffic. Each kind is a **service**: a set of methods with its own protocol version.

| Service | Between | Methods |
|---|---|---|
| Control | client ↔ daemon | sessions, input, prompts, config, providers, daemon management |
| Supervisor | daemon ↔ process supervisor | start, list, signal and forget commands; watch for exits ([daemon.md](daemon.md)) |
| Peer | daemon ↔ daemon | envelopes: session messages, redirects, receipts ([networking.md](networking.md)) |

Same framing, envelope, streams, cancellation, handshake and versioning rules for all three; only the methods differ. Methods and their payloads are Rust types in `proto`, shared by the daemon, the supervisor and every client (D31, D77).

It runs over any byte stream:

| Transport | Used for |
|---|---|
| Local socket (`interprocess`: Unix socket or named pipe) | Local clients, phase 1 |
| iroh streams | Remote clients and daemon to daemon (phase 2) |
| WebSocket | A possible browser client later |

### Why not irpc

`irpc` (from the iroh team, 1.0 in November 2026) has the right shapes: one stream per request, long-lived server streams, clear cancellation. But:

- It only runs over QUIC, in-process channels or iroh; there's no way to plug in a Unix socket, a named pipe or a WebSocket without forking it.
- Its wire format is postcard, which doesn't label fields, so adding a field breaks older clients. Version skew is normal for us (a phone app lagging behind its daemon). Its versioning companion, `n0-schema`, was days old at the time.
- A browser client would need it compiled to WebAssembly, and iroh is hard to use in browsers.

Using it only for daemon-to-daemon traffic would mean maintaining two RPC systems. Running it everywhere would be possible by writing an iroh custom transport over Unix datagram sockets (iroh's custom transport API is still experimental), but the versioning cost would remain: with a positional format, a field added to a message breaks decoding on the other side, so every change would have to be a new message type. A self-describing format lets old and new versions ignore or default the fields they don't know, and keeps us free to add transports. We borrow irpc's design ideas instead.

## Messages

**Decided:** the shape of JSON-RPC, not the strict spec.

- **Request:** `id`, `method`, `params`. **Response:** `id`, and a result or a typed error.
- **Every request ends with exactly one response.** A request that opens a stream (e.g. subscribing to a session) first sends any number of stream items carrying the request's `id`; its final response ends the stream, with a result or an error.
- **Cancel:** the client sends `cancel` with a request's `id`; the daemon stops that request and ends it with a `cancelled` error response.
- **Errors** are a Rust enum with a stable code and message, not JSON-RPC's integer codes.
- Left out: batches, positional parameters, the `"jsonrpc": "2.0"` field.

Why not strict JSON-RPC: it has no real concept of streams, and our main use (catch up from a cursor, then live events, sometimes for hours) is a stream. Strictness would buy compatibility with generic tools we don't need.

## Methods are types

**Decided (D77):** each method is a Rust type whose fields are its params, and it declares what comes back, the way irpc ties each request to its response:

```rust
/// A call: its params are the type itself; it declares its output.
pub trait Method: Serialize + DeserializeOwned {
    const NAME: &'static str;
    type Output: Serialize + DeserializeOwned;
}

/// A call that streams items before its final output.
pub trait Streaming: Method {
    type Item: Serialize + DeserializeOwned;
}

pub struct SessionCreate { pub title: Option<String>, pub working_dir: String }

impl Method for SessionCreate {
    const NAME: &str = "session.create";
    type Output = SessionInfo;
}
```

- **Callers get typed answers:** `client.call(SessionCreate { .. })` returns a `SessionInfo`; `client.stream(SessionSubscribe { .. })` returns a stream of `SubscriptionItem`s, then the output. Asking for the wrong result type doesn't compile.
- **Servers dispatch by name:** one match on `NAME`s per service decodes the method's params and encodes its output through the trait. A name it doesn't know gets `unknown_method`. Each method's name is written once, in its `impl`.
- **Outputs that are lists are wrapped** in a struct (`SessionList { sessions }`), so fields like a page cursor can be added later without breaking older peers.
- **No pushes outside a stream.** Anything a server sends unasked, like the supervisor's exit notices, is a streaming method the other side keeps open.
- **Payloads live with their methods.** In `proto`, a generic `rpc` module holds framing, the envelope, the handshake, errors and the `Method` traits; each service is a module, and within the control service each area (sessions, config, credentials) holds its data next to the methods on it.

## Encoding and framing

**Decided:**

- **JSON** by default: readable with `socat` and in logs, easy test fixtures, works in a browser, provider payloads are already JSON, and fields can be added freely.
- **CBOR** can be negotiated in the handshake as a binary alternative (smaller, same field-labeled structure, so versioning works the same). Likely for daemon-to-daemon traffic.
- **Framing:** each frame is a 4-byte length followed by the encoded message, with a maximum frame size. On WebSocket, one message per frame.

## Streams and multiplexing

Borrowed from irpc's design:

- **Each request is its own logical stream.** On iroh, each gets a native QUIC stream. On the local socket and WebSocket, frames carry the stream id and we multiplex ourselves.
- **Explicit end and abort codes.** Dropping a request on either side cancels it and tells the other side why.
- **Backpressure:** bounded buffers per stream. A client that falls behind a session subscription is dropped back to re-reading from its cursor ([event-log.md](event-log.md)).
- **Daemon side (built):** per connection, a reader task turns frames into messages, one writer task owns the socket, and each request runs in its own task, so a long-lived stream never blocks other calls. Closing the connection stops all its requests.
- **Known limit on the local socket:** the client reads all streams of a connection through one reader, so a consumer that stops reading one stream eventually stalls the others on that connection. On iroh each stream is an independent QUIC stream; locally, a client that needs independent streams can open a second connection.

## Handshake

The first exchange on every connection, the same for every service:

- **Caller → server:** the versions of the service's protocol it supports, its kind and version, and capabilities.
- **Server → caller:** the chosen version, its own version, and capabilities.
- A connection carries one service: each has its own socket locally (the daemon's and the supervisor's), and its own ALPN on iroh.
- If the client's binary is newer than the daemon, it can ask the daemon to restart, which drains and resumes running turns ([daemon.md](daemon.md#restarts-and-upgrades-drain-then-resume)).

Who's connecting:

- **Local:** the socket only accepts the same OS user, and both ends check that the other runs as the same user ([daemon.md](daemon.md#a-lock-file-plus-the-socket-decided-built)).
- **iroh (built):** the peer's device key, checked against the device list ([identity.md](identity.md)); a device not in it is closed before any call. The control service's ALPN is `hame/control/1`. Calls only local clients may make (providers, starting a network) are refused. For now a connection carries one QUIC stream, multiplexed like the local socket; a stream per request comes later.

## Versioning

- **Each service has its own protocol version.** The supervisor's matters most: after an update, a new daemon keeps talking to the old supervisor until its last command finishes.
- **Additions only within a protocol version:** new optional fields (with defaults) and new methods or event kinds.
- **Unknown fields** are ignored. **Unknown event kinds** decode into an "unknown" case instead of failing.
- **Unknown methods** get an "unknown method" error for that request only; the connection stays open.
- **Breaking changes** bump the protocol version; the daemon supports a range of versions at once.

## Phase 1 calls

| Area | Calls |
|---|---|
| Sessions | create (in a trusted project), list, rename, archive, subscribe (the newest page after a cursor, then live), page back through history, set the session's own model and reasoning level (`session.set_model`) and mode (`session.set_mode`), move its folder (`session.set_dir`), run a person's `!` command (`session.shell`) |
| Attachments | store an image for a message to carry (`blob.put`); fetch an attachment by hash (`blob.get`) |
| Files | fuzzy-search a folder's files for the `@` picker (`files.search`) and record the one picked (`files.picked`) |
| Config | resolve or subscribe to a folder's effective settings; add, remove or list projects (trust) and workspaces |
| Input | send (queue, steer or send now), edit, cancel or switch an inbox item, interrupt |
| Live output | deltas and a partial-response snapshot on the session subscription, without sequence numbers ([agent-loop.md](agent-loop.md)) |
| Prompts | answer a permission prompt (`permission.answer`; the first answer wins), answer a question |
| Daemon | status, shutdown, upgrade |
| Providers | add, list or remove providers (local clients only); list every provider's models (`provider.models`) |

The list grows as features land.

## Open

- How a browser would reach a daemon remotely. Browsers can't open raw UDP sockets, so iroh compiled to WebAssembly only connects through relay servers. Options: iroh in the browser over relays; the new `iroh-webrtc-transport` crate, which promotes a WebRTC data channel into a direct iroh connection (maturity unknown as of November 2026); or a WebSocket-to-iroh bridge on a relay or service node. In every case the same RPC layer runs on top, since it already works over iroh streams.
- Maximum frame size and per-stream buffer sizes.
