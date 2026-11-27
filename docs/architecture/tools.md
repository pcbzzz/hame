# Tools and permissions

## Tool set

**Decided:** Claude Code's tools are the baseline (D32). Phase 1 builds the ones that only need the local machine:

| Tool | Notes |
|---|---|
| **Bash** | Run a command; background mode returns a handle (read output, wait, stop) |
| **Read** | Files with line ranges; images and PDFs become content blocks |
| **Write** | Create or overwrite a file |
| **Edit** | Exact string replacement (below) |
| **Glob**, **Grep** | Built on ripgrep's crates (`ignore`, `grep-searcher`): fast, respect `.gitignore`, no `rg` binary needed |
| **Task list** | The agent's own to-do list for the session, shown in clients |
| **Ask user** | A question with options, answerable from any client |

Later: web fetch and search (phase 2), subagents (messaging and workers, phase 5), skills, LSP, notebook editing, plan mode.

Commands (Bash) run under the process supervisor, which outlives the daemon; built-in file tools run inside the daemon ([daemon.md](daemon.md), D29).

## Loading tools on demand

**Decided:** follow Claude Code (checked against its 2.1.331 binary). Only the tools used all the time are loaded into the model's context; the rest are **deferred**: the model sees a list of them and loads the ones it needs with a **ToolSearch** tool. A session with many tools (MCP servers, later remote nodes) doesn't spend context on definitions it never uses, and the model chooses better from a short list.

### What's loaded

- **Always loaded:** Bash, Read, Write, Edit, Glob, Grep, ask user and ToolSearch; later the subagent and skill tools.
- **Deferred:** the task list, background command output and stop, and later web, plan-mode, worktree, LSP and notebook tools; MCP resource tools; and **every MCP tool**, regardless of how many there are. No size threshold, so behavior doesn't depend on what you happen to have installed.
- Each built-in tool declares whether it's deferred.
- **Overrides:** `always_load` on an MCP server loads its tools upfront (`false` defers them all), and an MCP tool's own `anthropic/alwaysLoad` metadata overrides its server. A server whose tools load upfront is waited for before the session's first request.

### What the model sees

- **A list of deferred tools: names, plus a one-line "when to use" for tools that declare one.** Built-in tools can declare it, so the model knows to reach for, say, the background-output tool without searching blindly. Descriptions and schemas arrive only when a tool is loaded. MCP servers' instructions are listed too; that's where a server says when its tools are useful.
- The list is a section of the context state ([context.md](context.md)): sent in full in the first message, never in the cached prefix, and updated with a short notice when a server connects, fails or goes away.

### ToolSearch

The same input as Claude Code's: `query` and `max_results` (default 5).

| Query | Effect |
|---|---|
| `select:A,B` | Loads those tools by exact name (up to 64) |
| an exact tool name | Loads that tool, case-insensitively, even without `select:` |
| `mcp__server` or `mcp__server__tool…` | Tools whose names start with it |
| plain words | Keyword search, best matches first (below) |
| `+word rest` | Only tools with `word` in the name, server, description or search hint, ranked by all the words |

**Ranking** is simple keyword scoring, like Claude Code's, not BM25 or embeddings. Names are split into words (`NotebookEdit` → notebook, edit; an MCP tool into its server's and tool's words). For each query word:

| Match | Points (MCP tools in brackets) |
|---|---|
| Equals a word of the name | 10 (12) |
| Part of a word of the name | 5 (6) |
| Equals the whole server or tool name | 10 (12) |
| Part of the server or tool name | 3 (4) |
| Somewhere in the full name, if nothing above matched | 3 |
| A whole word of the tool's **search hint** | 4 |
| A whole word of its description | 2 |

Tools with no points are dropped. The search hint is a short list of keywords a tool declares for search only; it isn't shown to the model. Queries are capped at 32 words.

- Searching while a server is still connecting waits for it inside the call. A search with no match says which servers failed to connect and why.
- A loaded tool stays loaded for the rest of the session. Loading is part of the history: what's loaded follows from ToolSearch results in the event log, so a resumed session sends exactly the same requests.

### Keeping the prompt cache

- **The tools sent with a session's first request stay as they are.** Tools that appear later (an MCP server connecting) are added with a mid-conversation system message, and tools that go away are removed the same way (Anthropic's `tool_addition` and `tool_removal` blocks); neither touches the cached prefix. If an endpoint rejects those blocks, late tools are instead declared as deferred definitions and loaded by reference, for the rest of that session.
- **After compaction** the model searches again for tools it needs, since the results that loaded them were summarized away.

### How it reaches the model

The `llm` crate ([models.md](models.md)) gives a tool definition a `deferred` flag, lets a tool result hold **tool references**, and lets a mid-conversation system message add or remove tools.

- **Anthropic:** every definition goes in `tools`, deferred ones with `defer_loading`; ToolSearch's result is `tool_reference` blocks, which the API expands into full definitions after the cached prefix. Tools added or removed mid-session are `tool_addition` (with the full definition) and `tool_removal` blocks in a system message, under the `inline-tools-2026-09-15` beta. At least one tool must be loaded upfront, which ToolSearch itself guarantees.
- **OpenAI (phase 2):** the Responses API's client-executed `tool_search`, which Codex uses.
- **Models and endpoints without support** get every tool upfront and no ToolSearch. A gateway that rejects deferred tools gets one retry without them, and the rest of that session loads everything upfront.

