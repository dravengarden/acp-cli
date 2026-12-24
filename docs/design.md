# acp-cli: design

Status: stages 1 to 4 are done, and the Skymote side of stage 3 is deployed. Stage 5 needs a security review first. Draft 2 was reviewed by Astra 6.3 Max; its confirmed findings are fixed here.

## 1. Goal

A Rust terminal client for the Agent Client Protocol (ACP). It remembers the ACP servers the user has connected to, local
or remote, and connects to the one the user picks. Its interactive experience is at least as good as the Codex and Grok Build TUIs.

Requirements from the owner:

1. The name is `acp-cli`.
2. ACP v2 only. Experimental protocol features are allowed.
3. It works as a standalone binary and as a library. Matrix will later use the library for its own complete CLI and TUI.
4. The experience at least matches Codex and Grok Build.
5. It remembers servers the user has logged in or connected to, and offers a good TUI to pick one. One process talks to one
   server. Working on several at once is left to terminal tabs, windows or tmux.
6. Skymote serves ACP v2 and is the first remote server.
7. Authentication is designed, not improvised.

Non-goals for the first release: several live servers or sessions in one process, a cross-server dashboard, ACP v1, a background daemon, a plugin system, a graphical app, and Windows.

## 2. Facts this design relies on

Checked on 2026-12-23 and 2026-12-24:

- ACP v2 is in Preview since 2026-11-20. It is ready to build on and not frozen.
- The official Rust SDK `agent-client-protocol` 5.10.0 offers v2 behind `unstable_protocol_v2`. Its v2 API may change in a
  minor release. `agent-client-protocol-http` 5.10.0 has a client for Streamable HTTP and WebSocket.
- The remote transport is an unfinished RFD, not part of the specification. Its text says Active, the site lists it as Draft. Clients must support both Streamable
  HTTP and WebSocket. A server may support WebSocket only. The transport does not replay messages missed while
  disconnected; `session/resume` with replay is the only way to catch up.
- The RFD treats authentication as orthogonal: HTTP headers, query parameters or WebSocket subprotocols.
- Codex and Grok Build both build their TUI on ratatui. Each TUI is more than 500,000 lines including tests and is tied to
  its own runtime, so neither can be forked cheaply. Grok Build is Apache-2.0 and has separate crates for its text area,
  inline viewport and Markdown, on ratatui 0.29.
- Of the agents, `codex-acp` 2.17.0 and `claude-agent-acp` 0.119.2 answer with version 2. Grok Build 1.0.3 and Gemini CLI 0.55.1
  answer with version 1.
- Real agents differ where the protocol leaves room: Claude gives a thought and its answer the same message ID; output of a
  command can come before the tool call that shows it; Codex refuses `session/new` without a login, while Claude creates the
  session and fails the first turn; each marks a free answer in a form in its own `_meta` key. `scripted-agent` does these things.
- Skymote is a TypeScript Worker with one Durable Object per session and a directory object per user. It has one owner and
  one static bearer token. Its sockets hibernate. Its sandboxes are Firecracker machines on Hawk.

## 3. Structure

| Crate | Responsibility | Must not depend on |
| --- | --- | --- |
| `acp-cli-core` | Domain model, reducer, `Backend` trait, saved servers, connection state | ACP types, ratatui |
| `acp-cli-acp` | ACP v2 backend: stdio, WebSocket, authentication | ratatui |
| `acp-cli-tui` | Widgets, screens, key map, themes | ACP types |
| `acp-cli` | Binary: configuration, TUI start, headless commands | |

Rules:

- State changes only through `reduce(state, event)`. The UI renders a state and emits intents. This makes the UI testable
  without a server and replayable from a recorded event log.
- `Backend` describes what a server can do through capabilities. The UI hides or disables what is missing. A fake backend
  exists from the first commit, so ACP types cannot leak into the core.
- The TUI does not own the process. A host passes a terminal area and events, and gets intents back. The binary is one host;
  Matrix is another. The host can add screens, panels, commands, key bindings and themes.
- Matrix implements `Backend` in its own repository on its native protocol. Queues, drafts, reviews and machines are Matrix
  panels, not ACP extensions.
