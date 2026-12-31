# acp-cli

A terminal client for the [Agent Client Protocol](https://agentclientprotocol.com) (ACP) v2. It remembers the ACP servers you
have connected to, local or remote, and connects to the one you pick. It is a program and a library.

Install it with `nix profile install github:dravengarden/acp-cli`, or take a binary for Linux or macOS from the
[releases](https://github.com/dravengarden/acp-cli/releases).

Status: stage 4. Agents that run as a program on this machine work, and servers behind a WebSocket. See
[the design](docs/design.md).

```bash
acp-cli                              # the default server, or a list to choose from
acp-cli servers add codex codex-acp  # save one; a command or an address
acp-cli servers add far wss://example.com/acp
acp-cli codex --resume               # choose an earlier session
acp-cli servers test codex           # say what it offers, without creating anything
acp-cli run -s codex "fix the tests"  # one prompt without the interface
acp-cli --inline                     # stay in the usual screen, with the conversation in its scrollback
acp-cli connect wss://example.com/acp --token-env TOKEN  # without saving anything, for programs that start this one
acp-cli demo                         # a scripted agent that touches nothing
```

A server behind an address asks for its token once. `acp-cli servers login far` reads it from a pipe as well. The token is in
the keychain on macOS, and elsewhere in `~/.local/state/acp-cli/credentials.json`, which only you can read. It can also come
from somewhere else: write `token_env = "NAME"` or `token_command = ["program", "argument"]` into the server's table in
`~/.config/acp-cli/config.toml`.

`acp-cli run` prints the last message of the agent to the standard output and everything else to the standard error output. It
refuses what the agent asks permission for, unless `--allow` is given. `--json` prints every event instead, `--set model=fast`
changes a setting first, `--image FILE` adds an image, and `--resume <session>` goes on with an earlier session. It fails if
the turn does.

In a session, `/resume`, `/new`, `/login`, `/reconnect` and `/servers` change what you are connected to. `/rename`, `/fork`,
`/rewind` and `/agents` are there if the server can do that. Ctrl+T shows an entry on the whole screen, where `/` searches, and
`?` shows all keys. The interface can be changed in `~/.config/acp-cli/config.toml`:

```toml
[interface]
vim = true             # keys of Vim for the prompt; /vim changes it for now
inline = true          # as with --inline
save_prompts = false   # do not keep prompts in ~/.local/state/acp-cli/history.jsonl

[interface.keys]       # a name that does not exist gets you the list of all
view = "f2"
stash = ["alt+s", "f3"]
open-all = []          # no key
```

The agent must speak version 2 of the protocol. `codex-acp` 2.17 and `claude-agent-acp` 0.119 do; Grok Build 1.0.3 and Gemini
CLI 0.55.1 offer only version 1.

In the demo, type anything to see a turn. `/long` streams a long answer, `/drop` loses the connection, `--history 10000` starts with a long
session, and `?` shows the keys.

## Layout

| Path | Content |
| --- | --- |
| `crates/core` | Model, reducer and backend interface. No ACP and no terminal types |
| `crates/acp` | The backend for ACP v2, and an agent for tests that writes the protocol by hand |
| `crates/tui` | The terminal interface, embeddable in another program |
| `crates/cli` | The `acp-cli` program |
| `vendor` | Text area and Markdown renderer from Grok Build, see [its README](vendor/README.md) |

## License

[Apache 2.0](LICENSE). The code in `vendor` comes from Grok Build under the same license.
