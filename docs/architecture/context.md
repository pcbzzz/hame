# Context and prompts

What the model sees on each request, and how it stays cache-friendly. Follows what Claude Code, Codex, opencode and pi do (D40). Research sources are listed at the end.

## What the others do (research, November 2026)

All four freeze the opening context and **append a message describing what changed**. None rewrites the system prompt mid-session.

- **Claude Code:** the request is the system prompt (core instructions, tool definitions), then project context (CLAUDE.md and similar), then the conversation, which opens with the working directory, platform, shell, OS version and a git snapshot taken once at startup. Its docs state that switching permission modes doesn't change the system prompt or tools, so it's cache-safe; plan mode and skills add their instructions as conversation messages.
- **Codex:** fixed base instructions per session; permissions in a developer-role message; an `<environment_context>` user message with working directory, shell, date, timezone and permissions. The first turn records the full state as a baseline; each later turn compares against it and appends only the parts that changed.
- **opencode:** each context source has three renderings: initial, changed and removed (e.g. "Today's date: X", later "Today's date is now: X"). Changes are added as a system message before the next user message.
- **pi:** the system prompt is built from named sections; a change appends a system message that replaces or removes only the affected sections.

## Request layout

**Decided:**

```
1. Tool definitions        fixed for the session; deferred ones are loaded on demand (tools.md)
2. Base instructions       per model family; no date, directory or mode in here
3. Instruction files       AGENTS.md and friends (below)
4. Environment context     first message: the full starting state
5. Conversation            with context updates appended as things change
```

Everything that can change during a session lives in messages, never in the cached prefix.

## Base instructions per model family

**Decided:** each model family gets the prompt style it works best with. Claude-family models get a prompt in the style of Claude Code's, GPT-family models one in the style of Codex's, and other models a generic default. The model catalog says which profile a model uses.

Claude Code's prompt is proprietary, so we write our own following its structure and conventions, not its text. Codex is Apache-2.0, so its prompts can be adapted with attribution (check the license when doing it).

## Environment context and updates

**Decided:** baseline plus appended differences, like Codex.

- The daemon keeps a typed **context state** with named sections: working directory, OS and shell, date and timezone, workspace and project, git snapshot, model, permission mode, the names of deferred tools and MCP server instructions ([tools.md](tools.md)).
- The first message of a session renders the full state. That baseline is stored in the event log, so a resumed session doesn't send it twice.
- Before each request, the current state is compared with the last one sent. Only changed sections are appended, as a short context update message.
- Each section has three renderings, like opencode: initial, changed and removed.
- **Switching permission mode, changing directory or the date rolling over never invalidates the cache;** each is a small appended update.
- Compaction rebuilds the full state into the new starting context.

The per-turn ledger ([messaging.md](messaging.md)) uses the same mechanism later.

**Built:**

- **Base instructions:** our Claude-family prompt (`crates/daemon/src/agent/prompts/claude-family.md`) is the system prompt. The other families come with their providers.
- **Sections:** the context state has these sections:
  - environment: working directory, session folder, platform, and which shell each command tool runs;
  - date: the local date and time zone;
  - permission mode;
  - scratchpad: the session's scratchpad path, created on first use;
  - deferred tools.
- **When it's sent:** before each request, the runner compares the state with what the model was last told, folded from earlier updates. Changed and removed sections are recorded as a `context.updated` event, with the text the model sees in a `<context>` block. The history puts that text in the next user message.
- **Restarts:** a restarted daemon sends nothing twice.
- **Not built yet:** instruction files, git and the workspace.

## Instruction files

**Decided:**

- **File names:** in each folder, `AGENTS.override.md` first, then `AGENTS.md`, then `CLAUDE.md` as a fallback when the folder has no `AGENTS.md`. At most one file per folder. (opencode and pi work this way; Claude Code now reads `AGENTS.md` too, as a fallback to its own `CLAUDE.md`.)
- **Which folders:** the global file (`~/.config/hame/AGENTS.md`), then every folder from the workspace root down to the working directory (outside any workspace: from the git repository root, or just the working directory if it isn't in a repo), concatenated in that order. Because a workspace root like `~/Projects` sits above its projects, its `AGENTS.md` applies to every project inside with no special handling.
- **Subfolders** load lazily: the first time the agent reads or edits a file in a folder with its own instruction file, that file is appended as a message (like Claude Code).
- **`@path` imports**, resolved relative to the importing file, up to 4 levels deep (like Claude Code). Imports pointing outside the project ask first.
- **Size budget:** 32 KiB total by default (like Codex), configurable.
- **Custom instructions** from workspace, project and session settings come after the files.

**Edited mid-session (Decided):** instruction files are part of the context state, so an edit becomes an appended update, like opencode (Claude Code instead ignores edits until the context is cleared or compacted).

- **Changes are squashed.** The daemon compares each file's current content with the last version the model saw, at the moment it builds the next request. Saving three times during a 30-second tool call produces one update; editing a file and then reverting it produces none.
- The update says which file changed and gives the new content (or the changed parts for large files), and that it replaces the earlier version.
- **Edits made by the agent itself** produce no update, since it already knows what it wrote.

## Later

- **Skills** from the shared locations other harnesses use: `~/.agents/skills` and `.agents/skills` (Codex, Gemini CLI, pi), plus `.claude/skills` for compatibility.
- Instructions from MCP servers, the ledger, node information for multi-node work.

## Sources

- Claude Code prompt caching and context layers: https://code.claude.com/docs/en/prompt-caching
- Claude Code instruction files (`AGENTS.md` support from v2.1.277, September 2026): https://code.claude.com/docs/en/memory
- Codex context updates: `openai/codex`, `codex-rs/core/src/context/`; instruction files: `agents_md.rs`
- opencode instruction sources: `anomalyco/opencode`, `packages/core/src/instructions/`
- pi system prompt sections: `earendil-works/pi`, `coding-agent/src/core/system-prompt.ts`
- AGENTS.md standard: https://agents.md