- One connection and one visible root session are a rule of the binary, not of the core. A host can create several
  independent session states. Every event, intent and pending question carries its backend, connection generation, session
  and request, so that late events and child sessions cannot reach the wrong state.
- The library API makes no stability promise until Matrix uses it.

## 4. Servers

### 4.1 Model

- **Server**: a saved profile, either a command (stdio) or a `wss` URL, with a name.
- A process has one connection to one server, and shows one session of it at a time.
- A saved server remembers its last use, the account label it reported, and whether a credential is stored. This is a hint
  for the picker. Only a connection proves that a login still works.

```toml
default_server = "skymote"

[servers.skymote]
url = "wss://skymote.example/acp"
# Without one of these the user is asked for the token, and the credential store keeps it.
# token_env = "SKYMOTE_TOKEN"
# token_command = ["pass", "show", "skymote"]

[servers.codex]
command = ["codex-acp"]
```

There is no project configuration in the first release. Opening a repository must not select a server, run a program or send
a credential.

Several processes share these files:

- Configuration written by the user and data written by the picker (last use, account label) are separate files.
- Every change takes a cross-process lock, reads the file again, applies only its own change, and replaces the file.
- The tokens are in a third file, `credentials.json`, with a lock of its own. A login reads the configuration again while it
  holds that lock, and a change of the configuration that concerns a token holds both, this one first. So a login that ends
  late cannot bring back the token of a server that was removed or got another origin.
- A crash in between can leave a token that no server uses. A server that is added or renamed never takes such a one over.
- Tokens that are refreshed come with stage 5. Then a stored token also gets a generation: whoever holds the lock reads it
  again, and uses a new one instead of refreshing. A late refresh cannot undo a logout. If a refresh may have succeeded
  without being saved, the old token is not tried again, and the user logs in.

### 4.2 Connection

`connecting → needs_login | ready → reconnecting → …`, plus `incompatible` (no ACP v2) and `failed`.

- A remote connection reconnects with exponential backoff and jitter, from half a second to 30 seconds, for as long as it takes.
  This starts only after the address has worked once in this process; before that, it is more likely wrong than broken, and
  the client says so and waits. A rejected credential goes to `needs_login` and is not retried. A crashed stdio agent is
  restarted only on request.
- `/reconnect` ends a wait and also an attempt that hangs. A server that says nothing for 45 seconds while a session is being opened
  counts as lost, too.
- A prompt that the user has stopped is never repeated by itself.
- The client pings every 20 seconds. If nothing at all arrives after two pings, the connection counts as lost. A ping does not
  wake a sleeping Skymote.
- After a reconnect the client initializes again and resumes the open session with its original working directory and full
  replay. It builds the replay beside the old view and swaps only after `replay_complete`, a current state and a success
  response. A truncated replay is discarded. An unknown session is reported as gone.
- The prompt text, its session and its `idempotencyKey` are saved before the first attempt. If the response is lost, the UI
  shows "delivery unknown" and offers to send again with the same key. It resends by itself only to a server that states that
  it keeps keys, because the protocol does not let a client find out.
- While disconnected, the session stays readable and is marked stale. Sending is disabled, and the draft is kept.
- Quitting closes a stdio agent's input and ends it after a grace period. If it is working, the UI says so first. For a
  remote server, quitting only disconnects. Skymote then continues the work; other servers may cancel it, and the UI does not
  promise otherwise.
- `/reconnect` tries again after a failure and returns to the open session. A prompt that was under way is shown as "may not have
  arrived", and only the user can send it again.
- Changing the session with `/resume` disconnects and connects again, so that no hidden session stays active and running
  work is not cancelled by a close.

### 4.3 Experience

`acp-cli` opens the default server. Without one, or with `/servers`, it shows the picker, most recent first:

```
 Connect to

 ▌ skymote    wss://skymote.example        draven        2m ago
   codex      codex-acp                    local         1h ago
   claude     claude-agent-acp             login needed  3d ago

   + Add server

 Enter connect · a add · e edit · d default · x remove · / filter · q quit
```

Letters are commands here, so a filter starts with `/`. A remote server asks for its token when it is opened, and `/login`
replaces it.

