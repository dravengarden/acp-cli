# acp-cli

A terminal client for the [Agent Client Protocol](https://agentclientprotocol.com) (ACP) v2. It remembers the ACP servers you
have connected to, local or remote, and connects to the one you pick. It is a program and a library.

Status: stage 1. The session view works against a built-in demo server; real servers come with stage 2. See
[the design](docs/design.md).

```bash
nix develop -c cargo run --release -- demo
```

Type anything to see a turn. `/long` streams a long answer, `/drop` loses the connection, `--history 10000` starts with a long
session, and `?` shows the keys.

## Layout

| Path | Content |
| --- | --- |
| `crates/core` | Model, reducer and backend interface. No ACP and no terminal types |
| `crates/tui` | The terminal interface, embeddable in another program |
| `crates/cli` | The `acp-cli` program |
| `vendor` | Text area and Markdown renderer from Grok Build, see [its README](vendor/README.md) |
