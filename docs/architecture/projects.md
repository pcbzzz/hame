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
   └─ Session  (the manager on x86-box)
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
- **Running hame in a folder that is neither a project nor inside one** asks once whether to trust it; yes adds it as a standalone project. From there it can be moved into a workspace, or its parent folder made a workspace. The question stays because trusting a folder sends its instructions files and config to the model, and a freshly cloned repo is where that matters.
- **Each node has a default workspace,** where projects synced from other nodes land (`~/Projects` on one machine, `~/Developer` on another). With one workspace it's that one.

## Workspace sessions

**Decided:** a session started at a workspace's root coordinates the projects in it: it reads their files and talks to their sessions, and never changes anything itself.

- **Always in read-only mode,** and it can't be switched: it reads anywhere in the workspace and runs read-only commands (`ls`, `git log`, `grep`), and anything else is refused without asking ([tools.md](tools.md#modes)). A command that writes can't get through, since every part of it is checked.
- **Work happens by message.** It asks a project's session (on this node or another) to do something; that session runs it under its own permission mode, so whatever the workspace session read can't reach a tool without the receiving session's checks.
- **Its ledger** lists the workspace's projects, the nodes that have each, and their sessions with what each is doing ([messaging.md](messaging.md#the-ledger)).
- **Untrusted subfolders are only read,** never trusted: their instructions files and config aren't loaded.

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

### Project identity

**Decided:** a project gets an id when it's added, and copies hame makes keep it.

- **The id is the identity.** Locally the daemon still keys a project by its path (D78); across nodes, copies with the same id are the same project, whatever their folders are called.
- **The name is what you call it:** the folder's name when added. Agents and people say "hame"; the daemon resolves the id. A name that two projects share is asked about rather than guessed.
- **Copies made by hame keep the id,** so "copy it to the Windows PC" makes a copy both nodes know as the same project from the start.
- **Copies made outside hame** (the same repo cloned from GitHub on two nodes): when their first commits match, hame offers to link them under one id; otherwise they stay separate projects.

### Project registry

Replicated across your nodes through gossip ([networking.md](networking.md)):

```
project: hame  (id 01J…)
  macbook:  ~/Projects/hame   (source of truth)
  x86-box:  ~/work/hame       last synced from macbook at commit abc123, 2 min ago
```

- Agents use the project name; the daemon resolves the path on each node.
- The registry is part of each session's per-turn ledger ([messaging.md](messaging.md)), so "where is that project?" is answered in context, not from memory.

### Getting a project onto another node

**Decided:** git repos sync the git way, with your own node acting as the remote. Folders that aren't repos fall back to file sync.

**Git repos:**