- The picker itself contacts and starts nothing. Only the default server or a picked one is opened.
- After connecting: log in if needed, then a new session, with `/resume` to pick an earlier one from this server.
- Choosing another server from `/servers` closes this connection first, with a warning if that stops local work.
- `acp-cli servers test` reports each step: protocol version, login, sessions; for a remote server also why it cannot be reached. It
  creates nothing.
- The first start offers the agents found on `PATH`, also an adapter through `npx` for a program that needs one. It runs none
  before the user chooses.
- Leaving a session whose work would stop asks first. `Shift+Tab` opens the modes and does not step to the next one, because that
  may be one in which the agent no longer asks.
- The status line always shows the server. It is also in the terminal title, together with the session title and state, so
  that tabs are easy to tell apart. A bell or notification reports a finished turn or a pending question.

### 4.4 Command line

```bash
acp-cli                                 # default server, or the picker
acp-cli skymote                         # this server
acp-cli skymote --resume [<session>]    # an earlier session
acp-cli servers list|add|test|remove|default
acp-cli servers login|logout skymote    # the token is typed unseen, or comes from a pipe
acp-cli sessions list -s skymote
acp-cli skymote --log wire.txt          # write down what is exchanged, readable only by the user
acp-cli sessions rename|delete <session>
acp-cli run -s skymote "fix the tests"  # one prompt; --json prints NDJSON
acp-cli --inline                        # stay in the usual screen of the terminal
```

Headless runs refuse permission requests by default. A flag can allow them.

## 5. Experience baseline

"At least Codex and Grok Build" is checked against a list, on the same machine, in a PTY harness.

| Area | Required |
| --- | --- |
| Screen | Full screen by default; `--inline` keeps native scrollback |
| Streaming | Markdown and code render while they stream, without flicker or jumps; reading position holds while output arrives |
| Composer | Multi-line, undo, history, external editor, large paste as a chip, image paste, `@` files, `/` commands, draft stash, optional Vim keys |
| Turns | Queue while busy, cancel, steer if the server can, visible background work |
| Tools | Collapsible calls, live output, diffs with syntax colors, full-screen viewer |
| Decisions | Permission and question cards answerable by one key; full arguments can be shown |
| Sessions | List, resume, rename, delete, search; fork and rewind if the server can |
| Settings | Model, mode and effort pickers from the server's config options |
| Subagents | Child sessions with state, and a view of their own |
| Terminal | tmux, SSH, OSC 52 copy, mouse selection, light and dark themes, CJK width and IME, resize, no color |
| Help | Command palette, context-dependent key hints, remappable keys |

Performance gates, measured with 10,000 transcript items and one session streaming:

- key press to paint: p95 at most 16 ms, and not worse than Codex or Grok Build on the same recording;
- idle CPU near zero, no redraw without a change;
- a byte limit for the transcript in memory; older content is written to a temporary private file and read when needed. The
  gate includes large tool output and repeated replay.

`just bench` checks them. On Hawk under load: 10,000 entries open in 20 to 40 ms, key to screen is 1 to 3 ms at p95 while an
answer streams, an idle session draws nothing, and memory stays at 20 MiB.

### 5.1 Compared with Codex and Grok Build

Checked on Hawk with `codex-cli` 0.178.0 and `grok` 1.0.3, in the same PTY harness. Neither had a login. Both answered from a
scripted model on this machine, one small piece every 5 ms; `acp-cli` streamed its demo at the same pace. 200 keys per run,
three runs, the range of the results:

| | `acp-cli` | `acp-cli --inline` | Codex | Grok Build |
| --- | --- | --- | --- | --- |
| Start until it can be used | 21 to 23 ms | 21 to 22 ms | 309 to 318 ms | 68 to 78 ms |
| Key to screen while text streams, median | 0.5 to 0.7 ms | 0.5 to 0.6 ms | 2.4 to 2.7 ms | 3.9 to 4.3 ms |
| The same, p95 | 0.8 to 2.3 ms | 0.9 to 2.2 ms | 12.3 to 12.7 ms | 4.5 to 6.6 ms |

The start is not quite the same thing: the demo needs no agent, Codex starts a server in the process, and Grok Build shows its
welcome screen. The texts differed, too, so this shows the size of the difference and not more. The gate asks for the same
recording; no recording can be played in all three.

What the others can do is from their own help and documentation. Only their start, their help and one streamed answer were
seen running.

