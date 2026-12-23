# acp-cli

- The design is `docs/design.md`. Change it when a test proves it wrong.
- Run everything in the dev shell: `nix develop -c <command>`. `just check` must pass before a commit to `main`.
- `crates/core` must not mention ACP or ratatui. `crates/tui` must not mention ACP. `just boundaries` checks this.
- State changes only in the reducer. The interface draws a state and returns requests.
- Text from a server is untrusted. It enters the state only through `acp_cli_core::text::clean`.
- Drawing must stay proportional to what is visible, never to the length of the session.
- `vendor/` is our own copy of Apache-2.0 code. Keep the notices, and note changes in `vendor/README.md`.
- Never commit secrets or real session recordings.
