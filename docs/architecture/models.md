# Model providers

## The problem

Every provider has its own API shape: different message formats, streaming events, tool-call formats, reasoning ("thinking") blocks, caching rules and error behavior. The agent loop shouldn't know any of that. It should talk to one interface, and each provider gets an adapter.

The hard part isn't the common 80% (text in, text out, tool calls). It's the provider-specific parts that **must not be lost in translation**, because losing them silently breaks things or costs money:

- **Reasoning blocks must be passed back unchanged.** Anthropic returns thinking blocks that must be sent back exactly as received on later turns. Newer Claude models also tie them to the model and conversation that produced them, and check that earlier history wasn't edited. Other providers have their own opaque reasoning items with similar rules.
- **Caching is prefix-based.** Anthropic's prompt cache matches on an exact prefix in the order tools → system → messages. Any byte change early in the request invalidates everything after it, so the request we build must be byte-stable turn to turn.
- **Controls differ.** Anthropic's current models use an `effort` level (low to max) instead of a thinking-token budget, some can't turn thinking off, and some reject forced tool choice. Other providers have different knobs.
- **Stop reasons differ,** including safety refusals that arrive as a normal response with a refusal stop reason.

A lowest-common-denominator library that flattens everything into "role + text" loses exactly these things.

## Our own `llm` crate

**Decided:** we write our own crate (working name `llm`) with a canonical conversation model, one trait, and one adapter per API. Generic multi-provider crates (e.g. `genai`, `rig`) tend to flatten exactly the details above. Provider-specific client crates may still be used inside individual adapters.

### Canonical types

**Decided:** the conversation types (blocks, messages, tools, stop reasons, usage) live in `proto` (`hame_proto::conversation`): session events store them and clients receive them, so they're wire types. `llm` uses them directly and adds only what never crosses the wire: the request, streaming events, the finished response and the `Provider` trait. Each provider's own API types live in that provider's module ([Adapters](#adapters)).

```rust
// Sketch, not final.
enum Block {
    Text(String),
    Image(AttachmentRef),      // hash, media type, size, dimensions
    Document(AttachmentRef),
    ToolUse   { id: String, name: String, input: serde_json::Value },
    ToolResult{ id: String, content: Vec<Block>, is_error: bool },
    ToolReference { name: String },  // inside a ToolResult: loads a deferred tool
    ToolAdded(ToolDef), ToolRemoved { name: String },  // in a system message: tools changing mid-session
    Reasoning { summary: Option<String>, raw: ProviderRaw },  // opaque, replayed verbatim
}

struct ProviderRaw {
    api: ApiFormat,           // which API format produced it
    provider: String,         // which provider (account) produced it (see providers.md)
    model: String,            // which model produced it
    payload: serde_json::Value, // exactly what the provider sent
}
```