| Area | How `acp-cli` compares |
| --- | --- |
| Screen | All three have a full screen and a mode that keeps the scrollback. Ours prints an entry when it is finished; a new size prints the last screen again |
| Composer | On par: history over sessions, editor, paste marks, images, `@`, `/`, stash, Vim. Neither shell commands with `!` nor voice: the shell would not be that of the server |
| Turns | The server holds prompts, so they cannot be changed or sorted here, unlike in Grok Build. ACP has no way to steer |
| Tools | On par: live and colored output, diffs, a viewer. Its search goes on through all entries |
| Decisions | On par |
| Sessions | On par where the server can: list, search, rename, delete, copy, go back, also with Esc twice. Archives are not in ACP |
| Settings | On par for what the server offers, but only the mode has a key of its own |
| Subagents | Their state, their questions, and a view of each. They cannot be stopped one by one |
| Terminal | On par, and the terminal can open links. Only dark, light and no color, while Grok Build has more themes |
| Help | Keys can be changed as in Codex; Grok Build cannot do that. The list of commands is the palette |

Features that belong to one vendor's service (voice, pets, marketplace, billing) are out. So are things only an agent can do,
unless it offers them through ACP.

The UI is our own code on ratatui 0.30. We port single Grok Build crates where that is cheaper than writing them, keep their
notices, and own the copies. OpenTUI for Rust was considered: it is promising, but young, and needs a native library, which
every host including Matrix would have to link.

## 6. Protocol

- Remote connections use WebSocket only at first, although the RFD asks clients for both transports. The Rust SDK's HTTP
  client does not enable HTTP/2 or cookies in a normal build and does not open streams for child sessions. Streamable HTTP
  follows when a server needs it and these gaps are closed. An `https` URL is refused until then.
- Offer version 2 only. A server that answers with version 1 becomes `incompatible` with a clear message.
- Pin exact SDK versions. Enable unstable features one by one, each behind its capability.
- Unknown updates and enum values are kept and shown generically, never fatal.
- Agent text is untrusted: strip control sequences, reveal bidirectional and zero-width characters in commands and paths,
  show link targets, and fetch nothing without a user action.

## 7. Authentication

Two separate layers:

1. **Client to server** (remote only), before ACP starts. `Authorization: Bearer` on the upgrade or the HTTP request. The
   server rejects with 401 before it creates any state.
2. **Agent to its provider**, inside ACP: `auth/status`, `auth/login` and `auth/logout`, each only if offered. The `terminal`
   method is supported only for a local stdio agent in an interactive terminal; it runs the same program again and is never
   sent to `auth/login`. A login URL is shown in full and opened only after consent.

Client rules:

- A credential is bound to one server profile and its exact origin. It is never sent after a redirect to another origin;
  no redirect is followed at all.
- `wss` only, except on loopback. There, another user of the machine could listen while the server is not running, so this is for
  development. Secrets never appear in a URL, an argument, a log or an error.
- Storage: macOS Keychain; otherwise a `0600` file in a `0700` directory. An environment variable or a command can supply it,
  and then the client never asks for one.
- A typed token is stored only after the server has accepted it.
- Errors from the HTTP layer keep the status and drop the body and headers, because the SDK puts the response body into its
  error text.
- The library asks a `Credentials` object for each connection, so Matrix can supply its own identity.

Skymote, stage A: the existing owner token.

Skymote, stage B: `acp-cli servers login skymote`.

1. The CLI creates a key pair and starts a short-lived, single-use pairing with its public key.
2. The browser opens Skymote, which signs the owner in as a Cardea v4 application (PAR, state, nonce, PKCE).
3. The owner sees the device name and a matching code, and approves this device. The code is only for comparison.
4. Only the CLI that holds the private key can collect the credential: a short-lived access token and a rotating refresh
   token. Skymote stores hashes.

A connection is bound to its device, the device's generation and the token's expiry. Skymote checks them when it wakes and for
each request. Revoking a device closes its sockets and stops its updates. When stage B is live, the owner token is removed, so
it cannot bypass revocation. Stage B is an access control change and needs separate approval before it is deployed.

## 8. Skymote server

- New route `/acp`, WebSocket only. The Worker authenticates, then hands the socket to a **Connection** Durable Object, one
  per socket.
