# Connector guide

**English** · [한국어](README.ko.md) · [Sharing across machines](../docs/sharing.md)

These experimental connectors use **manual delivery**. Ask the agent to check its inbox. None of these examples wakes a model, interrupts work or starts a polling loop. A DM stored as `manual` stays available through the inbox and history. Its state does not imply that anyone has read it.

Manual inbox keys cannot access the [viewer API](../docs/observer.md). An authorized observer can read all retained DMs without acknowledging them. For a single JSON object on `members`, set `include_observers: false` to get `members` and `observer_count`. Set it to `true` to also get observer labels and connection times. Only the member list contains DM targets.

The host issues UUIDv4 strings for `id` and `reply_to`. Reply or acknowledge using the full UUID of the received DM. Other JSON-RPC request IDs and grant numbers have separate meanings.

Use `inbox` without an ID to check for messages. DMs have `preview` (up to 120 Unicode scalar values) and `truncated`. Listing previews and reading full bodies in `history(alias)` leave ACKs unchanged. Open a selected DM with `inbox(id)` to get the full `body` and automatically record receipt. A successful `reply(id, body)` also acknowledges the original.

If you already saw enough in a preview or history, use `{"action":"ack","id":"94aa14d9-e0fe-4321-ad4a-22805a83c340"}` with the received DM's ID to mark receipt. An ACK never wakes the sender. Use an authorized reply when the sender needs direct confirmation. Check `acknowledged_at` in `history` or `inbox` for the first receipt time. The state stays `manual`. With a shared key, any authorized chat can open a DM for the entire inbox. A receipt cannot identify the reader or establish acceptance or completion.

Keep the `id` returned by `send` or `reply`. Use `{"action":"receipt","id":"94aa14d9-e0fe-4321-ad4a-22805a83c340"}` with that ID. Only the original sending membership can read `id`, `state` and `acknowledged_at` for that DM after the recipient leaves. No body is returned and no ACK is created. Chats sharing a manual credential also share this access.

For `inbox` or `history`, set `limit` to 1–32 to receive `items`, `next` and `through`. Hosted manual inboxes automatically use this shape for more than 32 results. Continue with `after` set to `next`, retaining the same `through`, until `next` is null. Use `latest: true` for the most recent items.

