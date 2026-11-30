# Providers

A **provider** is one account hame sends model requests to: your Anthropic API key, a second Claude account, OpenRouter, a local Ollama. Providers live in daemons, sync between your nodes when allowed, and can be listed in a fallback order so a session keeps running when one runs out.

## What a provider is

**Decided:**

- **A name, a type, an endpoint and a sign-in.**
  - **Type:** what it connects to, named the way opencode, pi and models.dev name them: `anthropic`, `openai`, `google`, `deepseek`, `openrouter`, and `openai-compatible` for any server speaking OpenAI's Chat Completions format (Ollama, LM Studio, vLLM). Each type uses one of the `llm` crate's API formats ([models.md](models.md)). Provider plugins add types (D33).
  - **Name:** defaults to the type; a second provider of the same type needs its own (`claude-max`).
  - **Endpoint:** the type's official one, or a URL given when adding it (required for `openai-compatible`).
  - **Sign-in:** chosen while adding: an API key, or another method where the type has one (a plugin's login flow, or running Claude Code itself; see [Anthropic login options](#anthropic-login-options-research-november-2026)). The key is optional: whether an endpoint needs one is up to it, and verifying when adding asks it.
- **Adding one:** `hame provider add <type> [--name <name>] [--url <url>] [--no-verify]`, or the same from the TUI. A key is read at a hidden prompt or from stdin, never as an argument (shell history). Also `hame provider list` and `hame provider remove <name>`.
- **Checked when added** with a call that costs nothing (Anthropic's Models API). A rejected key isn't stored; an unreachable provider is reported as such, not as a rejection. `--no-verify` skips the check.
- **Local clients only:** calls that add or remove providers are refused for anything but a local connection.
- **Never in config files.** Providers hold secrets, and OAuth tokens refresh behind the scenes, so they're defined only through the daemon. Config refers to them by name. A repo's config can choose among your providers but can never add one, so it can't point requests at a server of its own.

## Where providers live

- **Only in daemons.** Clients (phones, the TUI on a laptop that isn't running a daemon) never hold provider secrets.
- **Secrets at rest (Decided, built):** a provider's key or tokens go in the OS keychain (macOS Keychain, Windows Credential Manager, Secret Service on Linux desktops). Where there's no usable keychain (typically a headless Linux server), they go in `credentials.json` in the data folder, created readable only by the user, as `gh`, the AWS CLI and Claude Code do. Encrypting that file with a key stored beside it would add nothing. `HAME_SECRET_STORE` forces `keychain` or `file`; the default, `auto`, tries the keychain first. Verified against the real macOS Keychain; the Linux Secret Service and Windows Credential Manager paths haven't been run yet.
- **Everything else** (name, type, endpoint, sign-in kind, the key's last four characters) lives in the daemon's database, never the secret. Raw provider blocks are tagged with the provider that produced them.
- Secrets are never written into session event logs, envelopes, logs or gossip in plaintext. The data and state folders are private to the user, since session history and logs hold whole conversations.

## Models are named by provider

**Decided:** a model is `provider/model`, split on the first `/`: the provider's name, then that provider's own model id, unchanged. `anthropic/claude-opus-5-5`, `claude-max/claude-opus-5-5`, `ollama/qwen3:32b`, `openrouter/deepseek/deepseek-r1`.

- The model says where its requests go, so sessions never have providers assigned to them.
- The model catalog supplies limits, reasoning levels and pricing for models it knows; an unknown model gets conservative defaults or limits declared in config ([models.md](models.md#model-catalog)).

## Zero configuration

**Decided:** nothing needs setting up beyond adding a provider.

- With no provider added, the TUI asks you to add one.
- With one provider, its type's default model is everyone's default. Config comes in only to choose differently: a global default model, or a workspace using another provider's models ([config.md](config.md)).

## Fallback

**Decided:** an optional, ordered list of models to use when one runs out. One mechanism covers all of these:

```toml
# a subscription until its weekly limit, then API credits
fallback = ["claude-max/claude-opus-5-5", "anthropic/claude-opus-5-5"]

# several accounts of the same kind
fallback = ["claude-max/claude-opus-5-5", "claude-max-2/claude-opus-5-5"]

# another model when Claude runs out
fallback = ["anthropic/claude-opus-5-5", "deepseek/deepseek-v4"]
```

- **Set like any setting**, globally or per workspace, project or session ([config.md](config.md)). With no list, a session just uses its model.
- **The session's model goes first,** then the list's entries in order, skipping duplicates.

### How it behaves (Proposed)

Each entry has a state:

| State | Meaning |
|---|---|
| available | usable now |
| limited until T | hit a rate or usage limit; T comes from the provider's reset or retry-after information |
| exhausted | quota used up for the billing period |
| broken | invalid key, expired login, revoked |

- **Sticky per session.** A session stays on one entry as long as it works; switching has a real cost (below), so it doesn't rotate on every request.
- **Move on at limits.** On a rate-limit or quota error, the session moves to the next available entry and continues. If none is available, it pauses until the earliest reset and notifies the user.
- **Move back on reset.** When an earlier entry resets, sessions return to it at the next turn boundary, since a later one usually costs more (e.g. API credits after a subscription). That costs one cache miss.
- **Shared state.** Entry states spread over gossip, so when one node learns an account is limited, other nodes skip it instead of hitting the same error.

### Switching isn't free

- **Prompt caches are per account or organization,** so the first request after a switch pays full price for the whole context.
- **Some reasoning blocks are tied to the account that produced them.** Newer Claude models only accept their thinking blocks in the account (or a linked account) that created them. Raw blocks are tagged with the provider that produced them, so the adapter knows what it can replay after a switch; blocks from another API format are never replayed.
- **A different model** gets the nearest reasoning level it has (D22).
- Switches are session events, so it's visible why a turn suddenly cost more.

## Syncing between nodes

**Decided:** providers can sync between your nodes, and whether a node receives them is chosen **when the node is added** to your network (and can be changed later).

At pairing time, the user picks what the new node gets:

- **All providers**
- **Selected providers** (e.g. personal accounts yes, work accounts no)
- **None** (the node uses only providers added on it directly)

### How it stays secure (Proposed)

```
provider "anthropic"
  ciphertext            ← encrypted once with a random data key
  wrapped data key for: macbook, home-server    ← one copy per allowed node,
                                                   encrypted to that node's
                                                   encryption key
```

- **Each node gets its own copy of the data key, encrypted to that node.** Only nodes the user allowed can decrypt the provider's secret. The replicated record can travel over gossip or sit on a service node without exposing anything.
- **Nodes need an encryption key** alongside their signing key. The device list ([identity.md](identity.md)) publishes it, so it's covered by the user key's signature: an attacker can't slip in their own key to receive secrets.
- **Granting a new node** means a node that already holds the secret wraps the data key for the new node. The user approves this as part of pairing.
- **Per-provider scope:** each provider lists which nodes may hold its secret. Wrapping for any other node is refused.

### Revocation has a limit

Removing a node stops it from receiving **new** or **updated** secrets. It can't make the node forget a key it already decrypted. So revoking a node that held secrets should:

1. remove its wrapped copies and re-encrypt with a new data key,
2. **prompt the user to rotate** each provider key that node held, listing them.

This is the main reason for per-node scopes: a compromised Raspberry Pi should only leak the keys it actually needed.

## OAuth logins

Some provider types offer OAuth logins in addition to API keys. They add one problem API keys don't have: **refresh tokens are often single-use.** If two nodes refresh the same login at the same time, one of them invalidates the other's token and the login breaks.

**Proposed:** one node at a time holds the **refresh lease** for each OAuth login.

- The lease holder refreshes the token and shares the new access token (wrapped per node, as above).
- Leases are coordinated over gossip with an expiry, so if the holder goes offline another node takes over.
- Other nodes only ever use access tokens, never refresh themselves.

## Anthropic login options (research, November 2026)

| Option | What it bills | Can a third-party app use it? |
|---|---|---|
| **API key** | API usage on a Console organization | Yes |
| **Claude subscription login** (Pro/Max, as used by Claude Code) | Subscription limits | **No.** Anthropic's Claude Code legal page says third-party developers may not offer Claude.ai login in their own apps, or collect, store or intermediate Claude.ai credentials or session tokens. Sign-in must complete through Anthropic's own flow. There's no public client registration; apps that reused Claude Code's client ID were blocked starting January 2026, and Crush and opencode removed their Claude login after requests from Anthropic. Tools that still offer it (e.g. oh-my-pi, a fork of pi, through plugins like `@pi-plugins/claude-oauth`) do so by imitating Claude Code's OAuth client and request signatures, which keeps working only until Anthropic changes its checks. |
| **Console login** (as used by the `ant` CLI) | API usage | Meant for your own machine; the client ID isn't published for third-party apps. |
| **Claude Platform OAuth apps** (beta) | API usage, billed to the signing-in organization | Yes, but it's built for apps with a backend: an organization admin registers the app, client authentication uses a JWT from your own identity provider, and organizations with only a subscription can't link. Refresh tokens are single-use; reusing a replaced one revokes the whole connection. |
| **Running Claude Code itself** (the unmodified binary or the Agent SDK) | Subscription limits (per Anthropic's support article on Agent SDK usage) | Yes. Claude Code owns the login and its tokens; hame never sees them. |

Also relevant: since October 2026, Max, Ultra and Team plans include monthly API credits usable with an API key from a linked Console organization.

**How limits show up.** For API keys, a documented 429 `rate_limit_error` with `retry-after` and reset headers (and distinct error codes for spend caps). For subscription tokens, observed but undocumented `anthropic-ratelimit-unified-*` headers report 5-hour and 7-day utilization and reset times.

Sources: code.claude.com/docs/en/legal-and-compliance, code.claude.com/docs/en/authentication, platform.claude.com/docs/en/manage-claude/oauth-apps/overview, platform.claude.com/docs/en/api/rate-limits, support.claude.com/en/articles/15036540, github.com/charmbracelet/crush/pull/1783, github.com/anomalyco/opencode/pull/18186.

## Terms of service

**Decided:** whether a particular setup complies with a provider's terms is the user's call, not something hame decides for them. We provide the mechanism; users choose which providers to add and in what order to use them.

One practical point for us as developers: a provider can technically block third-party clients from using a login type, independent of any user's choice. Fallback handles that gracefully: a blocked login is marked broken and the session moves to the next entry.
