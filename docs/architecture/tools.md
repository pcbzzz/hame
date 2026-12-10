# Tools and permissions

## Tool set

**Decided:** Claude Code's tools are the baseline (D32). Phase 1 builds the ones that only need the local machine:

| Tool | Notes |
|---|---|
| **Bash** | Run a command, in the foreground or the background (below). Present where bash or zsh is found; on Windows that means Git Bash |
| **PowerShell** | The same for PowerShell commands, on Windows only (below) |
| **TaskStop** | Stop a background command, from either tool |
| **Read** | Files with line ranges; images and PDFs become content blocks |
| **Write** | Create or overwrite a file |
| **Edit** | Exact string replacement (below) |
| **Glob**, **Grep** | Built on ripgrep's crates (`ignore`, `grep-searcher`, `grep-regex`): fast, no `rg` binary needed |
| **TaskCreate**, **TaskGet**, **TaskUpdate**, **TaskList** | The agent's own task list for the session, shown in clients |
| **AskUserQuestion** | Questions with options, answerable from any client |
| **ToolSearch** | Loads deferred tools (below) |

**Decided (D75):** names, input schemas, limits and result shapes follow Claude Code's current tools (checked against its 2.1.331 binary), since models are trained on them. Descriptions and messages are our own wording. The details below are what we match.

Later: web fetch and search (phase 4), subagents (child sessions of a manager, phase 2), skills, LSP, notebook editing, plan mode.

Commands (Bash and PowerShell) run under the process supervisor, which outlives the daemon; built-in file tools run inside the daemon ([daemon.md](daemon.md), D29).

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

**Built:**

- **What's deferred:** the four task tools and TaskStop. Each declares a search hint, and TaskCreate and TaskStop declare a "when to use" line.
- **What's sent:** every request sends every definition, with deferred ones flagged. ToolSearch searches only deferred tools and answers with tool references, or "No matching deferred tools found".
- **The list the model sees:** the deferred tools' names are a section of the context state ([context.md](context.md)).
- **Ranking:** only built-in tools exist, so only the built-in rows of the table above apply. The MCP rows and the `mcp__` query arrive with MCP.
- **Not built yet:** every Anthropic model gets deferred tools. The retry without them, for endpoints that reject them, isn't built.
- **Live check:** `live_a_tool_reference_loads_a_deferred_tool` in `hame-llm` checks against the real API that a tool reference makes a deferred tool callable.

### Keeping the prompt cache

- **The tools sent with a session's first request stay as they are.** Tools that appear later (an MCP server connecting) are added with a mid-conversation system message, and tools that go away are removed the same way (Anthropic's `tool_addition` and `tool_removal` blocks); neither touches the cached prefix. If an endpoint rejects those blocks, late tools are instead declared as deferred definitions and loaded by reference, for the rest of that session.
- **After compaction** the model searches again for tools it needs, since the results that loaded them were summarized away.

### How it reaches the model

The `llm` crate ([models.md](models.md)) gives a tool definition a `deferred` flag, lets a tool result hold **tool references**, and lets a mid-conversation system message add or remove tools.

- **Anthropic:** every definition goes in `tools`, deferred ones with `defer_loading`; ToolSearch's result is `tool_reference` blocks, which the API expands into full definitions after the cached prefix. Tools added or removed mid-session are `tool_addition` (with the full definition) and `tool_removal` blocks in a system message, under the `inline-tools-2026-09-15` beta. At least one tool must be loaded upfront, which ToolSearch itself guarantees.
- **OpenAI (phase 4):** the Responses API's client-executed `tool_search`, which Codex uses.
- **Models and endpoints without support** get every tool upfront and no ToolSearch. A gateway that rejects deferred tools gets one retry without them, and the rest of that session loads everything upfront.

### Code mode (later)

