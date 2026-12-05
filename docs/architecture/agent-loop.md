# Agent loop

The loop that runs a session's turns: call the model, run the tools it asks for, repeat until it's done. It runs in the daemon (session host), talks to providers through the `llm` crate ([models.md](models.md)), and records everything in the event log ([event-log.md](event-log.md)).

## A turn

1. Build the request from the event log (append-only, D20).
2. Stream the model's response; broadcast deltas live, store completed blocks.
3. Handle the stop reason (below). If it's tool use:
   - check permissions for each call ([tools.md](tools.md)),
   - **run the calls in parallel** (Decided),
   - record **all** results, then send them back together in one message.
4. Deliver any steering messages (below), then go back to step 1.
5. When the model ends its turn, the session goes idle and the next queued message, if any, starts a new turn.

## Messages sent while the agent is working

**Decided:** two delivery modes, with **queue as the default** and an option to steer instead.

| Mode | Delivered |
|---|---|
| **Queue** | After the agent fully stops. Starts a new turn. |
| **Steer** | At the next safe point inside the current turn, so the agent sees it mid-work |

### How others do it (research, November 2026)

- **Claude Code:** messages sent while working are delivered when the current tool calls finish, within the same turn (effectively steering). Anything left is sent when the turn ends. Queued messages show greyed out and can be pulled back into the input to edit. Ctrl+Enter sends immediately, interrupting.
- **Codex CLI:** Enter steers, Tab queues. Pending input is picked up only after a model response *and its tools* finish. An experimental option aborts the current model stream when a steer arrives. Running tools are never interrupted. Undelivered input survives errors and interrupts.
- **pi:** Enter steers, Alt+Enter queues. Steering is checked only after *all* tool calls of a response finish. It once skipped the remaining tool calls when a steer arrived, and reverted that.
- **opencode:** a persisted per-session inbox; each item is marked steer or queue and can be switched until it's delivered.
- **Cursor:** queued messages wait for the end of the turn; no delivery between tool calls.

### Design

**Decided:** a persisted inbox per session. Each item has an id, an order and a delivery mode. Until it's delivered, an item can be edited, cancelled or switched between queue and steer, from any client. Inbox items are session events, so every client sees the same inbox. Clients use `input.send` (queue, steer or send now), `input.edit`, `input.cancel`, `input.switch` and `session.interrupt` ([protocol.md](protocol.md)).

**Steer points (Decided, D46):**

- After the **whole batch** of tool calls finishes and its results are recorded, before the next model request. Never between parallel calls; every tool call needs its result before anything else is added.
- After a response that ends the turn without tool calls: append the steer and continue the same turn instead of going idle.
- Steering never interrupts a running tool or a streaming response.

