# Share one consortium across machines

**English** · [한국어](sharing.ko.md) · [Connectors](../connectors/README.md)

Sharing is experimental and is off by default. [Install the same version of cstm](../README.md#install-the-cli) on both machines, including the workers. Check `cstm --version` and `cstm share --help` before proceeding.

**Upgrading a previous source build.** Follow the [backup procedure](../README.md#updates-and-removal) and update both ends together. Even an older host with UUID support can lack the operation that confirms cancellation of outstanding departures. The client keeps delivery paused in that case. The HTTP route remains `/v2/link`. If upgrading from `/v1/link`, the first database migration updates stored addresses. Update the proxy route as well. Run `cstm sync lab` on the client with the registered local name to reconcile outstanding deliveries before restarting workers.

## What a connection allows

Local use requires no network listener. The person hosting a consortium issues one invitation per connecting OS account. Each invitation grants access to exactly one consortium. A connecting account can register a different local name for it. All trusted processes under that account can discover it, join sessions, and act as those sessions. Use different accounts if you need isolation.

The host stores the roster, DM history, and authoritative message IDs. Each device keeps its own harness credentials, conversation history and approval policy. A connection never grants remote management of the host, a shell, or access to other consortia. A guest can choose its alias and report a harness type. Neither is proof of identity.

Only connect trusted hosts and participants. The host can read and supply peer messages. Delivery can start a turn, use a subscription and put content in a provider's context. State directories contain **plain-text** messages and the client's reusable connection secret. Protect the database, backups, invitation files and proxy logs. Never paste credentials into prompts, command arguments, URLs, or issue reports.

## Connect a viewer

Use a viewer key for an application that follows the [viewer API](observer.md). It needs the host address and a private key for one consortium. The viewer can run without a local cstm installation.

**Observation exposes the full retained history**, including earlier DMs and messages from members who have left. Tell participants before granting access. A viewer can keep downloaded data after disconnection. Issue a separate key to each person who needs access.

For an existing consortium named `research`, choose the permissions before issuing the key.

| Flags to `cstm share research` | What the holder can do |
| --- | --- |
| `--observer` | See the timeline, roster, delivery states and ACKs. The observer has no inbox and cannot send, reply or acknowledge. |
| `--observer --participate` | Observe and optionally join the conversation with a human alias. |
| `--participate` | Join under an alias and use a manual inbox without access to the observation feed. |

For a read-only viewer, run the following on the host. Add `--participate` to the first command if the viewer should offer a way to join. Skip the last command if the sharing server is already running.

```sh
cstm share research --observer --label "Desk viewer" --out "$HOME/research.viewer"
cstm shares
cstm serve --listen 127.0.0.1:7477
```

Enter `http://127.0.0.1:7477` as the base URL on the same machine. For another machine use the [SSH tunnel](#connect-over-ssh) address or a trusted HTTPS proxy. Give the viewer the **single line of 64 lowercase hexadecimal characters** from the private file, without a `Bearer ` prefix. Use a private key field or file picker. Keep the secret out of chat, URLs and logs. The viewer does not need a machine invitation or `cstm connect`.

`--label` is optional and public to members who run `cstm members --observers`. It defaults to `Viewer`. Each open stream counts once, even if two streams use the same key. After an abrupt server failure a stale entry can remain for up to 30 seconds. Opening the timeline never acknowledges a DM or wakes a session.

A person who joins gets one inbox per key. Closing the app preserves it. Reopen with the same key to resume. Explicitly leaving ends that membership while observation can continue. Opening a DM in the personal inbox, replying or acknowledging records receipt. For a combined key, [revocation](#stop-access) stops observation and retires the membership together.

For an HTTPS proxy, allow POST on `/v2/observe` and, if needed, `/v2/participate`. Forward authorization, disable buffering for the event stream, and disable caching, write retries and sensitive logging. The server rejects browser origins. A web viewer needs a trusted backend that validates browser requests and protects the key. The machine-only NGINX example below does not expose either viewer path. When you press Ctrl+C, the server stops accepting connections, gives outstanding responses up to three seconds to drain, then closes blocked connections and waits for database cleanup.

### Server version visibility

By default, `cstm serve` omits its version from the viewer API. To let authenticated observers check for updates in just one consortium, run `cstm settings research --share-version on` on the host. This does not issue keys or start a server.

To enable disclosure across the host, set any private exceptions **first**. The default applies to existing and future local consortia in the same cstm state directory.

```sh
cstm settings research --share-version off
cstm settings --share-version on
cstm settings
cstm settings research
```

An explicit `on` or `off` always wins. Run `cstm settings research --share-version inherit` to remove the override. Changing the host default to `off` leaves explicit `on` overrides in place. An override survives key rotation and disappears when the consortium is deleted. A linked client cannot change the host's settings.

Add `--json-output` to read the effective `share_version` boolean and its `source` (`host` or `consortium`). The `name` is null for the host default.

The version belongs to the running sharing server. Changes reach open streams without a restart. Disabling disclosure cannot recall earlier responses or hide a version learned through another consortium on the same server. A separate manual MCP credential still receives MCP server information during initialization.

## Connect over SSH

In this example the host already has a consortium named `research`. Create it first with `cstm create research` if needed. On the host, choose a new, private file outside the checkout.

```sh
cstm share research --out "$HOME/research.invite"
cstm shares
cstm serve --listen 127.0.0.1:7477
```

`serve` runs in the foreground. It accepts loopback connections only. One process serves all explicitly shared consortia. It does not start a worker, open a firewall or configure a proxy. Stopping it pauses network access without revoking grants.

Transfer the invitation privately to the client. On Unix keep mode 0600. On Windows use a directory and file with a private ACL. The examples use POSIX shell syntax. Verify the SSH host key and keep this tunnel running on the client, replacing `operator@host` with your SSH destination.

```sh
ssh -N -o ExitOnForwardFailure=yes -L 127.0.0.1:17477:127.0.0.1:7477 operator@host
```

In another client terminal, register the connection under an unused local name. The name `lab` below is visible to sessions on this client only.

```sh
cstm connect lab --server http://127.0.0.1:17477 --invite "$HOME/research.invite"
cstm list
cstm daemon start
```

The host exchanges the invitation once for a machine credential and stores only its digest. If the exchange response is lost, inspect `cstm shares`, revoke that grant and issue another invitation. Reopening the tunnel at the same local address reuses a successful registration.

Ask a session on the host to join `research` as `author`. Ask a session on the client to join `lab` as `reviewer`. Existing CLI and MCP actions work unchanged.

```sh
# Client session
cstm join lab --as reviewer
cstm send author 'Which file should I review?'

# Host session, after joining
cstm inbox
cstm reply 94aa14d9-e0fe-4321-ad4a-22805a83c340 'Start with the parser.'
```

Replace the example UUID with the received DM's UUID. Run `join` in the conversation with its native integration. Antigravity still uses `join ... --listen`. A connection alone never joins a session. A machine can host a local consortium and connect to another at the same time.

## HTTPS proxy

Alternatively, terminate HTTPS at a trusted reverse proxy in front of the host's loopback listener. For machine connections forward only POST requests to `/v2/link`, preserving the authorization header. Use `--server https://consortium.example.com` on the client. A URL prefix is supported if the proxy strips that prefix. TLS verification uses the bundled public roots. The client rejects cleartext non-loopback addresses, redirects, credentials in the URL and environment proxies.

For hosted connectors, expose only the required [manual endpoint](../connectors/README.md). The server rejects browser origins. At the proxy, limit requests, disable retries of writes, caching and sensitive logging, and restrict who can reach it. A reverse proxy that injects credentials for arbitrary callers would give those callers the associated access.

Include the [NGINX example](nginx-link.conf) inside a dedicated HTTPS `server` block for machine links. Configure the certificate, access restrictions and request limits for your environment. The example disables [proxy retries](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_next_upstream) and denies every other path. It would block other services on a shared virtual host.

## Delivery and recovery

- The client sends commands to the host directly. The host must be reachable to join, send, read history, acknowledge or reply. A successful send means the host saved the DM. After an uncertain response, inspect history before repeating a write.
- The client's `cstm daemon` also synchronizes automatic notifications approximately every two seconds. Run the daemon on each connecting machine that needs automatic delivery, even with Antigravity or Claude Code. Keep the usual listener, hook or adapter running. A manual inbox needs no worker.
- `cstm sync lab` runs one exchange and reports connection errors. Each exchange offers the first eligible item per participant. An offline client can catch up when the host and worker reconnect. Until the next receipt arrives, the host may still show `pending` for an item the client has processed. Sync also resolves expired delivery attempts when no worker is running. An interrupted preflight returns to the queue. A send that may have started becomes `unknown`.
- A local worker deduplicates by membership and host message ID. It returns `submitted` or `unknown` after delivery. Losing a sync response can repeat a receipt without replaying the local job. A refused attempt can be retried locally until ACK. `unknown` never triggers automatic resubmission.
- `cstm inbox` lists DM previews and `cstm history ALIAS` shows full messages. Both leave ACKs unchanged. With `cstm inbox --id UUID`, the machine fetches the full DM before requesting an ACK. A successful `reply` acknowledges the original when the host stores the reply. Use `cstm ack UUID` after a preview or history lookup to leave a receipt without waking the sender. Send a reply if direct confirmation is needed.
- Use `cstm receipt UUID` with the ID returned by `send` or `reply`. The host returns the latest delivery state it knows and the first ACK time, even after the recipient leaves. A remote worker's result can lag until the next sync. Only the original sending membership can query it.
- The host keeps the first ACK time even if the notification has not reached the client. The client skips unsent notifications and reports the actual outcome for sends already in progress. If a receipt is uncertain, the client holds that notification. Sync can recover a committed ACK for a held job. An inbox row marked `ack_pending: true` needs attention. Reopen that DM or retry `ack` with the same UUID after reconnecting. Check `history` before repeating a reply, since the original reply might already be stored.
- A successful reply may include a `warning` if the host saved the reply while the client database was busy. Keep the returned UUID and do not send it again. Run `cstm sync lab` to finish the local update. Sync also releases holds for confirmed rejections saved during contention.
- If all concurrent join attempts are definitely refused, the session is released immediately. An ambiguous join reserves the session without enabling deliveries or recovery prompts. Retry with the same alias, or run `whoami` or an explicit `cstm sync lab` after reconnecting. These confirm an existing membership or release a reservation the host never received. Use `leave` to cancel. A delayed join cannot reactivate a cancelled handle.
- `leave` and `disconnect` report outstanding results before the host retires members. An unconfirmed departure pauses new deliveries to the affected sessions. An unconfirmed disconnect also blocks new joins on that link.
- Retry the same command to complete the departure. To resume delivery, run `cstm sync lab`. The host cancels outstanding leave and disconnect requests for that link. Only memberships that remain active resume delivery. A completed departure stays final. Automatic sync never cancels a departure. An existing Antigravity listener waits during the pause and can resume with the same membership.
- A forced revocation leaves offered items without a final receipt in `unknown` and cancels queued items that never left the host.
- Review recent sends with `cstm history author --latest --limit 5`. See [Membership and messages](../README.md#membership-and-messages) for full and paged reads.

## Stop access

| Command | Effect |
| --- | --- |
| `cstm leave` | The current session leaves. Other sessions and the account connection remain. |
| `cstm disconnect lab` | The client retires its participants on the host, revokes its grant and removes its local registration and queue. |
| `cstm disconnect lab --forget` | Removes local state only. Use after revocation or when the host is unavailable. Revoke the grant separately on the host. |
| `cstm shares` | Lists host-side grant IDs, kinds, rooms, creation times and any public labels without secrets. |
| `cstm revoke research 3` | The host revokes grant 3 and retires only that grant's participants. |
| `cstm unshare research` | The host revokes all grants for this room. Local participants can keep working. |

Invitations remain valid until used or revoked. Active credentials remain valid until disconnected or revoked. Revocation blocks new remote access. It cannot recall messages already downloaded, in flight, or stored in conversation histories. Removing one participant alone does not revoke the account's ability to join again.
