# Workspaces, projects and sessions

## The model

**Decided:**

```
Workspace  ~/Projects              settings: default model, fallback,
│                                  permission rules, instructions
└─ Project  ~/Projects/hame  a folder; can be synced to other nodes;
   │                               settings override the workspace's
   ├─ Session  "event log design"
   ├─ Session  "fix socket lock"
   └─ Session  (a worker on x86-box)
```

| | Workspace | Project | Session |
|---|---|---|---|
| What it is | A root folder holding projects, e.g. `~/Projects` | A folder you've added (trusted), inside a workspace or on its own | One conversation with an agent |
| Lasts | Until removed from config | As long as the folder exists | Until archived |
| How many | A few per user | Many per workspace | Many per project, over time and at once |
| Holds | Default settings for everything inside | Files, setting overrides, instructions, sync locations | History, model, reasoning level, open threads |

- **Adding a project is trusting it** ([config.md](config.md)). Nothing in a folder is read until it's added, and sessions only run in added projects. Inside a workspace, a project is a direct subfolder by default (whether deeper folders can be projects is Open).
- **Every session belongs to a project.** Its working directory is the project folder or a subfolder of it.
- **Workspaces group projects and supply defaults;** they don't trust what's in them. A folder outside any workspace can be added as a standalone project, and a single-repo workspace can add its own root as its only project.

## Settings cascade

**Decided:** global → workspace → project → session. Each level can override the one above, except that only your global config and your own approvals can grant permissions ([config.md](config.md)).

Examples: `~/Projects` uses one default model and fallback list, a `~/Work` workspace uses models from a work provider (`anthropic-work/…`), one project pins a different model, and one session raises its reasoning level.

Settings files, trust and live reload are covered in [config.md](config.md).

## Moving a project

**Decided:** hame keys sessions, trust and grants by a project's path, so a project is moved through hame rather than detected after the fact (D78).

- **Moving through hame:** the TUI (later the app) asks the daemon to move the project to a new folder. The daemon moves the folder, then rewrites everything keyed by the old path in one transaction: each session's working directory (appended to its log as a `session.moved` event), the project's trust entry and its grants.
- **A folder moved outside hame:** resuming a session whose working directory no longer exists asks where the folder went. The answer goes through the same rewrite, without moving anything.

## Projects across nodes

A project can exist on several of your nodes. The daemon tracks where, so agents refer to projects by name instead of remembering paths. Agents are bad at remembering where things are; they re-download files, copy a project to a new location instead of the existing one, or look in the wrong place.

### Project registry

Replicated across your nodes through gossip ([networking.md](networking.md)):

```
project: hame
  macbook:  ~/Projects/hame   (source of truth)
  x86-box:  ~/work/hame       last synced from macbook at commit abc123, 2 min ago
```

- Agents use the project name; the daemon resolves the path on each node.
- The registry is part of each session's per-turn ledger ([messaging.md](messaging.md)), so "where is that project?" is answered in context, not from memory.

### Getting a project onto another node

**Decided:** git repos sync the git way, with your own node acting as the remote. Folders that aren't repos fall back to file sync.

**Git repos:**

- **Your node is the git remote.** hame ships a git remote helper (`git-remote-hame`), so to git another of your nodes looks like any remote (`hame://macbook/hame`). git does the work (packfiles, deltas, only what's missing); iroh carries the bytes.
- **The target needs no access to the git host:** no SSH key, no token, no route to GitHub. That's how a box on a private network gets a project.
- **Unpushed commits and local branches come along,** which a clone from GitHub wouldn't give you.
- **Uncommitted changes** (modified tracked files and new untracked ones) go across as a patch on top, so the copy matches the working tree, not just the last commit.
- **The copy's `origin`** points at the same remote as the source's, so a node that has its own git-host access can also pull directly.
- **Ongoing sync is ordinary git.** Each copy is a normal working tree; a session on another node commits to a branch, and the source fetches that branch back over iroh. git handles direction and conflicts, as it does between people.

**Ignored files** (`node_modules`, `target/`, `.env`, …) **are never copied by default.** A project can list ignored files it wants copied, `.env`-style secrets included, approved once when you trust the copy. They travel over iroh's encrypted connection and are written readable only by you on the other node.

**Folders that aren't repos** sync with content-addressed file transfer over iroh-blobs (only what changed is sent, interrupted transfers resume), respecting an ignore file.

**Trust travels with the copy:** a project synced from one of your own nodes arrives trusted ([config.md](config.md)).

### Pushing to the git host

**Decided:** the session on the node that has git-host access does the pushing. Work done on other nodes comes back to it by fetching over iroh, and it pushes from there. No keys are copied to other nodes and no SSH agent is forwarded by default.

### Typical flow for "test this on x86"

1. The session on macbook syncs the project to x86-box (commits, branch, uncommitted changes).
2. It sends a message to a session in that project on x86-box: "run the test suite and report failures."
3. That session runs the tests locally and replies in the thread. If it fixes something, it commits to a branch; the macbook session fetches the branch and, having push access, pushes it.

The destination folder comes from the project registry, not the agent: syncing twice changes nothing and always lands in the same place.

## Open

- **Single files** outside any project: a scratch area per node, or always send them as message attachments?
- **Nested projects:** only direct subfolders of a workspace count as projects, or deeper folders too (e.g. `~/Projects/clients/acme`)?
- **Git-host access on other nodes** when a session there genuinely needs it: SSH agent forwarding over iroh (with per-use confirmation), or per-node credentials.
