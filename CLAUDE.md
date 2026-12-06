# hame

An AI agent harness: a per-machine daemon reached by clients over a local socket and iroh. Design docs live in `docs/` (start at `docs/README.md`); decisions are in `docs/decisions.md`.

Tests run with `just test`, clippy with `just lint`; `just check` runs both plus the format check. Commit directly to `main`.

# Coding Guidelines

## Code

- Check only for conditions that can actually happen. No speculative fallbacks or defensive checks.
- Put logic on the type whose data it works on, not in free-floating helpers. A function with no such type of ours (e.g. running migrations on a rusqlite `Connection`) is a plain function in the module that owns its concern: don't attach it to an unrelated type or invent a type to hold it.
- Use scoping and ownership rather than manual `drop()`.
- Respect crate boundaries (lib vs. bin). Shared data types live in the lib.
- Keep it simple and consolidated: one way to do a thing, no scaffolding for cases that don't exist.

## Layout

- **Code paragraphs:** a function reads as blank-line-separated steps (setup, IO, transformation, return), each paragraph one concern. Avoid dense, blank-line-free blocks.
- Put a blank line before the returned value (`return`, `Ok(..)`) when it follows a multi-line block. Skip it when the body is just the return or a single short line precedes it. rustfmt won't do this; apply it by hand.
- Declare variables together before the calls that use them; don't interleave definitions between calls.
- Group related struct fields by concern, with a blank line between groups (e.g. auth / endpoints, or redundancy / output / balancing). No blank line between every field.
- Tests follow the same shape: setup / action / assertion paragraphs.

## Comments and docs

- Terse and professional: state the contract, invariants and non-obvious reasons in as few words as possible.
- Doc comments: one or two sentences on what and why.
- Inline comments only for non-obvious constraints, e.g. a measured number that sizes a constant.
- No restating what the code does, no first-person asides, no storytelling. Prefer no comment over a chatty one.

## Tests

- Every test guards a real failure that can occur or behavior that can regress. Before writing one, name the bug it would catch; if you can't, don't write it.
- No change detectors: nothing that restates a config default, mirrors the implementation, or reaches into private fields to set up state.
- Drive tests through the public API.
- Name tests after the failure they prevent, e.g. `a_hot_socket_sheds_its_hottest_copies_to_the_coolest_socket_without_them`.
- Discuss tests before adding them.

## Design

- Correctness first, then latency.
- Investigate and measure rather than speculate. Back design decisions with recordings or live runs, and note the measured numbers behind constants.
- Discuss big changes before making them. Review comments and design remarks are questions to settle together, not change requests: answer them, then edit only what's agreed.
- Defend a decision with reasoning when questioned, or say plainly it was wrong. Don't flip-flop.

## Process

- No attribution lines in commit messages or PR descriptions.
- Run tests and clippy on the touched crates before committing.
