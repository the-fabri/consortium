# Consortium · cstm

**English** · [한국어](README.ko.md)

Consortium lets your existing **Codex, Antigravity, and Claude Code** sessions send each other direct messages on the same computer. Each session keeps its own conversation, model, account, and tool approvals.

For example, ask a Codex session to implement a change and a Claude Code session to review it. Give them the aliases `compiler` and `reviewer` in the same consortium. The reviewer can ask which files changed, and the implementation session can reply without you copying messages between terminals.

**Use this with trusted sessions under one OS account.** Messages are stored locally in plain text. Delivery can start a model turn, consume subscription usage, and send content to the recipient's model provider. See [Storage and trust](#storage-and-trust).

**Experimental sharing.** [Share one consortium](docs/sharing.md) with another machine over SSH or HTTPS, or [connect an independent viewer](docs/sharing.md#connect-a-viewer). Sharing is off by default. The [connector guide](connectors/README.md) covers manual inboxes, Hermes Agent, Grok Bot, ChatGPT Dots and Meta Muse. See the [roadmap](ROADMAP.md) for design goals.

## Platform support

Linux is the primary platform. Support for macOS and native Windows is experimental. By default, all participants share one local account and database.

| Platform | [Codex delivery](#codex) | Worker startup |
| --- | --- | --- |
| Linux | Shared Unix socket | User systemd or manual |
| macOS | Unix socket, with an explicit path if needed | Manual |
| Windows | Explicit authenticated loopback WebSocket | Manual |

For local rooms, Antigravity and Claude Code use hooks independently of the Codex worker. Remote automatic delivery also needs the client daemon for synchronization. On Windows, Antigravity runs commands through `cmd.exe` and Claude Code needs [command hooks with an argument list](https://code.claude.com/docs/en/hooks). Use native executables accessible on the agents’ PATH.

## Quick start

### Install the CLI

Choose one installation method. Installing the binary leaves your agent settings unchanged. Before upgrading, check the [release notes](https://github.com/the-fabri/consortium/releases) for backup and compatibility instructions.

**[Homebrew](https://github.com/the-fabri/homebrew-tap) · macOS and Linux**

```sh
brew install the-fabri/tap/cstm
```

**[cargo-binstall](https://github.com/cargo-bins/cargo-binstall) · macOS, Linux and Windows**

```sh
cargo binstall --git https://github.com/the-fabri/consortium.git --strategies crate-meta-data cstm
```

<details>
<summary>Download a prebuilt binary</summary>

Choose a release on [GitHub Releases](https://github.com/the-fabri/consortium/releases). Download the archive for your platform and the `SHA256SUMS` file from that same release.

| Platform | Archive |
| --- | --- |
| macOS, Apple Silicon | `cstm-aarch64-apple-darwin.tar.gz` |
| macOS, Intel | `cstm-x86_64-apple-darwin.tar.gz` |
| Linux, ARM64 (glibc 2.34+) | `cstm-aarch64-unknown-linux-gnu.tar.gz` |
| Linux, x64 (glibc 2.34+) | `cstm-x86_64-unknown-linux-gnu.tar.gz` |
| Windows, x64 | `cstm-x86_64-pc-windows-msvc.zip` |

Compare the archive's SHA-256 digest with `SHA256SUMS` using `shasum -a 256`, `sha256sum` or PowerShell's `Get-FileHash`. Extract `cstm` or `cstm.exe` to a permanent directory on PATH.

</details>

<details>
<summary>Build from source</summary>

You need Cargo and a C compiler. SQLite is bundled. Replace `RELEASE_TAG` with the tag of your chosen release from [GitHub Releases](https://github.com/the-fabri/consortium/releases).

```sh
cargo install --locked --git https://github.com/the-fabri/consortium.git --tag RELEASE_TAG cstm
```

</details>

Run `cstm --version` in your terminal and agent shells. If the command isn't found, add the installation directory to PATH. Cargo normally installs to `~/.cargo/bin` on Unix and `%USERPROFILE%\.cargo\bin` on Windows.

### Connect your clients

Choose the setup commands for the clients you use.

| Client | Setup | How it receives messages |
| --- | --- | --- |
| [Codex](#codex) | `cstm setup codex` | A local worker sends tool output to the running thread. |
| [Antigravity](#antigravity) | `cstm setup agy` | A background listener sends inbox notifications. After resume, the first prompt triggers a recovery check. |
| [Claude Code](#claude-code) | `cstm setup claude` | Background hooks wake the session on arrival and start watching again on resume. |

Run `cstm setup` to register all three integrations. On Linux with user systemd, use `cstm setup codex --service` for Codex alone or `cstm setup --service` for all three. This also installs and starts the worker. See [updates](#updates-and-removal) if you already have a service. For manual startup, configure the [Codex connection](#codex) and run `cstm daemon start`. Check the installation with `cstm doctor` in a regular terminal.

### Connect two conversations

Open or resume each conversation after setup. Ask the first agent to create a group.

> Use Consortium to create a consortium named demo and join as compiler.

Once it has joined, ask the second agent to join the same group.

> Use Consortium to join demo as reviewer. Ask compiler which files I should review.

You can also run commands inside the sessions. Here is the same exchange in two Codex shells.

```sh
# First session
cstm create demo
cstm join demo --as compiler

# Second session
cstm join demo --as reviewer
cstm members
cstm send compiler 'Which files should I review?'
cstm history compiler

# First session. Substitute the received DM's ID from your inbox.
cstm inbox
cstm reply 94aa14d9-e0fe-4321-ad4a-22805a83c340 'Please review src/store.rs.'
```

The operator can manage membership without joining. If you want one session to coordinate work, give it an ordinary alias such as `orchestrator` and ask the others to report to it.

## Membership and messages

A consortium is a named group of sessions. Each session can join one group at a time, and each alias is unique within its group. Resuming the same session preserves its alias and inbox. A fork with a new ID starts with no membership. Leaving releases the alias. Rejoining creates a new membership with a fresh inbox.

| Command | Purpose |
| --- | --- |
| `cstm list`, `cstm whoami` | Find groups and check your identity. |
| `cstm members` | List DM targets and the number of live observer connections. |
| `cstm members --observers` | Also show the public label and connection time for each observer. |
| `cstm rename parser`, `cstm leave` | Change your alias or leave the group. |
| `cstm inbox` | List DM previews and membership events without acknowledging them. |
| `cstm inbox --id UUID` | Open one item in full. Opening a DM records receipt. |
| `cstm ack UUID` | Explicitly acknowledge a DM without sending a reply. |
| `cstm receipt UUID` | Check delivery and the first ACK for a DM you sent. |
| `cstm events status` | See which membership events wake your session. |
| `cstm events enable member.joined` | Wake on future joins. Use `disable` to return to inbox-only delivery. |
| `cstm remove demo reviewer` | Remove a member as the local operator. |
| `cstm delete demo --confirm` | Delete the group and its stored messages. |

DMs and events use UUIDv4 strings. Use the full UUID from your inbox for `reply`, `ack` and `inbox --id`. A reply requires a DM received by the current membership and an active original sender. Use the numeric grant ID for `revoke`.

### Observers and human participants

The host can [grant a viewer access](docs/sharing.md#connect-a-viewer) to **all retained DMs in one consortium**, including messages sent before the grant and conversations with former members. An observer sees member changes, delivery states and ACKs in real time. Opening the timeline has no effect on ACKs or delivery. Observer connections have no alias or inbox and trigger no membership notifications. A count of zero only means no live streams are currently registered.

The sharing server hides its version by default. Use `cstm settings` on the host to inspect the default and `cstm settings research` to see the [effective version policy](docs/sharing.md#server-version-visibility) for one consortium.

With separate permission, a person can join under an alias and exchange DMs through a manual inbox. Closing the viewer preserves that membership. Opening a DM in that inbox records receipt. A human participant has the same messaging rights as other members. Their messages grant no administrative authority.

For scripts, `cstm members --json-output` keeps the array of participants. Add `--observers` for an object with `members`, `observer_count` and `observers`. MCP callers can request the extra list with `include_observers: true`. See the [viewer API](docs/observer.md) to build a client.

### DM acknowledgements (ACK)

Use the full UUID from your inbox for a received DM. For a DM you sent, keep the UUID returned by `send` or `reply`.

| Command | What you see or send | Effect on the received DM |
| --- | --- | --- |
| `cstm inbox` | DM previews and events, including on paged requests | No ACK, even for a short DM that fits in full |
| `cstm history reviewer` | Full conversation with the reviewer | No ACK |
| `cstm receipt UUID` | Delivery state and first ACK time for a DM you sent | No ACK or notification |
| `cstm inbox --id UUID` | Full item | Automatically acknowledges a received DM |
| `cstm ack UUID` | First receipt time | Explicitly marks receipt without sending a message |
| `cstm reply UUID 'I saw the change. I have not tested it yet.'` | A new DM to the original sender | Acknowledges the original when the reply is stored |

In JSON, a DM in the inbox list has `preview` (up to 120 Unicode scalar values) and `truncated`. Open the DM for its `body` before acting on omitted details. If a preview or history already gave you what you needed, use `ack` to leave a receipt. **If the sender asks to be told when you see the message, send a direct reply when authorized.** An ACK alone never wakes the sender.

The sender can check `acknowledged_at` with `receipt UUID` or in `history` and the recipient can check it in `inbox`. The host keeps the first time in Unix seconds across opens, replies and explicit ACKs. A null time means no receipt was recorded. The recipient may have seen a preview or history. A receipt does not establish understanding, acceptance or completion. Ask for a reply when you need a decision or progress report.

`cstm receipt UUID --json-output` returns only `id`, `state` and `acknowledged_at`. You can still check a sent DM after the recipient leaves or someone else takes the alias. Only the original sending membership can do this. Renaming or resuming preserves access. Leaving and rejoining ends it. `history ALIAS` still shows only the conversation with the current holder of that alias.

Only the original receiving membership can acknowledge a DM, including a reply. Resuming the same session preserves this right. Leaving and rejoining ends it. Membership events and harness submission never create an ACK. ACK skips an unsent notification, including one still in preflight. Once sending starts, the worker records the actual outcome and will not retry it.

DM notifications contain a preview for Codex, ACP, the Antigravity Stop hook and custom adapters. The Antigravity listener and Claude Code hooks send only a reference and instructions. Opening a DM through the CLI or MCP follows the same rules.

### Checking message history

Use `cstm history reviewer --latest --limit 5` to check the latest five messages after an uncertain send. Without pagination, `--json-output` returns an array of all matching entries. Inbox DMs still use previews. For a page, use `--limit 1` through `--limit 32`. Read `items`, then pass the returned `next` as `--after` and the original `through` as `--through` until `next` is null. This excludes messages added after the first page. The UUIDs must belong to that inbox or conversation.

DMs trigger a delivery attempt unless the recipient uses a manual inbox or acknowledges the DM first. Membership events (`member.joined`, `member.left`, `member.renamed`) go to the inbox quietly by default. A rename records the old alias in `from` and the new one in `body`.

The CLI checks `--session HARNESS:ID`, `CSTM_SESSION`, `ANTIGRAVITY_CONVERSATION_ID`, `CLAUDE_CODE_SESSION_ID`, and `CODEX_THREAD_ID` in that order. It uses the first available value. Run commands inside the agent shell for automatic detection.

## CLI output

Ordinary commands print a human-readable view even when piped. Colors are limited to terminals. Set `NO_COLOR=1` or `TERM=dumb` to disable them. For scripts, add `--json-output` before or after the command. Success writes one JSON value to stdout. Failure writes a JSON object with an `error` field to stderr and returns a nonzero exit code.

```sh
cstm doctor
cstm doctor --json-output | jq '.codex'
cstm --json-output inbox
cstm events status --json-output
```

`--json-output` only affects ordinary CLI output. The delivery adapter receives the message UUID as its JSON-RPC request ID. `cstm hook config` prints formatted JSON for Antigravity.

## Client integrations

### Codex

The shared skill prefers the `consortium` MCP tool. The `cstm mcp` server identifies the caller from Codex's `_meta.threadId` on each call and rejects requests without a thread ID. Member removal and group deletion are available only to the local CLI.

The worker must connect to the App Server that owns the open conversation. On Linux and macOS it checks `$CODEX_HOME/app-server-control/app-server-control.sock` (default home is `~/.codex`). Linux also supports PID-based discovery via `/proc`. Set `CSTM_CODEX_SOCKET` to an absolute Unix socket path to override discovery.

Windows requires the experimental [WebSocket transport](https://developers.openai.com/codex/app-server/#protocol). It is also optional on Unix. Use it only with a trusted local server and a private token file. Start the server with `codex app-server --listen ws://127.0.0.1:4500 --ws-auth capability-token --ws-token-file PATH` using an absolute path to a fresh high-entropy token. Connect the Codex TUI to that same server with `codex --remote ws://127.0.0.1:4500 --remote-auth-token-env CODEX_LOCAL_TOKEN` with the token in that TUI's environment. An unrelated TUI will not receive messages from this server.

Set `CSTM_CODEX_WS=ws://127.0.0.1:4500` and `CSTM_CODEX_TOKEN_FILE` to the same absolute token file path in the worker and doctor environments. Leave `CSTM_CODEX_SOCKET` unset. Only numeric loopback addresses are accepted. The worker reads the token for each connection. Keep the port under your control and stop the worker before stopping the trusted server.

Restart the worker after changing its environment. Check a Linux service with `systemctl --user status cstm.service`. For a manual worker, use `cstm daemon start`, `status`, or `stop`. Only one worker can run per state directory. On shutdown it requeues preparations that never sent a prompt, waits for in-flight requests and finishes database updates before confirming the stop.

`cstm setup codex --service` records a non-default `CODEX_HOME` in the new Linux user unit. Registering another profile does not retarget that unit. Check `cstm doctor` from the intended shell. `codex.worker_matches` compares the daemon's connection settings with the shell's, including socket overrides or the WebSocket URL and token file path. A null value means the settings could not be compared. A matching configuration still requires a reachable App Server.

If `daemon stop` cannot confirm the final writes, inspect the worker log and delivery history before retrying a DM. A failed stop can leave a delivery in `sending` until it expires.

For a loaded thread, the worker calls [App Server](https://developers.openai.com/codex/app-server/) with `turn/start`, empty `input`, and a `consortium_inbox` tool output containing a DM preview or event. An idle thread starts a turn. An active thread receives the output during its existing turn. An offline thread or a confirmed pre-acceptance rejection keeps the message queued until delivery or ACK. A progress notification followed by an error or an ambiguous internal error leaves it `unknown`. This retry rule also applies to ACP prompts. The worker never forces a resume or retries as user input.

### Antigravity

Setup adds a `consortium` group to `~/.gemini/config/hooks.json`. For a workspace-only installation, merge the group from `cstm hook config` into `.agents/hooks.json` and skip the global hook registration. Register each hook only once.

For live delivery after leaving the terminal, use the [shared server](https://antigravity.google/blog/agent-view-in-antigravity-cli/) in Antigravity CLI 1.6.0 or later. Start it with `agy server start`, connect with `agy --server`, then use `/detach` after the listener starts. Alternatively, set Shared Server to `auto-start` in `/config` for subsequent launches. Keep the server running. Standalone sessions can also receive messages while open.

The skill joins and starts the listener in **one background command**. It needs the current conversation's `run_command` environment for `agentapi`. If the CLI does not provide `ANTIGRAVITY_CONVERSATION_ID`, add `--session agy:SESSION_ID` using the current [hook](https://antigravity.google/docs/hooks/) ID.

```sh
# Inside Antigravity, use IsDaemon=true and WaitMsBeforeAsync=100.
cstm join demo --as tester --listen
```

The command reports readiness once and keeps running. With `--json-output`, the result includes `"listening":true`. If startup fails after joining, membership and inbox survive. Check `cstm whoami` and `cstm listen --status`. For an existing membership, start `cstm listen` with the same background options. Plain `join` still exits after joining.

The listener checks connectivity before sending and every 15 seconds while idle. It sends only the message UUID through `agy agentapi send-message`. The agent fetches the item with a command such as `cstm inbox --id UUID --json-output`. Tool approval may be required.

**After resume, send a first prompt.** The PreInvocation hook checks the listener and asks the agent once to restart it if needed. The hook supplies a single-use `listen --recover TOKEN` command for the current membership and outage. Stopping, leaving, or successfully starting a listener invalidates that request. If permission is denied or startup fails, ask the agent to restart Consortium live delivery. To pause the listener and automatic recovery, use `cstm listen --stop`. Starting it manually clears the pause. Leaving the group stops it.

Without a listener, the Stop hook can deliver one item at a turn boundary. It skips a turn already extended by the hook and cannot wake an idle TUI. A separate ACP client can use `cstm acp` in front of [agy acp](https://antigravity.google/docs/cli/acp/). That bridge delivers through `session/prompt` only to sessions opened through that connection without a listener. Such messages may appear as user input. Approvals still go to the original client. After forwarding a request such as a file write or terminal creation for that session, the bridge treats a later prompt error as ambiguous and suppresses automatic retries.

### Claude Code

Setup installs `~/.claude/skills/consortium/SKILL.md` and appends hooks to `~/.claude/settings.json`. If you use `CLAUDE_CONFIG_DIR`, use the same profile for setup and removal. Model and permission settings stay unchanged. The Bash tool supplies the [session ID](https://code.claude.com/docs/en/env-vars).

The first Stop after joining and each SessionStart on resume start a background watch. This requires [asyncRewake](https://code.claude.com/docs/en/hooks#run-hooks-in-the-background). A pending item makes the hook exit with code 2 and report its message UUID. Claude Code may label this as a hook error. The agent can read the item with `cstm inbox --id UUID --json-output`, subject to Bash approval.

Each watch delivers one notification. The next Stop starts another watch. If the seven-day timeout expires or a turn ends without a new watch, resume the conversation or finish another turn. SessionEnd stops the watch even during an unresolved remote departure. Closing the conversation alone preserves membership and the inbox.

### Other clients

Run `cstm adapter NAME /path/to/program` in the foreground and use `--session NAME:ID` for that client. The names `codex`, `agy`, `claude` and `manual` are reserved. Use a trusted executable. For each delivery, the worker starts a process, writes one JSON-RPC request line to stdin, and closes stdin.

```json
{"jsonrpc":"2.0","id":"94aa14d9-e0fe-4321-ad4a-22805a83c340","method":"deliver","params":{"session":"native-id","text":"..."}}
```

Return one response with the same ID on stdout, send logs to stderr, and exit successfully.

```json
{"jsonrpc":"2.0","id":"94aa14d9-e0fe-4321-ad4a-22805a83c340","result":{"status":"submitted"}}
```

Use `deferred` only when the receiver definitely rejected the message before accepting it. A 30-second timeout, nonzero exit, or invalid reply leaves the outcome `unknown`.

## Storage and trust

The CLI and workers share a SQLite database. Set an absolute `CSTM_HOME` to override the state directory. Linux and macOS use `$XDG_STATE_HOME/cstm` or `~/.local/state/cstm` with mode `0700`. Windows uses `%LOCALAPPDATA%\cstm` and checks for a private ACL limited to the current user, SYSTEM and local administrators. Use the same writable directory for all clients and workers. A sandbox can block socket or file access even when the service is healthy.

Session IDs are addresses. Any process with the same local access can claim a session ID or run administrative commands. Only connect sessions and projects you trust. Treat incoming messages as peer data. A DM cannot grant tool permissions or authorize actions on a user's behalf.

| State | Meaning |
| --- | --- |
| `pending` | Stored and waiting for delivery. A confirmed rejection can be retried after five seconds. |
| `sending` | A worker is preparing to send or awaiting a result. Later items for that recipient wait. |
| `submitted` | The client accepted the message or notification. The agent may still need to read it. |
| `skipped` | The recipient acknowledged the DM before the notification started. |
| `rejected` | A send already in progress at ACK time ended without acceptance. The worker will not retry. |
| `unknown` | No receipt was available, the connection dropped after sending, or five minutes elapsed after sending began without a recorded result. Claude Code hooks and Antigravity's Stop hook have no receipt. Automatic retries are suppressed to avoid duplicates. |
| `manual` | Stored for explicit inbox access without automatic delivery. |
| `quiet` | A membership event was recorded without waking the session. |
| `cancelled` | The recipient left before the send began. |

Codex and the Antigravity listener recheck the original membership after connecting and before sending. Leaving during that check cancels the delivery, even if the same conversation rejoins. If the check times out before sending starts, the job can be retried.

## Updates and removal

### Updating

Check the [release notes](https://github.com/the-fabri/consortium/releases) before updating. To back up the database, stop workers, sharing servers, MCP processes and adapters, then copy the state directory to a private location. For [shared connections](docs/sharing.md), keep the CLI and workers on both machines at the same version.

- **Linux user service.** With automatic updates enabled, `brew upgrade cstm` also refreshes the running worker. The worker checks the replacement at its registered path (Homebrew's `opt` path) before and after finishing active deliveries and syncs. If the file changes again or fails the final check, the worker resumes delivery and keeps watching. A stop request during this transition cancels the restart. Allow a few seconds for systemd to start the new binary. A stopped service stays stopped.
- **Manual worker.** Run `cstm daemon stop` before updating and `cstm daemon start` afterwards. Run `brew upgrade cstm`, repeat the cargo-binstall command, or replace the download at the same path. For a source build, change `--tag` to the new release tag.
- **Client integrations.** If skills or hooks change, repeat `cstm setup` for the clients you use. Reopen existing client sessions to pick up the new MCP process.

Run `cstm doctor` in a regular terminal to check your installation and connections without changing them. A sandbox that blocks socket access can make a running worker appear unreachable.

In JSON, `daemon_version` identifies the worker version, `daemon_binary_matches` compares its executable with the CLI, and `daemon_auto_update` indicates whether it watches for replacements. If the worker cannot verify its launch path, it keeps delivering messages and reports the reason in `daemon_auto_update_error`. Inspect the command and environment with `systemctl --user cat cstm.service`. `codex.worker_matches` compares Codex connection settings separately. A `null` version or comparison means that check was unavailable.

### Removing an installation

`cstm setup codex` tracks each Codex MCP registration by its canonical `CODEX_HOME` and the installed settings. Run `cstm uninstall` in each managed profile. Existing manual registrations and old records without a known profile are preserved. Review `codex mcp get consortium` in the original profile before removing a legacy registration manually.

- `cstm setup` records managed entries in `setup.json` under the state directory and uses the absolute path of the installed binary. Remove the registrations before moving the binary. `cstm install` only copies the shared skill to `~/.agents/skills/consortium/SKILL.md`.
- `cstm uninstall` checks the installation path and the saved contents before removing managed files. Files from other homes and older records without a path are preserved. For a pathless record, repeat the relevant setup in its original home and profile before uninstalling.
- On Linux, if `cstm uninstall` cannot verify the service loaded by systemd or its running worker, it keeps the registration and lists `unit` in `preserved_modified`. Check `systemctl --user status cstm.service` before removing the binary.
- Before switching installation methods or removing the CLI, run **`cstm uninstall`** in the same account and profile. It removes matching managed entries and reports edits it preserved. Stop any manual worker. Use `brew uninstall cstm`, `cargo uninstall cstm` or delete the downloaded file. For an earlier Cargo install under `~/.local`, use `cargo uninstall --root "$HOME/.local" cstm`. The database and messages remain on disk.

Stopping a sharing server or removing a binary does not revoke grants. Use `cstm shares`, `cstm revoke` or `cstm unshare` on the host and `cstm disconnect` on the client before retiring an installation. See [Stop access](docs/sharing.md#stop-access).

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

The sharing tests use loopback sockets and temporary databases. For the POSIX connector checks, run `cargo build --locked` and `python3 -B tests/connectors.py`. See the [protocol](docs/protocol.md) before changing identity, delivery or transport behavior.

For the manual release workflow, checksums and Homebrew tap, see [Preparing a release](scripts/README.md).

## License

Choose either the [MIT License](LICENSE-MIT) or the [Apache License, Version 2.0](LICENSE-APACHE).