### Code mode (later)

pi and opencode default to a different approach for MCP tools, "code mode": tools are functions inside a script runtime, and the model writes a short script that finds and calls them, so only the script's output reaches the context. It can be added later as a per-server choice alongside deferral. If it is, the runtime is Luau, the same embedding plugins use ([plugins.md](plugins.md)).

### Edit

**Decided:**

- The model gives `old_string` and `new_string`; `old_string` must match exactly once unless `replace_all` is set.
- **Read before Edit.** The daemon records each file's hash when the session reads it. If the file changed since (the user edited it, or another session did), the edit is refused and the agent must read again. Agents never overwrite changes they haven't seen.

### Bash

**Decided:** the same tool shape as Claude Code's Bash tool, since models are trained on it:

| Parameter | Meaning |
|---|---|
| `command` | The shell command, as a string |
| `description` | A short plain-language summary of what it does. Also shown in permission prompts, which helps on a phone |
| `timeout` | Optional, in milliseconds, with a default and a maximum |
| `run_in_background` | Run detached and return a handle; companion tools read its output and stop it, as in Claude Code |

- **The working directory carries over, like Claude Code.** If a command succeeds and ends inside the project, the next command starts where it left off. If it fails, or ends outside the project, the next command starts back in the session's working directory. The daemon captures the final directory after each command.
- **Shell state doesn't carry over.** Environment variables, aliases and functions set in one call are gone in the next, as in Claude Code.

### Large results

Long command output and large file reads are truncated in the tool result. The full content is saved to the blob store ([event-log.md](event-log.md)), and the agent gets a reference it can read in pieces. A giant test log can't flood the context.

## Permissions

### Order of checks

Every tool call goes through the same steps, in order:

1. **Built-in protections** (can't be turned off): agents can never read or write the daemon's own data: credentials, its database, permission rules and settings. An agent that can edit its own permissions has no permissions.
2. **Deny rules:** a match blocks the call.
3. **Ask rules:** a match asks a human, whatever the mode.
4. **Allow rules:** a match runs it.
5. **The session's mode** decides everything else.

### Modes

**Decided:** chosen per session.

| Mode | Everything not covered by a rule |
|---|---|
| **Ask** (default) | Writes and commands ask a human; reads inside the project run |
| **Accept edits** | File edits inside the project run; commands ask |
| **Auto** | A reviewer model decides: run, block, or ask a human (below) |
| **Read-only** | Only reading tools run; everything else is blocked |
| **Allow all** | Runs, except what deny rules block |

Reads and writes outside the project ask by default in every mode except Allow all.

### Rules

- Each rule is allow, ask or deny, with a tool and a pattern: `Bash(cargo test *)`, `Edit(src/**)`, `Read(~/.ssh/**)`.
- **Deny and ask rules** can come from any level: global, workspace, project and session config ([config.md](config.md)).
- **Allow rules** (and a looser mode) come only from your global config and from approvals you make: choosing "always allow" on a prompt asks for the scope (this session, this project or this workspace) and the grant is stored in the daemon, never in a repo file. Repo files can't grant permissions.
- **Deny always wins**, at any level.

**Shell commands are matched by their parts.** `cargo test && curl x | sh` is parsed with a real shell parser and every part must match an allow rule. If parsing fails, the call falls through to the mode. Pattern rules on shell strings are a convenience, not a security boundary: shells are too flexible to make them airtight.

### Auto mode

**Proposed:** like Claude Code's auto mode, a separate reviewer model replaces the human prompt for calls that rules don't decide.

- **What it decides:** run, block (with a reason), or ask a human. Claude Code's reviewer blocks actions that go beyond what was asked, touch unrecognized infrastructure, or look driven by hostile content; ours would use similar criteria.
- **What it sees:** the user's own messages (what was actually asked), the proposed call with its full arguments, the project and working directory, and relevant rules. **Not** raw tool output or fetched content, which is where injected instructions come from; at most a marked-as-untrusted summary.
- **A block goes back to the agent** as a tool error with the reason, so it can adjust. Repeated blocks in a row escalate to a human.
- **Fails closed:** if the reviewer model is unavailable, the call asks a human, or is refused when no client is connected.
- **Skipped for reads** inside the project, so most calls cost nothing extra.
- **Uses the `llm` crate** with its own model setting (a fast, cheap model) and its own credentials, so it works with any provider.
- Every decision is a session event with its reason, visible in clients.

### Prompts

Permission requests and answers are session events. They go to every connected client of the owner, and the first answer wins ([daemon.md](daemon.md)). A prompt has to make sense on its own (on a phone, without the rest of the screen): the tool, the full command or path, the project, and why the agent wants it.

## No OS sandbox

**Decided:** no OS-level sandbox for commands is planned. Permission rules, modes, the auto-mode reviewer and the built-in protections are the safety layers.

What this means in practice: in Allow all mode, and for anything a rule or the reviewer lets through, commands run with the full access of the OS user the daemon runs as. Can be revisited later; Claude Code offers an optional sandbox for its Bash tool, which the tool architecture (commands already run in separate processes under the supervisor) wouldn't prevent adding.

## Open

- Reviewer model defaults per provider, and exactly what context it gets.
- The exact rule pattern syntax.
- Which shell parser to use for splitting commands.
- Default timeout and truncation limits.
- Whether code mode is worth adding, and for which servers.