- **Your node is the git remote.** hame ships a git remote helper (`git-remote-hame`), so to git another of your nodes looks like any remote (`hame://macbook/hame`). git does the work (packfiles, deltas, only what's missing); iroh carries the bytes. Each copy has your other nodes that hold the project as remotes named after them, so work committed on `windows` shows up as `windows/main` after a `git fetch windows`.
- **The target needs no access to the git host:** no SSH key, no token, no route to GitHub. That's how a box on a private network gets a project.
- **Unpushed commits and local branches come along,** which a clone from GitHub wouldn't give you.
- **Uncommitted changes** (modified tracked files and new untracked ones) go across as a patch on top, so the copy matches the working tree, not just the last commit.
- **The copy's `origin`** points at the same remote as the source's, so a node that has its own git-host access can also pull directly.

**The sync rule, the same in both directions:** syncing from A to B makes B's copy match A's: the same branch, commit and uncommitted changes. It refuses if B has changed since hame last wrote it (new commits or edits), and says so; nothing is lost. hame records what it wrote each time, so it can tell your changes from its own.

- **The usual loop just works:** edit on the Mac, sync, test on Windows, edit again, sync again. A fix made on Windows comes back the same way, as long as the Mac hasn't changed meanwhile.
- **When both sides have changed,** git settles it as between people: commit on one side, fetch, merge.
- **Folders that aren't repos** follow the same rule, by file hashes.

**When it runs:** only when asked, never continuously, so a test never runs against a half-made edit and two copies don't change at once. The agent calls the `Sync` tool (`{project, to}`), a person can sync from a client, and a message to a session on another node can carry a sync, so the code and the request arrive together ([messaging.md](messaging.md#message-contents)).

**Permissions:** sending your project to your own node doesn't ask, since the rule above can't destroy anything. The receiving node applies its own policy: a production box can require approval for every sync that arrives.

**What comes with a copy besides its files:** the project's id, its personal `.hame/config.local.toml` (yours, no secrets, usually gitignored), and the "always allow" grants made for it, which are keyed by its id. Workspace config and workspace grants stay on their node.

**Ignored files** (`node_modules`, `target/`, `.env`, …) **are never copied by default.** A project can list ignored files it wants copied, `.env`-style secrets included, approved once when you trust the copy. They travel over iroh's encrypted connection and are written readable only by you on the other node.

**Where a copy lands:** in the target node's default workspace, under the project's name (`~/Developer/hame`), unless asked for elsewhere. Syncing to a node that already has the project updates that copy. If the folder exists and is a different project, the sync refuses and says so; it never overwrites.

**Folders that aren't repos** sync with content-addressed file transfer over iroh-blobs (only what changed is sent, interrupted transfers resume), respecting an ignore file.

**Trust travels with the copy:** a project synced from one of your own nodes arrives trusted ([config.md](config.md)).

### How a sync works

**Decided (D102):**

- **`git-remote-hame` is the hame binary** under a second name (built: the daemon links it into its data folder's `bin` on every start), so nothing else installs and Windows gets it the same way. git runs it for `hame://<node>/<project>` remotes, where the node is a name or key and the project a name or id. git commands hame runs find it through `PATH`; your own shell needs hame's folder on `PATH` too.
- **The helper uses git's `connect` capability (built):** it asks its daemon's tunnel socket for a git stream to the node, naming the git service and the project (and `GIT_PROTOCOL`, so protocol v2 works). The daemon dials the node on `hame/git/1`, as itself; the node checks the device is listed, finds the project by id or name, and pipes the stream to `git upload-pack` in its folder. Only fetching: nothing pushes into another node's repo.
- **Uncommitted changes travel as a commit (built):** the source writes its working tree (tracked changes and new untracked files, ignores respected) into a commit through a temporary index, under `refs/hame/worktree`, without touching your index, stash or files. It comes across with an ordinary fetch.
- **The target does the sync (built):** "sync hame to windows" asks the Windows node to fetch from the source. It first compares its own working tree, written the same way, and its HEAD with what hame recorded on its last write; if either moved, it refuses. It also refuses when the source is on another branch than the copy and the copy's branch of that name holds commits the source's doesn't: only a fast-forward moves it. Otherwise it checks out the source's branch at its commit, puts the source's working tree in place, and records both.
- **The first copy (built)** clones into the default workspace under the project's name and adds the project with the source's id. Until a node can name its default workspace, it's the first one in its config; with none, the sync refuses.
- **Started by** `project.send` from a local client or the agent's `Sync` tool (`{project, to}`); the source then calls `project.receive` on the target over the control service, which only your other nodes may call. A copy takes its own node's line endings, as `git clone` there would (CRLF under Git for Windows' default `core.autocrlf`); the trees git records, and so the changed-since check, are the same either way. git commands hame runs write as `hame` (commits under its refs, reflog entries), which also keeps git from guessing an identity from the host name.

### Pushing to the git host

**Decided:** the session on the node that has git-host access does the pushing. Work done on other nodes comes back to it by fetching over iroh, and it pushes from there. No keys are copied to other nodes and no SSH agent is forwarded by default.

### Typical flow for "test this on x86"

1. The session on macbook messages a session in that project on x86-box, "run the test suite and report failures", with a sync of the project attached (commits, branch, uncommitted changes).
2. That session runs the tests locally and replies in the thread.
3. If it fixed something, it syncs back to macbook, or commits and macbook fetches `x86-box/<branch>`. The macbook session, having push access, pushes.

The destination folder comes from the project registry, not the agent: syncing twice changes nothing and always lands in the same place.

## Open

- **Single files** outside any project: a scratch area per node, or always send them as message attachments?
- **Nested projects:** only direct subfolders of a workspace count as projects, or deeper folders too (e.g. `~/Projects/clients/acme`)?
- **Git-host access on other nodes** when a session there genuinely needs it: SSH agent forwarding over iroh (with per-use confirmation), or per-node credentials.