**Send now (Decided):** a separate action (like Claude Code's Ctrl+Enter) interrupts the turn (below) and delivers the message immediately.

**Queue delivery:** one item per new turn, in order.

**Atomic hand-off:** an item leaves the inbox in the same database transaction that appends it to the conversation. Nothing is delivered after an interrupt has started; undelivered items stay in the inbox. Steers are held during compaction and retries and delivered at the next safe point. These are the bugs other harnesses hit: steers lost into aborted runs, or stuck during compaction.

### How a steer looks to the model

- **Anthropic:** the user's words go as a text block **after** the last tool result in the same user message, marked as sent by the user while the agent was working (e.g. "The user sent the following message while you were working: …"). Anthropic's docs recommend a mid-conversation system message for most current models, but say Sonnet 5.5 and Haiku 5.5 may treat system-role injections as untrusted and should get the text block instead. The adapter picks per model. Hame's own notices go in a separate block, never mixed with the user's words.
- **OpenAI Responses:** a user message item after all the function call outputs.
- Always appended; earlier history is never edited, so prompt caches stay valid.

## Interrupting

**Decided:** Esc (or a stop button) stops the model stream and kills running tools.

- The partial response is recorded as aborted.
- Each tool call without a result gets an "interrupted by the user" result, so the history stays valid for the next request.
- Queued and steering messages stay in the inbox. Nothing typed is lost.

## Live output

**Decided:** what's still streaming isn't stored. Text, reasoning and tool input deltas go out on the session subscription as **live items** without a sequence number; a block becomes an event only once it's complete ([event-log.md](event-log.md)).

- A client that subscribes in the middle of a response gets the newest page of stored events, then a **snapshot** of the partial response so far, then the remaining deltas.
- A client that reconnects after a gap gets the newest page again, with a fresh snapshot; deltas are never replayed.

## Restarts

**Decided:** a restart pauses each turn at a safe point and the next daemon continues it as if nothing happened: before the next model request, before a response's tool calls are checked, at an open permission prompt, during a retry's back-off or while a command runs under the supervisor ([daemon.md](daemon.md#restarts-and-upgrades-drain-then-resume)). After a shutdown or a crash, the next daemon treats a turn that was running as interrupted when it starts: whatever was partial is recorded as aborted, each open tool call gets an "interrupted" result, and the inbox is untouched.

## Stop reasons

**Decided:**

| Stop reason | Meaning | Handling |
|---|---|---|
| End of turn | The model is done | Deliver pending steers (continuing the turn) or go idle and start the next queued item |
| Tool use | It wants tools | Run them and continue |
| Max tokens | Response cut off | Not an error. Cut off in text: ask the model to continue (newer Claude models don't accept a partial assistant reply to resume). Cut off mid-tool-call: discard the incomplete call and tell the model it was cut off. Defaults are high (streaming allows large outputs), so this is rare. |
| Refusal | A provider safety system declined | Show it with the provider's reason category; optionally try a fallback model (Anthropic has fallbacks built into the API). Never retry the same request blindly. |
| Pause turn | A provider-side tool needs another round trip | Resend to continue; invisible to the user |
| Context too long | The conversation outgrew the window | Compact, then retry |

**Errors:**

- **Retryable** (rate limit, overload, server error, network): retry with backoff, honoring `retry-after`, or move to the next fallback entry ([providers.md](providers.md#fallback)). Shown as "retrying" with a countdown. Phase 1 retries up to three times on the same provider; fallback comes in phase 2.
- **Permanent** (invalid request, bad key, unknown model): the session goes to the error state with the reason. Nothing is lost; after fixing the cause, retry continues from the same point.

## Session states

**Decided:**

| State | Meaning |
|---|---|
| idle | Waiting for the user |
| running | Model streaming or tools running |
| waiting for approval | A permission prompt is open |
| waiting for answer | The agent asked the user a question |
| retrying | Temporary failure, retrying automatically |
| paused | Every fallback entry is at its limit; resumes at the earliest reset |
| error | Needs the user to fix something; can be retried |

Idle, running, waiting for approval and error are stored as events, so a client that connects later sees them. Retrying (and its countdown) is live only: it's gone the moment the retry starts or gives up.

## What the model sees

**Decided**, following Claude Code (checked against its binary), in our own words:

- **A steer** is a text block after the tool results, saying the user sent it while the agent was working and that it should be addressed as the turn continues.
- **An interrupt** answers each unfinished tool call with a result saying the user interrupted it, and adds a short user note that the request was interrupted. A response cut off mid-text keeps the text streamed so far.
- **A max-tokens cut-off** gets a note asking the model to resume directly, without apologizing or recapping; a cut-off before any text or tool call says the reasoning wasn't kept. A cut-off tool call is dropped. At most three continuations per turn.

## How it runs

- **One runner per active session** in the daemon. It owns the session's conversation events; clients only add to and change the inbox.
- **Turns start** when a message is sent to an idle session. After an interrupt, a failure or a shutdown that cut off a turn, waiting items stay in the inbox until the next message is sent (or one is sent "now"). Items sent as the daemon stopped, to a session with no turn running, are delivered when the next daemon starts.
- **Before a tool call runs** it's checked ([tools.md](tools.md)): the calls of a response are checked in order, one prompt at a time, then the allowed ones run in parallel. A call declined without a message stops the turn; nothing else in that batch runs.
- **Providers, tools and the permission check are interfaces,** so tests drive the loop with a scripted model, fake tools and fixed rules.
- **Calls:** `input.send` (queue, steer or now; returns the item id), `input.edit`, `input.set_mode`, `input.cancel`, `session.interrupt` ([protocol.md](protocol.md)).

## Open

- Whether queued items can optionally be delivered all at once instead of one per turn.
- Key bindings in the TUI for steer, queue and send now.
- Retrying a failed turn from the same point without sending a new message.

## Sources

- Claude Code queueing: https://code.claude.com/docs/en/interactive-mode.md
- Anthropic mid-conversation messages: https://platform.claude.com/docs/en/build-with-claude/mid-conversation-system-messages
- Codex app-server steering: https://developers.openai.com/codex/app-server.md; source in `openai/codex` (`codex-rs/core/src/session/turn.rs`)
- pi changelog: https://unpkg.com/@earendil-works/pi-coding-agent@1.5.2/CHANGELOG.md
- oh-my-pi changelog: https://cdn.jsdelivr.net/npm/@oh-my-pi/pi-agent-core@15.11.3/CHANGELOG.md
- opencode session inbox: `anomalyco/opencode`, `packages/core`
- Cursor queueing: https://forum.cursor.com/t/cursors-queued-message-doesnt-work-well-with-codex-models/158542
