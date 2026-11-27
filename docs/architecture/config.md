# Config

## Files

**Decided:** the same TOML format at every level of the settings cascade ([projects.md](projects.md)).

| Level | File | Who controls it |
|---|---|---|
| Global | `~/.config/harness/config.toml` | You only |
| Workspace | `<workspace>/.harness/config.toml`, e.g. `~/Projects/.harness/config.toml` | Whoever controls that folder; it may be a repo |
| Project | `<project>/.harness/config.toml` | The repo: shared with anyone who clones it |
| Project, personal | `<project>/.harness/config.local.toml` | Meant to be yours, but it sits in the repo folder, so a repo could ship one |
| Session | The daemon's database | Lives with the session |

This follows Claude Code (user settings, a committed project file and a personal local file) and Codex (a user `config.toml` plus a project file).

- **TOML:** easy to read and edit by hand, the Rust convention, and what Codex uses. When the daemon writes a change it uses `toml_edit`, which keeps comments and formatting.
- **No CLI for config** (D67). Settings are edited in the files or, later, from the TUI; clients read and change them through daemon calls.
- **Overrides:** `HARNESS_HOME` moves every folder ([development.md](../development.md)).

## Settings

The settings that exist so far (more are added as features land):

```toml
[model]
default = "claude-opus-5-5"   # built-in default if nothing sets it
reasoning = "high"            # optional; else the model's own default

[credentials]
anthropic = "anthropic-3fa2c1"   # optional; else the provider's default credential

[permissions]
mode = "ask"                  # global config only may loosen; see below
allow = ["Bash(cargo test *)"]   # global config only
ask   = []
deny  = ["Read(~/.ssh/**)"]

[instructions]
text = "Prefer small commits."

[[workspace]]                 # global config only
path = "~/Projects"
```

### How levels combine

- **Single values** (model, reasoning, credential, mode): the most specific level wins, in the order global, workspace, project, personal project file, session.
- **Lists** (allow, ask, deny rules) **add up across levels**: a rule from any level applies, and deny always wins.
- **Instructions** are joined in level order.
- **Every value keeps its source**, so a client can show where a setting came from.

### Only you grant permissions

**Decided:** repo files can never grant permissions. Granting means allow rules or a looser permission mode, and it comes from only two places:

- **your global config**, a file only you control;
- **approvals you make in a client**: the "always allow" choice on a permission prompt, scoped to this session, this project or this workspace. These grants are stored in the daemon's database, keyed by project or workspace, never written into a file inside a repo.

Workspace and project files (personal ones included) can make things stricter (deny and ask rules, a stricter mode) and set everything that isn't a permission: model, reasoning, credential choice, instructions. A `git pull` can tighten a project's permissions but never loosen them. The workspace list is global-only too.

## Trust

**Decided:** projects define trust, and **adding a project is trusting it**. Nothing in a project folder is read until then: not its `.harness/` config, not its `AGENTS.md`.

- **Sessions only run in trusted projects.** You add a project from a client by picking its folder; that's the trust decision.
- **A project synced from one of your own nodes arrives trusted:** the receiving daemon knows the copy came from your node (verified by its device key), so trust travels with it ([projects.md](projects.md)).
- **A folder from anywhere else isn't trusted,** wherever it is. If an agent clones a repo from the internet on some node and wants to start a session there, the request becomes a "trust this project?" prompt that reaches you through your clients, the same way permission prompts do. Approving it adds the project.
- **Trust is stored in the daemon** (per project, shaped to sync between your nodes later), never in the repo.
- Since repo files can't grant permissions, trust only decides whether a project's files are read at all.

Registering a workspace (editing `[[workspace]]` in your global config) trusts that workspace's own config file, not the projects inside it.

## Live updates

**Decided:** config changes apply live, and clients see them as they happen.

- **The daemon watches only what's active.** The global config is always watched. A project's `.harness/` folder is watched only while the project is active: a client is subscribed to its config, or one of its sessions is running a turn or has messages waiting in its inbox. Watching stops shortly after the last of those ends. A workspace's `.harness/` folder is watched while any of its projects is active.
- **Changes made while a project wasn't watched still count:** before a session starts a turn, the daemon checks that project's config files for changes (a cheap modification-time and size check) and reloads them if needed.
- **How it watches:** folders rather than files (editors often save by writing a temporary file and renaming it), noticing a `.harness/` folder that appears, and debouncing briefly so one save is one reload.
- **`config.subscribe {working_dir}`** streams the effective settings (with sources and errors), then a fresh version whenever something changes. A TUI showing the current model or mode updates the moment a file is saved.
- **Running sessions** pick up changes at their next turn; where the model needs to know (e.g. a new permission mode), it gets a context update ([context.md](context.md)).
- **Changing the workspace list** starts or stops watching those workspaces.
- **Invalid files:** a file that becomes invalid keeps its last good version, and subscribers see the error immediately. A file that's invalid from the start counts as absent, with the error reported. Unknown keys produce a warning, not a failure, so a newer config doesn't break an older daemon.

## Other rules

- **No secrets in config files.** Credentials live in the OS keychain or a private file, and config refers to them by id ([credentials.md](credentials.md)).
- **Clients change settings through the daemon**, which writes the file. Editing files by hand works too.

## Open

- The full list of settings at each level.
- Whether the global config syncs between your nodes (phase 5), the way credentials can.