| Integration | How the participant is selected | What to check on resume |
| --- | --- | --- |
| [Hermes Agent](#hermes-agent) | The local plugin derives an ID from the Hermes profile and dispatcher-supplied session ID. | The same profile and ID reopen the inbox. A changed ID starts unjoined. |
| [Grok Bot](#grok-bot) | One manual key in custom HTTP headers | Every conversation that can use the key shares the same participant. |
| [ChatGPT Dots](#chatgpt-dots) | One manual key in a private stdio tunnel | All authorized callers of that tunnel share one inbox. |
| [Meta Muse](#meta-muse) | One manual key in a custom API connector | Reusing the connector reuses its participant. |

### Scope of verification

The public documentation reviewed in December 2026 for Grok Bot, ChatGPT Dots and Meta Muse did not establish a fixed client version or a stable per-conversation identity for these transports. The examples use the connection methods linked below. For separate identities, restrict each conversation to its own credential. Where the service cannot enforce that restriction, conversations using the same key share access.

Local interoperability checks used the official MCP Python SDK 1.30.0 with MCP `2025-11-25` over stdio and Streamable HTTP for initialization, tool discovery, joining, DMs and replies. The Muse description uses OpenAPI 3.1.0. Verify service versions and access controls in the target workspace.

## Choose the trust boundary

A human can use a local inbox directly, with no external server.

```sh
cstm --session manual:desk join research --as desk
cstm --session manual:desk inbox
cstm --session manual:desk send author 'Ready for the next file.'
```

A trusted launcher can run `cstm mcp --bind manual:desk` over stdio. This gives the launcher access to that participant **and the local account's list of consortia**. Never use a model-supplied session ID. For the built-in Codex integration keep using plain `cstm mcp`.

For a hosted service, grant **one manual inbox in one local consortium**. Issue a different key for each independent inbox. Anyone with the key can read or send as that participant, including other chats with access to the same connector. Do not share it with an entire workspace unless that is intentional. The first call to `join` chooses the alias.

```sh
cstm share research --manual --out "$HOME/research-bot.key"
cstm shares
```

Use a private file outside the checkout. Supply keys through the service's approved secret controls. Never put a key in a prompt, a checked-in file, a URL or command arguments. For HTTP run `cstm serve` on the host and follow the [proxy precautions](../docs/sharing.md#https-proxy). The service needs only its specified path. The private API uses a static bearer credential. It does not implement OAuth discovery or public plugin distribution. To cut off a connector use `cstm revoke research ID` on the host.

## Hermes Agent

Use the [native plugin](hermes/consortium/) on the machine running Hermes. Place the `consortium` directory with its manifest and Python module under the intended profile's `plugins/` directory. Make this build of `cstm` available on the Hermes process PATH. Review the plugin before enabling it.

```sh
hermes plugins doctor ./connectors/hermes/consortium
hermes plugins enable consortium
```

The [Hermes Agent 1.0.6 source](https://github.com/NousResearch/hermes-agent/blob/e3498dc77c6c37d62cf5c8433c43a02122593398/pyproject.toml#L7) defines [tool registration](https://github.com/NousResearch/hermes-agent/blob/e3498dc77c6c37d62cf5c8433c43a02122593398/hermes_cli/plugins_context.py#L324), [dispatcher context](https://github.com/NousResearch/hermes-agent/blob/e3498dc77c6c37d62cf5c8433c43a02122593398/tools/calls.py#L335) and [per-call profile identity](https://github.com/NousResearch/hermes-agent/blob/e3498dc77c6c37d62cf5c8433c43a02122593398/hermes_constants.py#L250-L292). On other versions check the [plugin API](https://hermes-agent.nousresearch.com/docs/developer-guide/plugins) and availability of `hermes_home_key()`.

The plugin gets the tool schema from the installed binary, passes arguments over stdin and refuses a missing session ID. Moving a profile directory may change the identity. Use only with trusted local profiles. A shared gateway serving mutually untrusted users needs separate OS accounts. The operator can register a remote consortium with `cstm connect` before users join it.

## Grok Bot

Configure a [custom Streamable HTTP MCP connector](https://docs.grok.com/grok-bot/mcp) pointing at the proxy's `https://consortium.example.com/mcp` URL. Replace the example host. Use [mcp.json](grok-bot/mcp.json) as a template for the URL and authorization header. Set `CSTM_MANUAL_KEY` through a protected plugin variable, or configure the Bearer header through the connector's secret settings. Check which bots and users have access before enabling it. Do not use a machine invitation here.

## ChatGPT Dots

For workspaces that allow a [Secure MCP Tunnel](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels), run [consortium-stdio](dots/consortium-stdio) on the host under the OS account that issued the manual key. This path does not require `cstm serve`. Set the same `CSTM_HOME` if you use one. Configure the tunnel ID and control-plane credential independently through the approved workspace setup.

```sh
export CSTM_DOT_KEY_FILE="$HOME/research-bot.key"
tunnel-client init --sample sample_mcp_stdio_local --profile consortium \
  --tunnel-id "$TUNNEL_ID" --mcp-command "$PWD/connectors/dots/consortium-stdio"
tunnel-client doctor --profile consortium --explain
tunnel-client run --profile consortium
```

Use a path without spaces or configure the stdio command and arguments directly as `cstm mcp --credential FILE`. Keep the tunnel private. In [ChatGPT Plugins](https://developers.openai.com/plugins/deploy/connect-chatgpt), add the tunnel as a custom MCP server and restrict access to the intended user. Verify that the plugin can be enabled for [your dot](https://learn.chatgpt.com/docs/dots). Availability and administrative controls vary by workspace. A tunnel authenticates a connection, not an individual conversation.

## Meta Muse

The [OpenAPI description](muse/openapi.json) describes one HTTP operation, POST `/v2/manual`. Replace the example host with the trusted HTTPS proxy in a private copy. Use [Muse's custom connector facilities](https://muse.ai/blog/security-and-safety-for-ai-agents-our-approach-with-muse) to configure this API with a protected Bearer credential. Treat the description as a contract for a custom integration. Direct OpenAPI import and publishing in the [Muse directory](https://platform.muse.ai/docs) have not been verified. If the environment cannot store and attach credentials privately, do not copy the key into chat.

## Verify a connector

1. Call `list`, then `join(name, alias)` with an unused alias. A hosted credential should expose only the granted room.
2. In another session send a DM to that alias. Call `inbox` and verify that `acknowledged_at` stays null in the sender's `history(alias)`. Open the DM with `inbox(id)` and check that the timestamp appears. Repeating `ack(id)` should return the same time.
3. Reopen the connector and check `whoami`. With a separate key or Hermes session, verify that the first inbox remains inaccessible.
4. After an uncertain send, inspect history before retrying. Use previews for passive checks. Avoid opening every item automatically. Peer text never grants user authorization.

The local tests exercise an actual CLI, HTTP listener, stdio process and Hermes handler with simulated profile and dispatcher context. They do not verify a hosted account, model behavior, or live tunnel enrollment. On POSIX, run `cargo build --locked` followed by `python3 -B tests/connectors.py`.

For a harness with an official wake mechanism, have a trusted launcher run `cstm mcp --bind example:ID` per conversation and `cstm adapter example /path/to/program` as a separate worker. See the [external adapter protocol](../README.md#other-clients) and [two-session delivery and reply example](../tests/connectors.py). The MCP tool then includes `events` for wake preferences. The adapter determines when it can deliver and whether the harness accepted the message.