pi and opencode default to a different approach for MCP tools, "code mode": tools are functions inside a script runtime, and the model writes a short script that finds and calls them, so only the script's output reaches the context. It can be added later as a per-server choice alongside deferral. If it is, the runtime is Luau, the same embedding plugins use ([plugins.md](plugins.md)).

### Read, Write, Edit

**Decided:**

- **Paths are absolute.**
- **Read** takes `file_path`, `offset` (a 1-based line; 0 and 1 both mean the start) and `limit`, and `pages` for PDFs (`"1-5"`, at most 20 per call, required above 10 pages). PDFs are covered below. Lines come back numbered, `cat -n` style (number, tab, line). A read without `limit` is capped at 256 KB and 25,000 tokens; past that it fails with a message saying to use `offset` and `limit`. Images (PNG, JPEG, GIF, WebP) become image blocks, scaled to at most 2000×2000. An empty file, an offset past the end and a missing file each get a short explanation; a directory is refused.
- **Write** takes `file_path` and `content`; **Edit** takes `file_path`, `old_string`, `new_string` and `replace_all` (default false). `old_string` must match exactly once unless `replace_all` is set; the errors say how many matches there were and what to do. An empty `old_string` on a missing file creates it.
- **Read before writing.** Writing or editing an existing file requires that this session read it (Write requires a full read, without `offset` or `limit`). The daemon records each file's size and content hash when the session reads it. If the file changed since (the user edited it, a formatter ran, another session wrote it), the write is refused and the agent must read it again. An edit whose `old_string` still matches exactly once goes through, with a note that the file has other changes. Agents never overwrite changes they haven't seen.
- After a successful write or edit, the session's recorded state is updated, so the agent doesn't need to read the file back.

### PDFs

**Decided:** Read returns a PDF as a **document block**, the file itself (just the requested `pages`, cut out with the pure-Rust `lopdf`), and each provider's handling decides what the model gets:

1. **Native**, for providers that read PDFs themselves (Anthropic turns each page into an image and extracts its text, so the model sees both; OpenAI also accepts PDFs).
2. **Page images**, rendered by the daemon, for models that take images but not PDFs.
3. **Extracted text**, for models that take neither.

The conversion happens when a request is built for a model, from what the model catalog says it supports, so the stored history keeps the PDF and switching models later still works. Page images count against the model's limit on images per request. PDFs are converted in conversation order, and once the images so far would go over the limit, later ones come as text; a PDF's form never changes after it was first sent, so history stays append-only and the prompt cache stays valid.

### Glob and Grep

**Decided:**

- **Glob** takes `pattern` and an optional `path`. Results are paths sorted by modification time, at most 100, with a note when more matched. Hidden and ignored files are included, as in Claude Code.
- **Grep** takes `pattern`, `path`, `glob`, `type`, `output_mode` (`files_with_matches` by default, `content` or `count`), `-i`, `-n` (default on for content), `-o`, `-A`/`-B`/`-C`/`context`, `multiline`, `head_limit` (default 250, 0 for no limit) and `offset`. Hidden files are searched, version-control folders skipped, lines cut at 500 characters. Files with matches are listed newest first.

### Bash

**Decided:** the same tool shape as Claude Code's Bash tool, since models are trained on it:

| Parameter | Meaning |
|---|---|
| `command` | The shell command, as a string |
| `description` | A short plain-language summary of what it does. Also shown in permission prompts, which helps on a phone |
| `timeout` | Optional, in milliseconds: default 2 minutes, at most 10 |
| `run_in_background` | Run detached; the result gives its id and the file its output goes to |

- **The working directory carries over, like Claude Code.** If a command succeeds and ends inside the session's working directory, the next command starts where it left off. If it fails, or ends outside it, the next command starts back in the working directory. The daemon captures the final directory after each command; a folder deleted since starts over in the working directory too.
- **Shell state doesn't carry over.** Environment variables, aliases and functions set in one call are gone in the next, as in Claude Code.
- **Output** is stdout and stderr interleaved (one file, D64), cut at 30,000 characters with a note of how many lines were left out; the full output stays in its file and the note gives the path.
- **A foreground command that hits its timeout moves to the background** instead of being killed, and the agent is told its id and output file.
- **The command's id is the tool call's id**, which is unique and lets a restarted daemon find the command again.

