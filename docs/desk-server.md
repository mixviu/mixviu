# Desktop and server nodes

The `desk-server` kind has one node-owned broker, `noded.service`, running
as `noded`. One desktop session connects as a local client. Plain `desk`
nodes retain `noded@N.service` and their existing session broker paths.

Mesh target documents use the same machine, profile, account and session
fields as a schema 1 desk. The broker uses the installed system roots that
`noded.service` is rendered with (`/opt/mix/etc`, `/opt/mix/var`, `/opt/mix/run`);
the profile remains the desktop's state. A node identity cannot name both
brokers, and a desk-server machine cannot have a second desktop session.

The session selects a public client configuration through `MIX_NODE_CONFIG`:

```text
node: "example-node"
noded: { unix_socket: "/opt/mix/run/noded/bus.sock", account: "noded" }
```

The path must use the installed run root. The public file contains no seed,
inventory or broker state paths. Clear inherited `MIX_SESSION_FD`,
`MIX_BUS_SOCKET`, `MIX_NODED_URL` and `MIX_BROKER_ACCOUNT` when creating the
session environment (`session_environment`), even when its creator holds a
handoff of its own. Keep `MIX_RUN`, `MIX_VAR`, `MIX_ETC`, XDG runtime, Wayland
and D-Bus scoped to the session. Only the launcher that allocated a
`MIX_SESSION_FD` handoff keeps its issuing broker's endpoint and account
(`handoff_environment`). The node broker is the only issuer on this kind, so
the handoff must carry its endpoint and the `noded` account and no
`MIX_NODED_URL`; any other binding is refused.

Before any installer or upgrade mutation, obtain complete enabled-unit and
session snapshots and call `tools/mesh/_lib/desk_kind.mix::install_plan`.
Contradictory enabled units are refused; reconcile them in an explicit
cutover before retrying. Apply the returned masks before enabling the selected
broker. Plain desks mask stray `noded.service`; its host-only template stays
available outside the flat desktop catalogue for explicit desk-server installs.
Desk-servers mask `noded@N` and `maild@N`, enable system noded and use node
`maild.service`. Never install node `clipd.service`, `settingsd.service` or
`settingsd-seat.service` on this kind. `settingsd@N`, `notifyd@N` and `clipd@N`
own their existing names; keep the retained settings profile, binding and role.
There is one `agent` owner, never both agentd unit forms.

Use `client_config`, `session_environment` and `node_config` from the same
module to generate the public client file, session environment and private
node configuration. The latter binds fixed node-daemon names through
`noded.name_owners`. This requires the noded name-ownership feature. The desk
account remains a trusted local principal for unbound names and local calls;
registration ownership does not grant command authority. Keep the private
node configuration root-owned and broker state owned by `noded`.

The CT installer and release upgrade must adopt this contract before a host
can switch kinds. Prove the change on an isolated node: wrong-account name
registration must fail, every session citizen must use the node socket, a
session restart must leave system noded running, and switching back to plain
desk must restore the session broker with the node broker masked. Identity,
keys, listeners and stores require a separate cutover.
