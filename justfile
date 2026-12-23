set shell := ["bash", "-euo", "pipefail", "-c"]

default: check

check: fmt lint boundaries dependencies test build

fmt:
    cargo fmt --check -p acp-cli-core -p acp-cli-tui -p acp-cli

lint:
    cargo clippy --locked -p acp-cli-core -p acp-cli-tui -p acp-cli --no-deps --all-targets --all-features -- -D warnings

# The core knows neither the protocol nor the terminal; the interface does not know the protocol.
boundaries:
    ! cargo tree --locked -p acp-cli-core -e normal --all-features | grep -E 'agent-client-protocol|ratatui|crossterm'
    ! cargo tree --locked -p acp-cli-tui -e normal --all-features | grep 'agent-client-protocol'

dependencies:
    cargo deny --locked check
    cargo machete --with-metadata

test:
    cargo test --locked --workspace --all-features

test-fast:
    cargo test --locked -p acp-cli-core -p acp-cli-tui --all-features

build:
    cargo build --locked --release -p acp-cli

# Speed and memory with a long session. Run it on a quiet machine.
bench: build
    cargo test --locked --release -p acp-cli --test performance -- --ignored --nocapture

build-cached:
    RUSTC_WRAPPER=sccache CARGO_INCREMENTAL=0 cargo build --locked --release -p acp-cli

cache-stats:
    sccache --show-stats
