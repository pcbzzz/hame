# Workspaces, projects and sessions

## The model

**Decided:**

```
Workspace  ~/Projects              settings: credential pool, default model,
│                                  permission rules, instructions
└─ Project  ~/Projects/ai-harness  a folder; can be synced to other nodes;
   │                               settings override the workspace's
   ├─ Session  "event log design"
   ├─ Session  "fix socket lock"
   └─ Session  (a worker on x86-box)
```

| | Workspace | Project | Session |
|---|---|---|---|
| What it is | A root folder holding projects, e.g. `~/Projects` | A folder inside a workspace | One conversation with an agent |
| Lasts | Until removed from config | As long as the folder exists | Until archived |
| How many | A few per user | Many per workspace | Many per project, over time and at once |
| Holds | Default settings for everything inside | Files, setting overrides, instructions, sync locations | History, model, reasoning level, open threads |

- **Projects need no setup.** By default, a project is a direct subfolder of a workspace (whether deeper folders can be projects is Open). Make `~/Projects/new-thing`, start a session there, and the daemon sees a new project.
- **A session's working directory** is its project folder or a subfolder of it.
- **Not everyone organizes like this, and that's fine:**
  - A workspace can be any folder, including a single repo. Then that folder is both the workspace and its only project.
  - A session started in a folder outside any workspace uses global defaults and belongs to no project.

## Settings cascade

**Decided:** global → workspace → project → session. Each level can override the one above.

Examples: `~/Projects` uses one credential pool and default model, a `~/Work` workspace uses a work API key, one project pins a different model, and one session raises its reasoning level.

Settings files, trust and live reload are covered in [config.md](config.md).

## Projects across nodes

A project can exist on several of your nodes. The daemon tracks where, so agents refer to projects by name instead of remembering paths. Agents are bad at remembering where things are; they re-download files, copy a project to a new location instead of the existing one, or look in the wrong place.

### Project registry

Replicated across your nodes through gossip ([networking.md](networking.md)):

```
project: ai-harness
  macbook:  ~/Projects/ai-harness   (source of truth)
  x86-box:  ~/work/ai-harness       last synced from macbook at commit abc123, 2 min ago
```

- Agents use the project name; the daemon resolves the path on each node.
- The registry is part of each session's per-turn ledger ([messaging.md](messaging.md)), so "where is that project?" is answered in context, not from memory.

### Sync

```jsonc
sync { "project": "ai-harness", "to": "x86-box" }
```

- Built on iroh-blobs: content-addressed, so a sync only sends what changed, and interrupted transfers resume.
- **The destination comes from the registry, not the agent.** Syncing twice changes nothing and always lands in the same place. The first sync to a node picks a location (inside a workspace on that node, or a per-node default) and registers it.
- Moving files between your own nodes is data, not execution, so `sync` is a plain tool rather than a message to another session. The receiving node's policy decides which paths may be written by syncs from other nodes.

Typical flow for "test this on x86":

1. The session on macbook calls `sync { project: "ai-harness", to: "x86-box" }`.
2. It sends a message to a session in that project on x86-box: "run the test suite and report failures."
3. That session runs the tests locally and replies in the thread.

## Open

- **Sync direction and conflicts.** One source of truth per project (lean), or two-way sync? What happens when a session on another node changes files on its copy: sync back, or report a diff?
- **What's excluded:** `.gitignore` rules by default? Build outputs like `target/` are large and architecture-specific, so they should never sync.
- **Git-aware sync:** sync by commit plus working-tree diff instead of raw files?
- **Single files** outside any project: a scratch area per node, or always send them as message attachments?
- **Nested projects:** only direct subfolders of a workspace count as projects, or deeper folders too (e.g. `~/Projects/clients/acme`)?
