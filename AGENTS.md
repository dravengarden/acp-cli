# acp-cli

- The design is `docs/design.md`. Change it when a test proves it wrong.
- Run everything in the dev shell: `nix develop -c <command>`. `just check` must pass before a commit to `main`.
- `crates/core` must not mention ACP or ratatui. `crates/tui` must not mention ACP. `just boundaries` checks this.
- `crates/acp` must not mention ratatui. Test it with `scripted-agent`, which must not use the SDK, so that both do not share a mistake.
- `just try-agent <command>` runs a turn with a real agent. It spends the tokens of whoever is logged in there.
- `just try-skymote <checkout>` runs against a real Skymote on this machine and costs nothing. Run it after a change to `remote.rs`
  or to how a session is resumed.
- State changes only in the reducer. The interface draws a state and returns requests.
- Text from a server is untrusted. It enters the state only through `acp_cli_core::text::clean`.
- Drawing must stay proportional to what is visible, never to the length of the session.
- `vendor/` is our own copy of Apache-2.0 code. Keep the notices, and note changes in `vendor/README.md`.
- Never commit secrets or real session recordings.
