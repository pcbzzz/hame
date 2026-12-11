# Config

## Files

**Decided:** the same TOML format at every level of the settings cascade ([projects.md](projects.md)).

| Level | File | Who controls it |
|---|---|---|
| Global | `~/.config/hame/config.toml`, synced to your nodes that accept it | You only |
| Machine | `~/.config/hame/machine.toml`, never synced: this machine's own settings, and overrides of the global file here | You only |
| Workspace | `<workspace>/.hame/config.toml`, e.g. `~/Projects/.hame/config.toml` | Whoever controls that folder; it may be a repo |
| Project | `<project>/.hame/config.toml` | The repo: shared with anyone who clones it |
| Project, personal | `<project>/.hame/config.local.toml` | Meant to be yours, but it sits in the repo folder, so a repo could ship one |
| Session | The daemon's database | Lives with the session |

This follows Claude Code (user settings, a committed project file and a personal local file) and Codex (a user `config.toml` plus a project file).

- **TOML:** easy to read and edit by hand, the Rust convention, and what Codex uses. When the daemon writes a change it uses `toml_edit`, which keeps comments and formatting.
- **No CLI for config** (D67). Settings are edited in the files or, later, from the TUI; clients read and change them through daemon calls.
- **Overrides:** `HAME_HOME` moves every folder ([development.md](../development.md)).

## Settings

The settings that exist so far (more are added as features land):

```toml
[model]
default = "anthropic/claude-opus-5-5"   # provider/model; else your provider's default model
reasoning = "high"            # optional; else the model's own default
fallback = ["anthropic/claude-opus-5-5", "deepseek/deepseek-v4"]   # optional; see providers.md

[compaction]
threshold = 150000            # tokens; past this a conversation is compacted; see models.md#compaction

[permissions]
mode = "ask"                  # only global or machine config may loosen; see below
allow = ["Bash(cargo test *)"]   # global or machine config only
ask   = []
deny  = ["Read(~/.ssh/**)"]

[instructions]
text = "Prefer small commits."

[subagent]
model = "anthropic/claude-haiku-5-5"   # optional; else a blueprint's, else the starting session's model

[messages]
delivery = "notify"           # or "inline"; how a working session gets messages from other sessions
reminder_rounds = 5           # tool rounds with unread messages before the notice comes again

[shell]                       # machine.toml only
git_bash = 'C:\Users\me\scoop\apps\git\current\bin\bash.exe'   # Windows: Git Bash outside the usual places

[files]                       # machine.toml only
stop_watching_after = "10m"   # a duration ("1h 30m") or "never"; see clients.md

[auto]                        # global or machine config only; see tools.md#auto-mode
model = "anthropic/claude-sonnet-5"   # optional; else the session provider's default reviewer
environment = ["Pushing to github.com/acme is trusted"]
allow = ["Running database migrations against the local dev database"]
deny  = ["Anything touching the production cluster"]

[[workspace]]                 # machine.toml only
path = "~/Projects"
default = true                # where projects synced from other nodes land; else the first

[sync]                        # machine.toml only
config = true                 # take the global config.toml synced from your other nodes
```

### How levels combine

- **Single values** (model, reasoning, fallback list, compaction threshold, mode): the most specific level wins, in the order global, machine, workspace, project, personal project file, session.
- **Lists** (allow, ask, deny rules) **add up across levels**: a rule from any level applies, and deny always wins.
- **Instructions** are joined in level order.
- **Every value keeps its source**, so a client can show where a setting came from.

### Only you grant permissions

**Decided:** repo files can never grant permissions. Granting means allow rules or a looser permission mode, and it comes from only two places:

- **your global and machine config**, files only you control;
- **approvals you make in a client**: the "always allow" choice on a permission prompt, scoped to this session, this project or this workspace. These grants are stored in the daemon's database, keyed by project id or workspace, never written into a file inside a repo. Project grants travel with the project to your other nodes ([projects.md](projects.md#project-identity)); workspace grants stay on their node, as workspaces do.

