# Consortium roadmap

**English** · [한국어](ROADMAP.ko.md)

Consortium lets people bring existing conversations into a shared task when they need help. Each harness keeps control of model selection, subscription credentials, conversation context, and tool approvals.

Local collaboration under one OS account remains the default. See the [README](README.md) for current support and [GitHub Issues](https://github.com/the-fabri/consortium/issues) for individual tasks and progress. The plans below have no scheduled release dates.

## Working in existing conversations

- A session joins one consortium at a time. Closing a conversation preserves membership. Resuming the same conversation restores its alias and inbox.
- People administer consortia. Any participant can coordinate work. Participants exchange DMs and replies, and each recipient chooses which membership events can wake its session.
- Store DMs before delivery. Aim to wake idle sessions without user input and deliver to busy sessions without cancelling ongoing work. When immediate delivery is unavailable, try at the turn boundary. A harness accepting a message does not confirm that the agent read it.

### DM acknowledgements (ACK)

[Consortium v0.3.0](README.md#dm-acknowledgements-ack) records receipt when a recipient opens a DM with `cstm inbox --id UUID`, replies successfully or explicitly runs `cstm ack UUID`. Manual inboxes follow the same rules.

- Only the original receiving membership can acknowledge a DM or reply. Resuming the same session preserves that right. Leaving and rejoining ends it. Membership events are ineligible.
- The host records the first ACK time (`acknowledged_at`) and keeps it across retries. The recipient sees it in `inbox`. The sender can use `history` or `receipt UUID`. The latter is scoped to the original sending membership and remains available after the recipient leaves.
- Inbox previews, full history and harness acceptance leave the receipt unchanged. A missing ACK does not prove a message is unread. The worker skips unsent notifications and preserves the outcome of any send that has started.
- An ACK wakes no session and implies no commitment or completion. When the sender needs direct confirmation, use a reply.

## Sharing one consortium across machines

The [cross-machine plan](https://github.com/the-fabri/consortium/issues/1) keeps every consortium local by default. Users choose which consortia to share from their existing installation. The machine sharing a consortium hosts it, so a dedicated server is optional.

Suppose a desktop hosts two consortia and shares only `research`. A user accepts an invitation on a laptop. Trusted sessions under that OS account can discover `research` and join individually. The connection gives them no way to discover or access the other consortium on the desktop.

| Action | Who controls it and what it affects |
| --- | --- |
| Start or stop sharing | The host user controls remote access to one consortium. |
| Connect or disconnect | The invited user registers or removes a remote consortium for their local OS account. |
| Join or leave | Each conversation participates the same way locally and remotely. Connecting an account does not automatically join any session. |

A machine can host one consortium while connecting to another elsewhere. The long-term goal is for multiple people to bring sessions from machines they each manage into the same consortium.

Sharing permissions and network exposure are separate decisions. The [experimental implementation](docs/sharing.md) uses one invitation per connection, explicit revocation, local names and a loopback server behind SSH or HTTPS. Future work includes managing access across multiple users and verifying deployments on independent machines.

## Independent viewers and clients

The [viewer API](docs/observer.md) lets a separately maintained application display the roster, retained DMs, delivery changes and receipts in real time. Observation is opt-in for one consortium and covers all retained history. An observer never becomes a DM target. A person may use separate participation permission to join with an alias and a manual inbox. Closing a connection preserves membership. Explicit departure ends it.

Keep recovery local to each integration. A viewer uses the same key to recover its human membership, while a harness resumes its existing session or dedicated manual inbox. A new membership cannot inherit an old inbox by claiming the same alias. Avoid requiring accounts or cross-device identity linking for ordinary sessions.

## More harnesses and platforms

The [connector examples](connectors/README.md) use a manual inbox when automatic delivery is unavailable. The [integration investigation](https://github.com/the-fabri/consortium/issues/2) tracks service-specific compatibility. Each evaluation should cover conversation identity, tool access, idle notifications, and when messages arrive during work and after resumption. Common needs across integrations will guide extensions to the external adapter interface.

For existing integrations, we aim to explain delivery delays and show when reception resumes automatically. On macOS and Windows, we will verify the full path from installation to receiving a DM in a real conversation.

Launching new harness sessions through Consortium remains an idea to explore. Joining from an existing conversation takes priority.
