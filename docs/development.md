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

**Decided:** one binary, `harness`. With no arguments it opens the TUI; subcommands manage the daemon and local setup (`harness daemon`, `harness credential …`), not sessions ([clients.md](architecture/clients.md)). The daemon is the same binary, started as `harness daemon`. A freshly started client and daemon come from the same binary; a running daemon can be older until it hands over to the new version ([daemon.md](architecture/daemon.md)). launchd or systemd just point at `harness daemon`.

## Where files live

**Decided:** the XDG layout on Linux **and macOS**, no new dot folder in the home directory. opencode does the same; on macOS, CLI tools use `~/.config` rather than `~/Library/Application Support`, which only shows up for system-wide policy files.

| What | Where |
|---|---|
| Config, global `AGENTS.md` | `$XDG_CONFIG_HOME/harness`, default `~/.config/harness` |
| Data: session databases, blobs, installed versions | `$XDG_DATA_HOME/harness`, default `~/.local/share/harness` |
| State: logs | `$XDG_STATE_HOME/harness`, default `~/.local/state/harness` |
| Cache | `$XDG_CACHE_HOME/harness`, default `~/.cache/harness` |
| Temp: session scratchpads and command output | `$TMPDIR/harness-<user>`, default `/tmp/harness-<user>` |
| Daemon socket | `$XDG_RUNTIME_DIR/harness` on Linux; the state folder on macOS |
| Windows | `%APPDATA%\harness` for config, `%LOCALAPPDATA%\harness` for everything else |

A single `HARNESS_HOME` variable can move everything into one folder (useful for tests and multiple installs).

Other environment variables:

| Variable | Effect |
|---|---|
| `HARNESS_SECRET_STORE` | `keychain`, `file` or `auto` (default). Tests always use `file`, so they never touch the real keychain. |
| `HARNESS_ANTHROPIC_BASE_URL` | Where the daemon checks Anthropic keys (tests point it at a fake server). |
| `HARNESS_SUPERVISOR_IDLE_SECS` | How long the supervisor stays up with nothing to do (default 30; tests shorten it). |
| `HARNESS_CONFIG_DIR`, `HARNESS_DATA_DIR`, `HARNESS_STATE_DIR`, `HARNESS_CACHE_DIR`, `HARNESS_RUNTIME_DIR`, `HARNESS_TEMP_DIR` | All six together name every folder explicitly. Set by the daemon and clients when they start another `harness` process, so it uses exactly their folders. |

Tests that touch the outside world are skipped unless asked for:

- The real OS keychain: `cargo nextest run -p harness-daemon --run-ignored only -E 'test(keychain)'` (stores, reads, overwrites and deletes a throwaway entry).
- The real Anthropic API: `ANTHROPIC_API_KEY=... cargo nextest run -p harness-llm --run-ignored only`.

### Binaries

| Install method | Location |
|---|---|
| Install script, self-update | `~/.local/bin/harness`, a link to the current version under `~/.local/share/harness/versions/<version>/` |
| Homebrew | `/opt/homebrew/bin/harness` |
| `cargo install` (early phases) | `~/.cargo/bin/harness` |
| Linux packages | `/usr/bin/harness` |
| Windows | `%LOCALAPPDATA%\Programs\harness\` |
| Mac app (phase 4) | The app installs the binary into the same versions folder the CLI installer uses, and uses whatever is already installed there if it's current. Putting `harness` on the PATH is done by the CLI installer, or by an option in the app's settings |

Keeping versioned copies means an update never replaces the binary a running daemon was started from; a running daemon or supervisor keeps its binary until it hands over or exits, and rolling back is just moving the link.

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
