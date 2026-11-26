# Config

## Files

**Decided:** the same TOML format at every level of the settings cascade ([projects.md](projects.md)), each overriding the one above.

| Level | File | Shared? |
|---|---|---|
| Global | `~/.config/harness/config.toml` | Your machine only |
| Workspace | `<workspace>/.harness/config.toml`, e.g. `~/Projects/.harness/config.toml` | Can be committed if the workspace is a repo |
| Project | `<project>/.harness/config.toml` | Committed: shared with anyone who clones the repo |
| Project, personal | `<project>/.harness/config.local.toml` | Not committed; your own overrides |
| Session | The daemon's database | Lives with the session |

This follows Claude Code (user settings, a committed project file and a personal local file) and Codex (a user `config.toml` plus a project file).

- **TOML:** easy to read and edit by hand, the Rust convention, and what Codex uses. When the daemon writes a change it uses `toml_edit`, which keeps comments and formatting.
- A **workspace** is a folder registered in the global config; its settings file sits at its root.
- **Overrides:** `HARNESS_HOME` moves every folder ([development.md](../development.md)); command-line flags override settings for one run.

## Registering workspaces

A list in the global config:

```toml
[[workspace]]
path = "~/Projects"
```

Added with `harness workspace add <path>`, from the TUI, or later from the app.

## Trust

A cloned repo can contain a `.harness/config.toml`. Without a guard, a malicious repo could ship an allow-everything rule and run commands as soon as a session starts there.

**Decided:**

- **The first time the daemon sees a workspace or project config file, it asks whether to trust it**, showing what the file would change. (Codex only loads project config for trusted projects; Claude Code asks for trust when opening a folder.)
- **Untrusted files can only make things stricter.** Deny rules and instructions apply; allow rules, auto mode and anything else that widens permissions are ignored.
- **Trust is remembered per folder and file content.** If a trusted file later changes in a way that widens permissions, the daemon asks again.

Trust decisions are stored in the daemon, never in the repo.

## Other rules

- **No secrets in config files.** Credentials live in the OS keychain (or the daemon's encrypted store), and config refers to them by name ([credentials.md](credentials.md)).
- **Live reload.** The daemon watches config files. Changes apply from the next turn; where the model needs to know (e.g. a permission mode change), it gets a context update ([context.md](context.md)). An invalid file keeps the last good config and shows the error in clients.
- **Clients change settings through the daemon**, which writes the file. Editing files by hand works too.

## Open

- The full list of settings at each level.
- Whether the global config syncs between your nodes (phase 5), the way credentials can.