Workspace and project files (personal ones included) can make things stricter (deny and ask rules, a stricter mode) and set everything that isn't a permission: model, reasoning, fallback, instructions. They choose only among providers you added; providers are never defined in config. A `git pull` can tighten a project's permissions but never loosen them. The workspace list and the shell are machine-only: a repo file mustn't choose what runs commands, and their paths differ between machines. So is `[files]`, which spends the daemon's memory and watchers rather than shaping a session. `[auto]` is global or machine only: a repo file mustn't tell the reviewer what's safe.

## Syncing between your nodes

**Decided:** the global `config.toml` syncs between your nodes that accept it; `machine.toml` never does.

- **Each node decides for itself, at any time,** with `[sync] config = true` in its `machine.toml`, set by hand or from a client. Pairing offers the first choice. A node that accepts gets your allow rules and permission mode, so a production box you add can stay out.
- **The newest version wins.** Editing the file on any accepting node sends it to the others. The daemon replaces the file only when it has changed elsewhere, never merging into it.
- **Turning sync off** leaves the file as it is, now this node's own. **Turning it on** with a file that differs from the synced one asks which to keep.
- **Machine-only sections** (`[shell]`, `[[workspace]]`, `[files]`, `[sync]`) live in `machine.toml`; anything else there overrides the global file on this node, e.g. a different model on a slow box.

## Trust

**Decided:** projects define trust, and **adding a project is trusting it**. Nothing in a project folder is read until then: not its `.hame/` config, not its `AGENTS.md`.

- **Sessions only run in trusted projects.** You add a project from a client by picking its folder; that's the trust decision.
- **A project synced from one of your own nodes arrives trusted:** the receiving daemon knows the copy came from your node (verified by its device key), so trust travels with it ([projects.md](projects.md)).
- **A folder from anywhere else isn't trusted,** wherever it is. If an agent clones a repo from the internet on some node and wants to start a session there, the request becomes a "trust this project?" prompt that reaches you through your clients, the same way permission prompts do. Approving it adds the project.
- **Trust is stored in the daemon** (per project, shaped to sync between your nodes later), never in the repo.
- Since repo files can't grant permissions, trust only decides whether a project's files are read at all.

Registering a workspace (editing `[[workspace]]` in your global config) trusts that workspace's own config file, not the projects inside it.

## Live updates

**Decided:** config changes apply live, and clients see them as they happen.

- **The daemon watches only what's active.** The global config is always watched. A project's `.hame/` folder is watched only while the project is active: a client is subscribed to its config, or one of its sessions is running a turn or has messages waiting in its inbox. Watching stops shortly after the last of those ends. A workspace's `.hame/` folder is watched while any of its projects is active.
- **Changes made while a project wasn't watched still count:** before a session starts a turn, the daemon checks that project's config files for changes (a cheap modification-time and size check) and reloads them if needed.
- **How it watches:** folders rather than files (editors often save by writing a temporary file and renaming it), noticing a `.hame/` folder that appears, and debouncing briefly so one save is one reload.
- **`config.subscribe {path}`** streams the effective settings (with sources and errors), then a fresh version whenever something changes. A TUI showing the current model or mode updates the moment a file is saved.
- **Running sessions** pick up changes at their next turn; where the model needs to know (e.g. a new permission mode), it gets a context update ([context.md](context.md)).
- **Changing the workspace list** starts or stops watching those workspaces.
- **Invalid files:** a file that becomes invalid keeps its last good version, and subscribers see the error immediately. A file that's invalid from the start counts as absent, with the error reported. Unknown keys produce a warning, not a failure, so a newer config doesn't break an older daemon.

## Other rules

- **No secrets in config files.** Providers and their secrets live in the daemon, and config refers to providers by name ([providers.md](providers.md)).
- **Clients change settings through the daemon**, which writes the file. Editing files by hand works too.

## Open

- The full list of settings at each level.
