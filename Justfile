# Tests set their own environment (a temporary home, HOME, SHELL, a file secret store), so
# these recipes need nothing from the caller's shell.

# Everything a commit needs: formatting, lints, tests.
check: fmt-check lint test

test *args:
    cargo nextest run --workspace {{args}}

lint:
    cargo clippy --workspace --all-targets -- -D warnings

fmt:
    cargo fmt --all

fmt-check:
    cargo fmt --all --check

# Tests against the real Anthropic API; ANTHROPIC_API_KEY comes from your environment.
test-live:
    cargo nextest run -p hame-llm --run-ignored only