**Which shell (decided)**, like Claude Code:

- **bash or zsh, never anything else.** Permission checks parse only those two, and models write bash. Your `$SHELL` is used if it's bash or zsh; otherwise zsh, then bash, from `PATH` or the usual folders (`/bin`, `/usr/bin`, `/usr/local/bin`, `/opt/homebrew/bin`). With neither found, there's no Bash tool, and the daemon logs why when it starts.
- **On Windows, Git Bash:** the path in your global config (`[shell] git_bash`, for installs elsewhere such as scoop's), else `C:\Program Files\Git\bin\bash.exe` (or its `(x86)` twin), else the `bash.exe` beside the `git.exe` on `PATH` (`..\..\bin\bash.exe`). Without it there's no Bash tool, only PowerShell.
- **The daemon looks once, when it starts.** It keeps the environment it started with, so after installing Git Bash or changing `PATH`, restart it (`hame daemon restart`, from a new terminal so the client passes the new environment on); running turns carry on and new sessions get the new tool set.

**How a command runs (decided):**

- **A shell snapshot, taken once per session**, like Codex and Claude Code. On a session's first Bash call the daemon runs your shell as a login shell (`-l`, not interactive) with a script that sources your rc file (`.zshrc`, `.bashrc`) and prints your shell options, functions, aliases and whole exported environment. It runs with stdin from `/dev/null`, in a session of its own with no terminal, under a 10-second timeout; the result is checked by sourcing it once, then kept in the daemon's state folder, where agents can't change it. An interactive startup with oh-my-zsh measured 891 ms here and a login shell without the rc file 30 ms, against 6 ms for a plain shell; paying that on every command is what the snapshot avoids, and it runs profile side effects (an ssh-agent, say) once.
- **If your profile fails or hangs,** commands run without a snapshot, in the daemon's environment, and the result says so.
- **Each command** runs under the supervisor as a plain shell (neither login nor interactive) running a wrapper script: source the snapshot, `cd` into the session's current folder, `eval` the command, write the folder it ended in (`pwd -P`, or `pwd -W` in Git Bash for the Windows path) to a file beside the snapshot, and exit with the command's status. The wrapper and the snapshot's scripts are fixed files in the daemon's state folder; the command, its folder and the snapshot's path reach them in environment variables, unset before the command runs, so nothing is quoted into a command line, which Windows and Git Bash parse by different rules. zsh still reads `.zshenv`, as in Codex and Claude Code.
- **The snapshot's `PATH` is the one permission checks use** to find programs, so a check sees the program the command will run.
- **The current folder is a session event**, recorded when a command leaves it somewhere new, so it survives restarts and replays from the log.
- **Interrupting** a turn during a foreground command stops everything it started: on Unix its process group gets SIGTERM, then SIGKILL if it's still running 5 seconds later; on Windows its Job Object is terminated. The result says it was interrupted and includes the output so far.
- **A restart doesn't wait for a foreground command.** The new daemon sees the call has no result, finds the command by its id and waits on it again, with its timeout still counted from when it started. It never asks permission again and never runs the command twice. A shutdown or crash ends the turn as interrupted and stops its foreground commands; background commands keep running.

### PowerShell

**Decided:** like Claude Code's PowerShell tool, on Windows only, next to Bash when Git Bash is there and alone when it isn't.

- **The same inputs and behavior as Bash:** foreground or background, the timeout that moves a command to the background, output in a file, exit notices, TaskStop, interrupts, and restarts that wait on a running command again. Its exact schema and texts are checked against Claude Code's when it's built (D75).
- **Which PowerShell:** PowerShell 7 if installed (including the preview), else Windows PowerShell 5.1, which every Windows has. Only their standard install paths are used, never `PATH`, so a folder early on `PATH` can't stand in for it. Found once when the daemon starts, like Git Bash.
- **Each command** runs as `-NoProfile -NonInteractive -ExecutionPolicy Bypass -File` with a fixed wrapper script, in the daemon's environment: no profile and no snapshot. As with Bash, the command and its folder reach the wrapper in environment variables, unset before it runs. The wrapper sets the current folder, runs the command, records the folder it ended in, and exits with a program's own exit code, else 1 if any cmdlet reported an error, so the folder carries over as with Bash.

### Background commands

**Decided**, like Claude Code today (its separate output-reading tools are retired):

- A background command's output goes to a file in the session's temp folder (below); the agent reads it with Read or `tail` when it wants.
- **When it exits, the agent is told**: a notice with its id, exit status and output file is delivered at the next safe point of a running turn, like a steer. If the session is idle, the notice starts a turn, the way a sent message does. Notices are their own kind of inbox item, so every client sees them; unlike messages they can't be edited or switched to queue.
- **TaskStop** takes `task_id` and stops everything the command started (its process group, or its Job Object on Windows).
- Commands run under the process supervisor, so they survive daemon restarts; a notice for one that exited while the daemon was down is delivered when it comes back.

### Task list

**Decided:** Claude Code's current task tools. **TaskCreate** (`subject`, `description`, optional `activeForm`), **TaskUpdate** (`taskId`, and any of `subject`, `description`, `activeForm`, `status`: pending, in progress, completed or deleted, `addBlocks`, `addBlockedBy`), **TaskGet** (`taskId`) and **TaskList**. Tasks are session events, so every client shows the same list. All four are deferred.

**Built:**

- Tasks are numbered 1, 2, 3, ... per session, and a deleted task's number isn't reused.
- Every change records a `task.changed` event carrying the whole task, or `task.deleted`. A link changes both tasks: `addBlocks: ["3"]` on task 1 records task 1 blocking 3 and task 3 blocked by 1. Deleting a task removes it from every other task's links.
- The store keeps the current list in a table projected from those events, like the inbox. `session.tasks` returns it, so a client doesn't replay the history to show the list.
- Each call reads the list and records its change in one transaction, so calls running in parallel see each other's changes and never take the same number.
- They never ask for permission, and they work in read-only mode: they touch nothing but the list.
- Results follow Claude Code's: `Task #1 created successfully: <subject>`, `Updated task #1 status, blocks`, TaskList's `#1 [in_progress] <subject> [blocked by #2]` (open blockers only) and `No tasks found`.

### AskUserQuestion

**Decided:** 1 to 4 questions, each with a `question`, a `header` (at most 12 characters), 2 to 4 `options` (a short `label`, a `description`, an optional `preview`) and `multiSelect`. Clients add an "Other" free-text choice. The question and its answer are session events; the session waits (state "waiting for answer") until a client answers, and the first answer wins.

**Built:**

- **Events:** the runner records `question.asked` (the questions) and waits. A client replies with `question.answer`: one answer per question, in order (a label, several labels joined with ", ", or the person's own text), or a decline. The reply is recorded as `question.answered`.
- **Result:** the call then runs with the answers added to its input. Its result follows Claude Code's: `User has answered your questions: "Q"="A". You can now continue with the user's answers in mind.`
- **Declining:** like declining a permission without a message, it stops the batch and the agent waits.
- **Always asks:** a question asks in every mode, Allow all included, and works in read-only mode. Only a deny rule naming the tool stops it.
- **Invalid input:** questions that break the limits (1 to 4 questions, headers of at most 12 characters, 2 to 4 options, no repeats) get an error result without asking anyone.
- **Restarts:** waiting, interrupts and restarts work as they do for permission prompts. A question open at a restart is waited on again under the same id, and an answered one isn't asked again.

### Large results

**Decided:** a tool result over its tool's limit (Bash 30,000 characters, Grep 20,000, others 50,000; Read never, it has its own caps) is saved to a file, and the agent gets the first 2 KB with the file's path and size, to read in pieces. A giant test log can't flood the context.

### Session folders

**Decided**, like Claude Code, nothing inside the project:

| What | Where |
|---|---|
| Background command output | `$TMPDIR/hame-<uid>/<session>/tasks/` |
| Scratchpad: the agent's temporary files | `$TMPDIR/hame-<uid>/<session>/scratchpad/` |
| Large tool results | the daemon's data folder, per session, so they stay readable when a session is resumed |

The context tells the agent its scratchpad's path; writing there never asks. The agent can read all three despite the built-in protections below.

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
| **Ask** (default) | Writes and commands ask a human; reads inside the project and read-only commands run |
| **Accept edits** | Also file edits inside the project, and `mkdir`, `touch`, `rm`, `rmdir`, `mv`, `cp` and `sed` on paths inside it (in PowerShell `New-Item`, `Remove-Item`, `Move-Item`, `Copy-Item`, `Rename-Item` and `Set-Content`); other commands ask |
| **Auto** | A reviewer model runs or blocks it; a person is asked only after repeated blocks (below) |
| **Read-only** | Only reading tools run; everything else is blocked |
| **Allow all** | Runs, except what deny rules block |

Reads and writes outside the project ask by default in every mode except Allow all.

### Rules

- Each rule is allow, ask or deny, with a tool and a pattern: `Bash(cargo test *)`, `Edit(src/**)`, `Read(~/.ssh/**)`. **The syntax and matching follow Claude Code's (D76):**
  - A bare tool name matches every call of that tool; a bare-name deny removes the tool from the model's view entirely.
  - **Bash:** `*` matches any text; without one the rule is an exact match. A trailing ` *` also matches the bare command (`ls *` matches `ls` and `ls -la`, not `lsof`); `:*` at the end means the same.
  - **Read and Edit** paths use gitignore syntax: `//path` is absolute, `~/path` is under home, `/path` is relative to the config file's root (the project for project config, the config folder for global config), `path` is relative to the working directory. `Edit` covers Write and Edit; a `Read` deny also blocks writing there.
  - **MCP:** `mcp__server__tool` for one tool, `mcp__server` for a whole server.
- **Deny and ask rules** can come from any level: global, workspace, project and session config ([config.md](config.md)).
- **Allow rules** (and a looser mode) come only from your global config and from approvals you make: choosing "always allow" on a prompt asks for the scope (this session, this project or this workspace) and the grant is stored in the daemon, never in a repo file. Repo files can't grant permissions.
- **Deny always wins**, at any level.

**Shell commands are matched by their parts**, as in Claude Code:

- **Bash commands are parsed with their shell's tree-sitter grammar**: `tree-sitter-bash` for bash (Git Bash included), `tree-sitter-zsh` for zsh (it understands zsh's glob qualifiers and expansion flags, which can run code). Unquoted characters some shell expands specially (globs, `~`, `=`, `^`, `#`) keep a word from matching allow rules whatever the grammar.
- `&&`, `||`, `;`, `|`, `&` and newlines separate parts; **every part must be allowed** (by a rule or as read-only, below) for the command to run without asking, and a deny or ask rule matching **any** part applies, including parts nested in `$(...)`, subshells and loops.
- A command that can't be parsed, or contains something that can't be checked before it runs, always asks; so do commands over 10,000 characters.
- Harmless environment variables in front (`RUST_LOG=debug cargo test`) and wrappers (`timeout`, `time`, `nice`, `nohup`, `stdbuf`, `command`, `env`, `exec`, `caffeinate`, `ionice`, `setsid`, ...) are looked past when matching allow rules, with their options read the way the real tool reads them; any other variable, including one `env` sets, stops allow rules from matching. A wrapper named by path counts only when the path is in a folder on the shell's `PATH` (relative entries left out), the same trust a bare name gets: `/usr/bin/nice` is `nice`, while `/tmp/nice` is just some program whose arguments aren't read. `sudo`, `doas` and `pkexec` are read through and their command is marked as running with raised privileges: deny and ask rules see it, allow rules never approve it. A wrapper spelling that can't be read (an unknown option, or one that changes the working folder like `env -C`) keeps the command from matching allow rules. Launchers that run another command in a way a prefix can't vouch for (`watch`, `xargs`, `parallel`, `su`, `chroot`, `at`, `coproc`, `strace`, `flock`, `screen`, `tmux`, `find -exec`, ...) never match an allow rule.
- Deny and ask rules also see past paths and zsh's `zf_` builtins (`/bin/rm` and `zf_rm` are `rm`), decode `$'...'` quoting, check every tail of a launcher's or unreadable wrapper's words (`xargs rm -rf x` matches `rm -rf *`), and see the commands in scripts given as strings: `sh -c`, `su -c`, `eval`, `trap`, `watch`, `ssh host '...'`, `flock -c` and `script -c`, a here-document fed to a shell, an `alias`'s value, and the commands `find -exec` runs.
- Words after a redirect belong to the command, as the shell reads them: `rm > /dev/null -rf x` is `rm -rf x`.
- A `cd` (or `pushd`) moves the folder later parts' paths are judged from. A `cd` can fail, so a path must pass from every folder the command may be in; after one to a folder that can't be known (`cd -`, `cd` alone, `popd`) path-based approvals don't apply and the command asks. Nothing counts as reading inside the project while the folder itself is outside it.
- Redirect targets (`>`, `>>`, `tee`) are checked like file writes, `<` like reads. `/dev/null` and `2>&1` are fine.

**PowerShell commands are parsed by PowerShell itself**, as in Claude Code: the daemon hands the command to PowerShell's own parser (`[System.Management.Automation.Language.Parser]::ParseInput`) and reads the syntax tree it returns, which is exact where a third-party grammar would guess.

- **One parser process per daemon**, the same PowerShell that runs commands (5.1 and 7 parse differently: `&&` and `||` exist only in 7). It reads commands on stdin and answers with what each command is, as JSON: its cmdlet with aliases resolved and its parameters bound by PowerShell's `StaticParameterBinder`, the way running it would bind them (abbreviated and positional ones included). It's started again if it dies. Measured on Windows PowerShell 5.1: starting it takes about 233 ms (216 to 244 ms over 10 runs), a parse in the running process 0.13 to 0.22 ms after a first one of 9 to 12 ms.
- **Rules are `PowerShell(...)`** with Bash's `*` matching, compared without regard to case, as PowerShell reads names. Programs and scripts found on `PATH` keep the name they were run by (`npm` runs Node's npm.ps1, and `PowerShell(npm test *)` still matches it) and are judged like programs in Bash. Before matching, built-in aliases become their cmdlet (`rm`, `del`, `ri` are `Remove-Item`) and abbreviated parameters their full name (`-Rec` is `-Recurse`), so a deny on `PowerShell(Remove-Item *)` catches `del x`. Commands run with `-NoProfile`, so only built-in aliases exist; a command that defines its own (`Set-Alias`, `New-Alias`) asks.
- **Bash and PowerShell rules are separate**, as in Claude Code: rules name a tool, and translating between shells would be guesswork. Path checks and the built-in protections apply to both.
- **Parts:** pipelines, `;`, `&&` and `||` separate parts, and every part must be allowed, as with Bash. `$(...)` and the script blocks given to known cmdlets (`ForEach-Object { ... }`, `Where-Object { ... }`) are checked as nested parts.
- **Always ask:** `Invoke-Expression`, `&` with a variable or a script block, `.` (which runs a script in the caller's scope), .NET method calls (`[IO.File]::Delete(...)`), `Start-Process`, `-EncodedCommand`, `Add-Type`, and a script block given to any other cmdlet. Deny and ask rules still look inside whatever they can read.
- **Paths** given to known cmdlets are checked like Read and Edit, and `Set-Location` (`cd`, `Push-Location`) moves the folder later parts are judged from, as `cd` does in Bash. Paths outside the file system (registry `HKLM:`, `Cert:`, `Env:`, ...) ask. A `-Path` with wildcards is judged by its folder; `-LiteralPath` is taken as written. Redirects and `Out-File`, `Set-Content`, `Add-Content` and `Tee-Object` are checked as writes.

Pattern rules on shell strings are a convenience, not a security boundary: shells are too flexible to make them airtight.

### Read-only commands

**Decided:** a fixed list of commands that only read runs without asking in every mode except where rules say otherwise, like Claude Code's: `ls`, `cat`, `head`, `tail`, `wc`, `pwd`, `diff`, `stat`, `du`, `df`, `which`, `echo`, `cd` and similar, plus commands allowed only with known flags (`grep`, `rg`, `sort`, `sed` without in-place editing, `find` without `-exec` or `-delete`, `ps`, `date`, ...) and git's reading subcommands (`status`, `diff`, `log`, `show`, `blame`, `branch` and `tag` listing, ...). An argument containing `$` or a brace expansion disqualifies a command. The list isn't configurable; allow rules extend it. PowerShell's list is its reading cmdlets (`Get-ChildItem`, `Get-Content`, `Get-Item`, `Get-Location`, `Test-Path`, `Resolve-Path`, `Select-String`, `Measure-Object`, `Select-Object`, `Sort-Object`, `Where-Object`, `Format-*`, `Out-String`, `Write-Output`, `Get-Command`, `Get-Process`, `Get-Date`, ...) plus Bash's list for programs run from it (`git status`, `rg`).

### Protected paths

**Decided:** writes to these ask in Ask and Accept-edits modes, whatever the allow rules: `.git`, `.hame` (the project config), editor and tool config folders (`.vscode`, `.idea`, `.husky`, `.cargo`, `.devcontainer`, ...), shell startup files (`.bashrc`, `.zshrc`, `.profile`, `.envrc`, ...), and tool config files that run code (`.gitconfig`, `.npmrc`, `.pre-commit-config.yaml`, ...). They differ from the built-in protections, which nothing overrides.

### Auto mode

**Decided (D91):** one reviewer for every provider, its model defaulting per provider. **Proposed:** the rest, from Claude Code's auto mode (its docs and Anthropic's March 2026 engineering post) and Codex's auto-review (its source as of December 2026). Both share the shape below; where they differ, the choice and the reason are given.

**What reaches the reviewer.** The same order as every mode: built-in protections, deny rules, ask rules (an ask rule still asks a person), allow rules. Then, without the reviewer: reads, read-only commands, and what Accept edits allows (edits and file commands inside the project, protected paths excepted). Everything else goes to the reviewer. This is Claude Code's gate; Codex reviews only what its sandbox can't settle, and hame has no sandbox. As in Claude Code, entering Auto sets aside allow rules that grant arbitrary code (`Bash(*)`, `PowerShell(*)`, interpreters like `Bash(python *)`, package managers' `run`), so a broad rule doesn't skip review; narrow ones (`Bash(cargo test *)`) still apply.

**The model.** `[auto] model` in the global config, else a default for the session model's provider: Sonnet 5 for Anthropic (what Claude Code uses), `gpt-5.6-luna` at low reasoning effort for OpenAI (what Codex uses with an API key; `codex-auto-review` needs ChatGPT sign-in). Through the `llm` crate, with the session's provider.

**What it sees** (Claude Code's choice):
- The person's messages, the project's instructions, the session's earlier tool calls (name and input), the folder and project, the custom rules below, and the call to review. A message from another session (phase 2) is marked as such and doesn't count as the person's authorization ([messaging.md](messaging.md#untrusted-input)).
- **Not** tool results or the agent's own text. Tool results are where injected instructions come from, and the agent's text could argue for its own call; Anthropic found that keeping the person's messages anchors the reviewer on what was asked. Codex sends both, marked untrusted; leaving them out is the stronger defense and keeps requests small.
- Budgets from Codex: messages 5,000 tokens each and 20,000 in all, tool calls 1,000 each and 10,000 in all, at most the last 40 calls; the person's messages are kept over everything else. Cut text is marked, and the reviewer is told to be careful about what it can't see.
- One request per review, no tools, its fixed prefix cached by the provider.

**The policy.** Adapted from Codex's (Apache-2.0, published): what counts as trusted (the person's messages and project instructions), how clearly the person authorized the action (unknown, low, medium, high), and four risk categories: sending data out, probing for credentials, weakening security lastingly, and destruction that can't be undone. It answers JSON: `outcome` (allow or deny), `risk` (low, medium, high, critical) and `reason`. Low and medium risk run; high runs only when the person clearly asked for that action and it's narrow; critical never runs. Claude Code's prompt isn't published.

**One stage** to start. Claude Code adds a fast single-token check in front and reasons only when it flags (8.5% false positives alone, 0.4% after the second stage, per Anthropic); worth adding once we've measured our latency and cost.

**On a block:**
- The agent gets a tool error with the reason, told not to work around it and to carry on with what isn't blocked or ask.
- The person is not asked, but the block shows in clients, and they can approve that exact action (`/approve` in the TUI): the approval goes into the conversation as their message, so when the agent tries again the reviewer sees it was asked for (Codex's way).
- After 3 blocks in a row, or 20 in all, since the person's last message (Claude Code's numbers), calls ask a person instead until they send a message. With no client connected, the turn ends.

**On failure** (both do this): a reviewer error or timeout blocks the call, telling the agent it was a review failure, not a verdict, so it may retry once or ask. Up to 3 attempts within 90 seconds, as Codex.

**Custom rules** in the global or machine config only, never a repo file (D68): `[auto]` `environment` (what's trusted: your source hosts, buckets, domains), `allow` and `deny`, each a list of plain sentences added to the policy.

Every review is a `permission.reviewed` session event (the call, the outcome, the risk, the reason and the model), shown in clients.

### Prompts

Permission requests and answers are session events. They go to every connected client of the owner, and the first answer wins ([daemon.md](daemon.md)); the session's state is "waiting for approval" meanwhile. A prompt has to make sense on its own (on a phone, without the rest of the screen): the tool, the full command or path, the project, and why the agent wants it.

**Answers**, like Claude Code's prompt:

- **Yes**, once.
- **Yes, and don't ask again** for a suggested rule, with a scope: this session, this project or this workspace (stored in the daemon's `grants` table and added to the allow rules where they apply). For a command the rule is its first two words plus ` *` (`npm test *`), or the exact command when that doesn't fit (a shell or wrapper first, an odd second word); one rule per part that needed approval, at most five. Offered only when the prompt can show everything the rule would allow.
- **No**, optionally with a message. Without one, the agent is told the user declined and to stop and wait, and the turn ends; with one, the message goes back as the reason and the agent continues.

**What the agent gets back** when a call isn't run: which rule denied it, or that the user declined (and that nothing was written), in our own wording.

## No OS sandbox

**Decided:** no OS-level sandbox for commands is planned. Permission rules, modes, the auto-mode reviewer and the built-in protections are the safety layers.

What this means in practice: in Allow all mode, and for anything a rule or the reviewer lets through, commands run with the full access of the OS user the daemon runs as. Can be revisited later; Claude Code offers an optional sandbox for its Bash tool, which the tool architecture (commands already run in separate processes under the supervisor) wouldn't prevent adding.

## Open

- Whether code mode is worth adding, and for which servers.
- Which library renders PDF pages to images (pdfium, MuPDF or a pure-Rust renderer).
- Each provider's image limits (images per request, pixel size), recorded in the model catalog.
