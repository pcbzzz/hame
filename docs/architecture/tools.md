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
