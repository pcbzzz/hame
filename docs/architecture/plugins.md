# Plugins

## What plugins are for

Extension points the daemon offers to third parties: custom model providers and login flows, company AI gateways, hooks and commands. The project keeps the plugin system general; what someone builds on it is their responsibility.

| Extension | Mechanism |
|---|---|
| **Providers** (model adapters and login flows) | Luau plugin |
| **Hooks** (before/after tool calls, on session events) | Luau plugin |
| **Commands** (slash commands) | Luau plugin |
| **Tools** | **MCP servers**, the existing standard. No second tool mechanism. |

Anything that needs heavy computation or another language can be an MCP server or a separate process. **Skills** aren't plugins: they're folders of instructions loaded the way other harnesses load them ([context.md](context.md)).

## Why Luau

**Decided:** plugins are written in [Luau](https://luau.org), embedded through the `mlua` crate.

- **Built for untrusted code.** Roblox runs untrusted scripts with it, so its sandbox is heavily tested. Its standard library has no file, network or process access.
- **Capabilities, not ambient access.** A plugin can only reach the outside world through host functions we provide (`http`, `json`, `base64`, `sha256`, `pkce`, `credential`, `browser_login`, ...). Each one checks what that plugin was approved for.
- **Limits.** `mlua` supports Luau's sandbox mode, memory limits and an interrupt hook for runaway code.
- **Async.** `mlua` connects Luau coroutines to Rust futures, so a plugin can stream without blocking the daemon.
- **Easy to write and review.** Provider plugins are mostly glue code, a few dozen lines. Gradual typing plus shipped type definitions give authors checking and autocomplete through luau-lsp. Plugins are readable source you can inspect before approving.

Trade-offs accepted: one language for plugin authors, and isolation that depends on Luau's sandbox and on our host bindings being correct (a softer boundary than WebAssembly). The binding surface is small and entirely ours. WebAssembly can be added later if a real need appears.

## Provider plugins

### The daemon runs the agent loop, not the plugin

```
daemon (always ours)                            provider (built-in or plugin)
────────────────────────────────                ─────────────────────────────
agent loop: build context from event log  ──►   Request (canonical)
                                                  │ translate, authenticate, send
tool execution, permissions, retries,      ◄──   stream of canonical Events
fallback, event log, budgets, compaction             (text, reasoning, tool calls,
                                                   usage, stop reason, raw blocks)
```

A provider turns one canonical request into a stream of canonical events ([models.md](models.md)). Tools, permissions, history, retries and failover stay in the daemon, so a plugin can't get them wrong.

### Three levels

The daemon ships built-in **wire formats**: Anthropic Messages, OpenAI Responses, OpenAI-compatible Chat Completions, Gemini. A plugin takes over as much as it needs:

**1. Auth only.** A known API format; only the login differs. The most common case: company gateways, other OAuth flows.

```lua
-- Sketch, not the final API.
return provider {
  wire = "anthropic",                       -- the built-in adapter does all translation
  login = function(ctx)                     -- start a login
    local pkce = ctx.pkce()
    return ctx.browser_login{ url = "...", verifier = pkce.verifier }
  end,
  refresh = function(ctx, cred) ... end,    -- get a new access token
  authorize = function(ctx, req, cred)      -- per request
    req.headers["authorization"] = "Bearer " .. cred.access_token
  end,
}
```

**2. Adjustments.** A known format with quirks (a renamed field, an extra header, mapped model names). The plugin gets hooks on the outgoing request and incoming events; the built-in adapter does the rest.

**3. Full adapter.** An API unlike any built-in format. The plugin builds the HTTP request and maps the response to canonical events. The host parses the stream, so the plugin only maps events:

```lua
stream = function(ctx, req, cred)
  for ev in ctx.http.stream_sse(build_request(req, cred)) do
    if ev.type == "delta" then ctx.emit.text_delta(ev.index, ev.text)
    elseif ev.type == "tool" then ctx.emit.tool_input_delta(ev.index, ev.json)
    elseif ev.type == "done" then ctx.emit.stop("end_turn", ev.usage) end
  end
end
```

At every level, a provider plugin also:

- declares its models for the catalog: context window, reasoning levels, capabilities, pricing
- can report its account's [quota](providers.md#quota) (plan windows, credits, spend limits) the same three ways a built-in adapter does: from a response's headers or stream, from an optional `quota` function the daemon calls for an endpoint, and as a reset time on a limit error

  ```lua
  -- Sketch, not the final API.
  quota = function(ctx, cred)
    local key = ctx.http.get_json("https://example.com/api/key", { authorization = "Bearer " .. cred.key })
    return { balances = { { label = "Credits", unit = "USD", spend = { spent = key.usage, limit = key.limit } } } }
  end,
  on_response = function(ctx, res)           -- headers of every response
    return { windows = { { id = "weekly", label = "Weekly", used_percent = tonumber(res.headers["x-weekly-used"]) } } }
  end,
  ```

- hands back raw provider payloads, so the event log can rebuild requests byte-for-byte
- stores secrets only through the `credential` host API, so its providers sync and fall back like built-in ones ([providers.md](providers.md))

### Not a provider: agent backends

Something that runs its own agent loop and tools (for example Claude Code driven as a subprocess) can't fit the provider interface. That would be a separate kind of extension, an **agent backend**. Not designed yet.

## Permissions

- Each plugin ships a manifest declaring what it needs: network hosts, its own credentials, which hooks or commands it registers.
- The user approves those at install time, and again whenever an update asks for more.
- Host functions enforce the manifest on every call.

## Open

- Where plugins come from (a registry, git URLs, local folders), and whether they're signed.
- Whether plugins sync across your nodes the way providers do.
- Versioning of the plugin API.
- The hook points and their exact semantics.
- Whether agent backends are worth designing, and when.