- Every block can carry its **raw provider payload**, tagged with the API format, provider and model that produced it. A raw payload is only ever sent back to the same API format; the adapter for that format decides the rest. The provider matters because some reasoning blocks only work in the account that created them ([providers.md](providers.md)), so Anthropic thinking blocks go back only to the provider that produced them; other raw blocks can be sent to another model in the same format (Anthropic drops blocks a model can't read, without charging).
- **Images and documents are references** to attachments stored outside the event log ([event-log.md](event-log.md#attachments)), never inline bytes. A request carries the bytes for the attachments it refers to, read by the daemon before the call, so `llm` never touches storage; the same hash always gives the same bytes, so requests stay byte-identical.
- **Mid-conversation system messages** are first-class. Anthropic's newer models accept system messages inside the message list, which lets us add instructions without touching the cached prefix. Adapters for providers without this fall back to the closest equivalent.

### Request

- model, messages, top-level system prompt
- the bytes of the attachments the messages refer to, by hash
- tools: name, description, JSON Schema, strict flag, deferred flag ([tools.md](tools.md))
- **reasoning level:** one of the levels the chosen model supports (see below).
- max output tokens
- cache hints: where stable content ends
- per-provider options: a typed escape hatch for features that don't generalize

### Streaming events

One event enum for all providers:

```
MessageStart · BlockStart{index, kind} · TextDelta · ReasoningDelta
ToolInputDelta{partial_json} · BlockStop · Usage{input, output, cache_read, cache_write}
Stop{ EndTurn | ToolUse | MaxTokens | Refusal{category} | Paused | Other } · Quota · Error
```

- Tool inputs stream as partial JSON, so a large file write shows up as it's generated. The agent loop **validates the final input against the tool's schema** before running anything, because a truncated stream can parse into an incomplete input.
- The loop checks the stop reason before running tools: `MaxTokens` or `Refusal` means don't run the half-formed calls.

### The trait

**Built:**

```rust
// Sketch.
trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;
    /// Starts a request; errors before any output (auth, rate limit, bad request) come back here.
    fn stream(&self, req: &Request) -> BoxFuture<'_, Result<BoxStream<'static, Result<Event, LlmError>>, LlmError>>;
    /// Checks a credential with a call that costs nothing.
    fn verify(&self) -> BoxFuture<'_, Result<(), LlmError>>;
    /// The models the account can use.
    fn models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, LlmError>>;
    /// What's left of the account's allowance, for providers with an endpoint for it.
    /// Decided, not built.
    fn quota(&self) -> BoxFuture<'_, Result<Option<Quota>, LlmError>>;
}
```

- **Quota** ([providers.md](providers.md#quota)) also arrives in passing: an adapter that finds allowance numbers in a response's headers or stream emits them as a `Quota` event, and a limit error carries its reset time when the provider sends one.

- **The caller drives the stream.** Each event is read and parsed from the HTTP response when the agent loop asks for it: no background task or channel between them. When the loop stops asking, reading stops; dropping the stream closes the connection and cancels the request.
- The trait is object-safe, so the loop holds `Arc<dyn Provider>`.

### Building a provider

**Built:** providers are named accounts the user adds ([providers.md](providers.md)); `llm` turns one into a working adapter.

- **An API format per adapter.** Each provider type names the format it speaks (Anthropic Messages, OpenAI Responses, OpenAI Chat Completions, Gemini) and its official endpoint; a provider can override the endpoint.
- **One builder, naming no provider.** `Connector` holds the daemon's **shared HTTP client**, created once so connections are reused across turns and sessions. Given a provider's definition (format, endpoint) and secret, it builds that format's adapter.
- **A model picks its provider.** The daemon splits `provider/model`, looks up that provider, and asks the builder for it; nothing in the daemon or the builder is specific to one provider.

### Adapters

Each adapter's module holds its API's own wire types (request body, stream events, error bodies) as typed serde structs and enums, and translates between them and the canonical types. Blocks the provider produced keep their raw JSON as received, since replay must send back exactly that, including block types the adapter doesn't model.

| Format | Covers |
|---|---|
| Anthropic Messages | provider type `anthropic`. No official Rust SDK, so this is plain HTTP. Later: the same API through Bedrock, Vertex and other clouds as endpoint and sign-in variants. |
| OpenAI Responses | provider type `openai`, including its reasoning items |
| Gemini | provider type `google` |
| OpenAI Chat Completions | provider types `deepseek`, `openrouter` and `openai-compatible` (any URL: Ollama, LM Studio, vLLM, Groq, and most local or hosted open models) |

More providers and login types can be added by plugins, which reuse these wire formats or implement their own ([plugins.md](plugins.md)).

### The Anthropic adapter (built)

**Structure:** `anthropic/api.rs` holds the Messages API's types; `request.rs` builds the typed request body (its fixed field order keeps requests byte-identical), `stream.rs` turns typed stream events into canonical events and blocks, and `error.rs` classifies error bodies. The server-sent events format is parsed by `eventsource-stream`.

- **Requests** always stream, with `anthropic-version: 2026-10-21`. That version rejects sampling parameters (`temperature`, `top_p`, `top_k`), so the adapter never sends them.
- **Thinking** is adaptive with readable summaries (`display: "summarized"`), so clients can show reasoning. The reasoning level goes in `output_config.effort`; with no level chosen, it's left out and the model's own default applies.
- **Tools** get `eager_input_streaming`, so large inputs (file contents, code) stream as they're generated.
- **Caching:** automatic prompt caching on every request. The request body is deterministic (key order preserved), so a growing conversation keeps a byte-identical prefix.
- **Replay:** blocks Anthropic produced are sent back as their stored raw JSON. Thinking blocks produced under a different credential are left out, since they only work in the account that created them.
- **Tool calls that must not run:** a tool call whose input doesn't parse is marked incomplete, and so is **every** tool call in a response that stopped for max tokens or a refusal, even if its input parsed. The agent loop must never run an incomplete tool call.
- **Unknown block types** are kept as they arrived and replayed unchanged, with their input assembled when it streams in fragments (e.g. `server_tool_use` blocks from web search).
- **A response cut off by max tokens ends without closing its last block** (seen in real recordings). The adapter closes it; a tool call that was never closed is always incomplete.
- **Errors** are classified as retryable (rate limit, overload, server errors, network, a stream that ends early) or permanent (bad request, auth, permission, not found, billing, a spend cap), with `retry-after` passed up.
- **Tests** replay **recorded** real streams (made with `examples/record.rs`, stored in `tests/fixtures/anthropic/`) through a local fake server, checking structure rather than exact wording so re-recording doesn't break them. Cases that can't be produced on demand (a server error mid-stream, a safety refusal, redacted thinking) are unit tests on the stream assembler using the documented event shapes; HTTP error bodies follow the documented format. One live test runs only on request with a key.
- **Replay is checked against the real API:** recording `thinking_tool` also records its next turn, built by the adapter from the recorded reply plus a tool result. The API accepted it, signed thinking block included, and a test checks the adapter still builds exactly that request (`followup.request.json`). Recordings also cover parallel tool calls and citations.
- **Citations** (e.g. from web search) arrive as `citations_delta` events and are assembled into the text block, so it replays exactly.

### The OpenAI adapter (built)

- **Responses API, stateless:** `store: false`, so nothing is kept on OpenAI's side and each request carries the whole history. The system prompt leads `input` as a `developer` message, since GPT-6.2 models never cache top-level `instructions`: measured on `gpt-6.2-astra` with a 3,395-token prompt sent twice, the second request read 3,392 tokens from the cache as a developer message and none through `instructions` (`examples/record_openai.rs`, `caching` and `compare_instructions`); mid-conversation system messages become `developer` messages too.
- **Reasoning** uses `reasoning.effort` (left out when no level is chosen) with `summary: "auto"`, so clients can show summaries.
- **Each output item is one block,** built from the finished item in `response.output_item.done` (reasoning's `encrypted_content` is only complete there) and kept raw: a message becomes text, a function call a tool call, reasoning becomes reasoning. Tool results go back as `function_call_output` items, in place.
- **Replay:** OpenAI's own items go back unchanged; reasoning only to the provider that produced it. Another format's text and tool calls are rewritten into OpenAI's shapes, and its reasoning is left out; the Anthropic adapter does the same in the other direction.
- **Usage** is converted to hame's terms, where input counts don't overlap: OpenAI's `input_tokens` includes the cached ones.
- **Errors:** quota and spending limits (`insufficient_quota` and similar) aren't retried; rate limits and overloads are, honoring `retry-after`. A model list (`GET /v1/models`) gives ids only, so limits stay unknown and max output falls back to a default.
- **Tests** replay **recorded** real streams (made with `examples/record_openai.rs`, stored in `tests/fixtures/openai/`): a text reply, a tool call, a PDF given as a data URL, a reply cut off by the output limit, and a reply whose prompt was read from the cache. The recorder also sent the next turn of the tool-call conversation, built by the adapter with the reasoning item (and its encrypted content) replayed, and the API accepted it; a test checks the adapter still builds that request. Cases that can't be recorded on demand (refusals, mid-stream errors, quota errors) use the event shapes from OpenAI's API reference and its SDK's generated types.

### Middleware above the adapters

Things every provider needs, written once:

- **Retries** with backoff, honoring the provider's retry-after hints; distinguish retryable errors (rate limit, overload, network) from permanent ones (bad request).
- **Fallback:** the ordered list of models a session moves through on rate or quota limits, and back on reset ([providers.md](providers.md#fallback)).
- **Usage and cost accounting** from each response's usage numbers.
- **Rate limiting** per provider key.
- **Record and replay** of raw provider traffic for tests, so adapter tests don't call real APIs.

## How it fits with sessions

The session event log ([event-log.md](event-log.md)) and provider requirements line up well, as long as we keep one rule: **history is append-only.**

- The log stores what was actually sent and received, canonical blocks plus raw provider payloads. The next request is built from the log, so it's byte-identical to the last one plus new turns. That keeps the cache warm and keeps reasoning blocks valid.
- **Never rewrite earlier turns** to inject context. Context that changes (environment, permission mode, later the ledger) is appended as small updates, not edited into the system prompt ([context.md](context.md)).
- **Compaction** (shortening old history when the context gets long) is chosen per session from pluggable strategies ([below](#compaction)); what a strategy produces is stored as new events or as data derived from the log, never by editing it.
- **Switching models mid-session** is allowed. Reasoning blocks from the old model are kept in the log; the adapter decides what to send.

## Reasoning levels

**Decided:** each model defines its own reasoning levels. There's no single abstract scale that every provider is forced into.

- Each model's levels come from its provider's model list ([below](#model-catalog)). For example, a current Claude model offers `low`, `medium`, `high`, `xhigh` and `max` (with different defaults per model), while other providers have their own sets, and some models have none.
- Clients show the levels of the selected model. A request carries the chosen level; with none chosen it carries none, and the model's own default applies. A level the model doesn't have is refused by the provider's API, like any other bad request.
- **When the model changes** (a fallback switch, or a subagent configured before its model was picked), the level maps to the nearest one the new model has, by its position in each model's ordered list. The session log records the mapping.

## Compaction

**Decided (D23):** a session's **history strategy** decides how its event log becomes the next request, and so how it's compacted. Strategies are pluggable: a trait in the daemon, chosen per session with a default from config, and later open to Luau plugins ([plugins.md](plugins.md)) through the same interface.

A strategy provides:

- **Build:** the messages for the next request, from the session's events and any data the strategy keeps.
- **Maintain:** its upkeep after each turn: deciding when to compact, writing a summary, merging tree nodes. Results are stored as events or as data derived from the log, never by editing it.
- **Tools** it gives the agent, if any.
- **Compact now:** what `/compact` does.

Three built in:

- **Provider (default where the provider has it):** the provider writes the summary; for Anthropic, on-demand compaction (beta `compact-2026-09-04`), with our own instructions for what the summary keeps. It returns a signed compaction block that later requests send back first, in place of what it summarized. On-demand rather than Anthropic's threshold compaction, which fires inside a normal response: we decide when, so it's the same moment and threshold as the summary strategy and serves `/compact` too, and Anthropic's summarizer reads the earlier thinking, which threshold compaction with custom instructions leaves out on newer models.
- **Summary (any provider, and the fallback):** our own model call writes one summary of the conversation, stored as an event marking what it replaces. The next request starts from that summary and the new turn, and replays nothing else. Keeping the last turns verbatim beside the summary, or swapping in a summary written in the background, is ruled out: the turns kept would carry reasoning produced with the full history, which newer Claude models refuse once that history has changed.
- **Tree:** the summary tree ([open-questions.md](../open-questions.md#model-providers)): the raw log stays, a tree of short summaries is built over it in batches, requests carry a view that's detailed near now and coarse in the past, and a `zoom` tool opens a line back down to raw messages. A later quality-of-life item, not on the current plan; its cache savings are to be measured on real sessions.

**Built:** the provider and summary strategies. A provider that can compact writes the summary; if it can't, or the request fails (an older model, an Anthropic-format endpoint that isn't Anthropic), the session's model writes it. They differ only in who writes the summary, so there's no strategy trait yet: it comes with the tree, the first strategy that builds requests differently.

- **When:** before a request, once the last response's size (its input, cached input and output tokens) reaches the threshold: `[compaction] threshold` in config, 150K by default. A new message is held back until the compaction is done, so it reaches the model in its own words. `/compact` (`session.compact`) queues a compaction in the inbox like a message; it runs once the turn running ends and can be cancelled.
- **The summary request** is the conversation so far plus our summarization prompt, with the same system prompt and tools, so it reads them from the prompt cache. The prompt asks for what Anthropic's guidance says a summary must keep: problems and how they were handled, approaches tried or set aside, every decision and constraint exactly as stated, where things stand, what's still open, and exact names, numbers and paths.
- **Anthropic's request** carries the conversation as it is, the `compaction` field with our prompt as its instructions, and the beta header, which every later request sending the block back carries too. The block arrives whole in its stream's start event; the usage is the sum of the response's `iterations`.
- **The result** is a `session.compacted` event with the summary (from the `<summary>` tags), the provider's block if it wrote one, and the request's usage. The next request starts with a compaction block: the provider's own, sent back as received, to the account that wrote it; anywhere else, or after a summary of our own, the summary as text. Its place in the log marks what it replaces: compaction runs in the session's runner, between requests, so nothing else of the conversation is written meanwhile. Ended `!` commands not yet given to the model stay pending across it.
- **A failed automatic compaction** is logged and the turn carries on uncompacted; a failed `/compact` ends its turn with the error.

For every strategy:

- **The context state is rebuilt in full** after a compaction ([context.md](context.md)), including the ledger, so open threads, subagents and project locations never depend on what a summary kept.
- **Never in the middle of a tool round.** Steers wait until it's done ([agent-loop.md](agent-loop.md)).
- **Earlier reasoning is dropped, not replayed** after the history it was produced with has changed.

## Model catalog

**Built:** what hame knows about models comes from the providers' own APIs, not a list in the code.

- **Each provider lists its models** (`Provider::models`): id, display name, context window, max output and reasoning levels, lowest first. Anthropic's Models API reports all of these; a format whose list says less leaves the rest unknown.
- **The daemon caches each provider's list** in its database, so a turn doesn't ask every time and works offline. A list is fetched when its provider is added, when it's more than a day old, and when a session names a model it lacks (a new release); if the provider can't be reached, the cached list is used.
- **Requests use it:** max output tokens come from the model's entry, or a conservative default when the provider doesn't say.
- **One model id stays in code:** each provider type's default model (`claude-opus-5-5` for `anthropic`), used when config chooses none. That's a product choice no API reports.
- **Proposed:** what no provider's list reports (pricing for cost accounting, image limits, which prompt profile a model uses) from models.dev or our own table, and config additions for local models whose server reports nothing.

## Providers

A provider is one account (an API key, a login or a local server), added once and named; models are `provider/model`, and an optional fallback list orders them. See [providers.md](providers.md).