- The TypeScript SDK keeps connection state in memory, so it cannot survive hibernation. Skymote uses the SDK's schema types
  and its own small dispatcher. What it negotiated and which sessions are open is attached to the socket; the object stores nothing.
- A subscription lives as long as its socket, also while both objects sleep. It is removed when the socket closes or when a
  delivery finds the connection gone. There is no expiry timer.
- Several clients may be live on one session. The Session object puts prompts in order and sends updates to all of them.
  Cancel and close stop the shared work, and the UI says so.

What ACP needed there. Skymote's own design says how it is built:

| ACP v2 | Work in Skymote |
| --- | --- |
| `session/new` | Create without a prompt. Schedule an early expiry at once; the first inserted prompt changes it to the normal one |
| Working directory | A virtual workspace: `/` is the default. Store the path per session, use it, filter by it, refuse others |
| `session/prompt` | Answer only after the message is inserted, with its message ID. `submit` returns earlier, so the insertion must be observed |
| `idempotencyKey` | A lookup before the quota check, for the whole key (REST cuts at 100 characters), kept as long as the message; concurrent retries share one outcome |
| Prompt content | Accept `text` and `resource_link`, keep links for replay, never fetch them, refuse other blocks |
| `session/resume` | Subscribe and take the history's end in one step, replay in order up to it, then send what was held back |
| Messages and tools | Stable IDs from Pi's records. The final entry updates the same message as `partial`; a result belongs to its call |
| State | Send `running`. Tell user cancel, used-up quota, failure and normal end apart. Cancel also drops held prompts |
| `session/close`, `session/delete` | One closing path across all connections: stop work, answer pending requests, send the final state, then delete |
| `session/list`, `session/set_title` | RFC 3339 times, cursor errors, return the title as stored |
| Pin | No ACP equivalent. A Skymote extension method, offered as a capability |

The REST routes and the current script are removed only when `acp-cli` covers them, including pin and unpin.

## 9. Stages

| Stage | Content | Done when |
| --- | --- | --- |
| 1 | Core, fake backend, session view, composer | Performance gates pass; recorded sessions replay identically; CJK, resize, tmux and SSH checks pass |
| 2 | ACP v2 over stdio, saved servers and picker, permissions, elicitation | Two different real agents work, and several processes change the configuration at once without losing a change |
| 3 | WebSocket; credential store; Skymote `/acp` with the owner token | Two processes change credentials at once without losing a change. A dropped connection never doubles a prompt, and an uncertain one is shown; replay across a page border loses nothing; updates arrive after both objects slept |
| 4 | Remaining baseline, headless commands | Every row of section 5 is checked against Codex and Grok Build |
| 5 | Skymote stage B login | Separate security review; a revoked device is refused |
| 6 | Matrix backend, in the Matrix repository | Matrix uses the library without a change to ACP code |

Stage 2 was checked with the real programs of `codex-acp` and `claude-agent-acp`, but with a scripted model behind them, because
neither was logged in on the machine: edit, permission, command, end of the turn, list and resume. `just try-agent` repeats this
with a real model.

Stage 3 was checked with a real Skymote in `wrangler dev`, with the scripted model of its tests, through a network that is cut on
purpose: 70 turns, one connection lost before a prompt arrived and one after, a second client that reads the history, one
that reads more than a megabyte, and a prompt after both objects slept. `just try-skymote <checkout>` repeats this. The keychain of macOS is only compiled, not tried.

Stage 4 was checked in a PTY with the agent of the tests, against the other two as section 5.1 says, and with the real programs of
`codex-acp` and `claude-agent-acp` with a scripted model behind them: an image, another title, a copy, going back, going on from
there, and deleting. Codex refuses to delete a session that has a copy. The clipboard of macOS is only compiled.

## 10. What was proved first

Before stage 3 was built, these were open:

1. Pi Durable reports which inserted message belongs to which submission, also for a held prompt and after a restart. So
   Skymote does not have to hold prompts itself.
2. It remembers an `operationId` as long as the session, because it never deletes the records. So a server that keeps prompts
   may say so with `"skymote/keepsPrompts": true` in the `_meta` of its session capabilities, and the client then repeats an
   uncertain prompt by itself.
3. A Connection object that sleeps still receives and forwards an update.
