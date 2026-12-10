# Development

How the code is built and tested. Crates are created when they have code (D28).

## Toolchain

**Decided:**

| | Choice |
|---|---|
| Language | Rust, edition 2024, stable toolchain pinned in `rust-toolchain.toml` |
| Async runtime | tokio (iroh requires it) |
| Storage | SQLite through `rusqlite`, with SQLite bundled |
| Errors | `thiserror` in library crates, `anyhow` in binaries |
| Logging | `tracing` |
| CLI parsing | `clap` |
| Local sockets | `interprocess`: Unix sockets on macOS/Linux, named pipes on Windows, one API |

### Why SQLite rather than RocksDB

- **The data is relational.** Session lists, events by session and sequence number, projections updated in the same transaction as the event. SQL does this directly; with a key-value store we'd build every index ourselves.
- **Write volume is small.** Only completed blocks are stored, not tokens ([event-log.md](architecture/event-log.md)). RocksDB's strength is very high write throughput, which we don't need.
- **Builds and platforms.** RocksDB is a large C++ dependency: slow builds and painful cross-compiling (Windows, iOS). Bundled SQLite is small C and builds everywhere.
- **Tooling.** A session database can be opened with the `sqlite3` command to inspect or debug.
- Pure-Rust embedded stores (`redb`, `fjall`) exist but are key-value only, with the same index-building cost.

## Binary

**Decided:** one binary, `hame`. With no arguments it opens the TUI; subcommands manage the daemon and local setup (`hame daemon`, `hame provider …`), not sessions ([clients.md](architecture/clients.md)). The daemon is the same binary, started as `hame daemon`. A freshly started client and daemon come from the same binary; a running daemon can be older until it restarts onto the new version ([daemon.md](architecture/daemon.md)). launchd or systemd just point at `hame daemon`.

## Where files live

**Decided:** the XDG layout on Linux **and macOS**, no new dot folder in the home directory. opencode does the same; on macOS, CLI tools use `~/.config` rather than `~/Library/Application Support`, which only shows up for system-wide policy files.

| What | Where |
|---|---|
| Config, global `AGENTS.md` | `$XDG_CONFIG_HOME/hame`, default `~/.config/hame` |
| Data: session databases, blobs, installed versions | `$XDG_DATA_HOME/hame`, default `~/.local/share/hame` |
| State: logs | `$XDG_STATE_HOME/hame`, default `~/.local/state/hame` |
| Cache | `$XDG_CACHE_HOME/hame`, default `~/.cache/hame` |
| Temp: session scratchpads and command output | `$TMPDIR/hame-<user>`, default `/tmp/hame-<user>` |
| Daemon socket | `$XDG_RUNTIME_DIR/hame` on Linux; the state folder on macOS |
| Windows | `%APPDATA%\hame` for config (it roams with the user), `%LOCALAPPDATA%\hame\{data,state,cache}` for the rest, temp in `%TEMP%\hame-<user>` |

A single `HAME_HOME` variable can move everything into one folder (useful for tests and multiple installs).

Other environment variables:

| Variable | Effect |
|---|---|
| `HAME_SECRET_STORE` | `keychain`, `file` or `auto` (default). Tests always use `file`, so they never touch the real keychain. |
| `HAME_NETWORK` | `public` (default: iroh's public relays and address lookup) or `local` (direct addresses only, nothing leaves the machine). Tests always use `local`. |
| `HAME_SUPERVISOR_IDLE_SECS` | How long the supervisor stays up with nothing to do (default 30; tests shorten it). |

Tests that touch the outside world are skipped unless asked for:

- The real OS keychain: `cargo nextest run -p hame-daemon --run-ignored only -E 'test(keychain)'` (stores, reads, overwrites and deletes a throwaway entry).
- The real Anthropic API: `ANTHROPIC_API_KEY=... cargo nextest run -p hame-llm --run-ignored only`.

### Binaries

| Install method | Location |
|---|---|
| Install script, self-update | `~/.local/bin/hame`, a link to the current version under `~/.local/share/hame/versions/<version>/` |
| Homebrew | `/opt/homebrew/bin/hame` |
| `cargo install` (early phases) | `~/.cargo/bin/hame` |
| Linux packages | `/usr/bin/hame` |
| Windows | `%LOCALAPPDATA%\Programs\hame\` |
| Mac app (phase 3) | The app installs the binary into the same versions folder the CLI installer uses, and uses whatever is already installed there if it's current. Putting `hame` on the PATH is done by the CLI installer, or by an option in the app's settings |

Keeping versioned copies means an update never replaces the binary a running daemon was started from; a running daemon or supervisor keeps its binary until it restarts or exits, and rolling back is just moving the link.

## Platforms

macOS and Linux first; Windows soon after. Local connections use `interprocess` from the start so Windows needs little extra work (D30).

## Testing

**Decided:** tests run with [cargo-nextest](https://nexte.st) (`cargo nextest run --workspace`), not `cargo test`. Nextest doesn't run doctests, so `cargo test --doc` covers those separately when there are any.

Three layers:

| Layer | Tests | How |
|---|---|---|
| Provider adapters | The `llm` crate's translation and streaming | Recorded real provider traffic, replayed in tests. CI never calls a real API. |
| Agent loop | Turns, tool calls, permissions, interrupts | A scripted fake model that returns predetermined responses, so every flow is deterministic |
| End to end | The whole daemon | Start a real daemon in a temporary folder and drive it through the `client` crate, the same way the TUI does |

On Windows the command tests need Git Bash: set `HAME_TEST_GIT_BASH` to its `bash.exe`. Tests write it into their global config, as a user would. The PowerShell tests use Windows PowerShell 5.1 from its standard path. Elsewhere the PowerShell permission tests need `pwsh` on `PATH`.
