# noded

`noded.legacy_transport` accepts `"allow"` (the default) or `"refuse"`.
It is fixed until restart and independent of admission and frame policy.
With `refuse`, a non-TLS TCP listener on a non-loopback address prevents
startup, including the legacy single listen bind.

Outbound transport comes from accepted signed inventory endpoints. A node
with a configured, successfully prepared TLS listener prefers the peer's
`tls` endpoints in signed order and requires its current signed `bus-tls`
credential. TLS failures retry TLS only; they never fall back to plain
WebSockets. Otherwise `allow` permits signed `ws-wg` endpoints. Only an
absent endpoints field permits an implicit `mesh_ip:noded_port` legacy
endpoint; an explicit empty list permits none. Unverified startup uses the
roster address under the same legacy setting. The obsolete roster
`tls_port` key is ignored.

`noded.discovery_domain` is optional and has no default. For example,
`discovery_domain: "mesh.example.org"` enables bounded DNS-SD lookups of
`_mixbus._tcp.mesh.example.org`: PTR instances, SRV locations, TXT metadata,
then address records. Only TLS locations matching a signed TLS endpoint
may be selected. TXT keys are diagnostic evidence only, never identity or
admission authority. Unknown locations are dropped and counted in the
reconciliation diagnostic. Missing configuration performs no lookup; DNS
failure preserves inventory endpoints. Discovery and selection run at boot
and on accepted inventory reloads. A changed address or transport retires
the old link; losing the last usable endpoint removes it.

The DNS-SD TXT contract is `txtvers=1`, `proto=wss`, `path=/ws`,
`epoch=<inventory epoch>` and `key=<public key>`. `proto` names the dial
scheme; `txtvers=1`, `proto=wss` and `path=/ws` are required, with other values
dropped in one summary per discovery pass. The TXT epoch and key are informational only. Admission and key
pinning always use the accepted signed inventory.

Discovery never changes signed candidate order or membership; it only marks
matching endpoint sources as `dns`. Source returns to `inventory` when no
match remains. Each SRV target contributes at most 16 A/AAAA addresses and
each instance at most 1024 bytes of TXT data. Excess data is dropped and
summarised. Resolver errors skip the affected instance; a pass timeout keeps
the inventory candidates. Empty or invalid discovery domains fail startup;
one trailing dot is stripped.

`noded.peers` adds `selected_endpoint` to each peer, with `address`,
`transport` and `source` (`inventory` or `dns`). `noded.info` exposes the
same entries under `meta.peers`.

## Broker naming reservations

Ordinary registrations cannot claim `noded`, `noded-*`, `log`,
`log-observe-*`, `anon-*`, `bridge-*` or `mon` (rc 10, `reserved_name`).
BROKER-017's session-name shape rule also applies. Only tokened in-process
logger/monitor tasks may claim their names; only an admitted peer may claim
its own `bridge-<peer>`. Disabled tasks leave their names unavailable.
See [BUS-HISTORY.md](BUS-HISTORY.md) for identity origins and token handling.

A service, instance, peer or `bus-svc` name is infrastructure. Never derive
one from an account, customer, mailbox or domain.

## TLS broker links

An absent `noded.listen` preserves the legacy listener. An explicit list is
complete, including an empty list; Unix ingress is configured separately.
Legacy listeners remain available under admission `enforce` during migration.
The first legacy (`tls: false`) entry supplies the SPEC 13 §9a bind self-check
and legacy route port, independent of TLS entry order. Its listen IP must
match `mesh_addr` in `node.conf.mix` for inter-node legacy admission in
`enforce`. If the two differ, set `mesh_addr` to the listen IP if it is this
node's mesh IP, or bind the listener to the configured mesh address. Wildcard
binds fail the check. With no legacy entry, `mesh_bound` is false and the
legacy port is zero. TLS sessions use verified TLS membership and bound D2
proofs.

In `enforce`, a legacy listener that fails the mesh-address check emits a
startup warning with reason `non-mesh-bind`. With a verified trust root, the
same reason appears in `admission.posture`, the `admission.refused` detail and
the `noded.register` admission error. The warning and refusal log include a
`hint` with both addresses and the fix.
Readers handling older brokers may also see `non-wg-bind` for this refusal.

```mix
noded: {
  listen: [{addr: "192.0.2.1:4200", tls: false}, {addr: "192.0.2.1:4201", tls: true}]
  tls: {key: "mix:etc/noded/bus-tls.seed", handshake_timeout_s: 3, max_handshakes: 64, max_queue: 64, per_source_rate: 10, per_source_burst: 20, max_sessions_per_member: 8}
}
```

The TLS values shown are defaults. TLS requires an accepted verified inventory,
a current own `bus-tls` key and a secure seed. The handshake deadline starts
when a queued socket enters the active handshake set. Queued sockets hold no
handshake slot; a full queue refuses new arrivals. Refusals warn once per IP
address (IPv6 /64) and class, then coalesce for 60 seconds. Expired windows
report pending counts before removal. At most 4096 windows are retained;
additional sources share one overflow window and counter. `noded.info` exposes
`meta.tls_refusals`, the combined total of listener and dialler refusals and
timeouts (including connect timeouts and suppressed attempts).
`meta.tls_refusal_overflow` counts attempts assigned to the overflow bucket.

Source buckets start with 20 tokens and refill at 10 tokens per second. IPv4
addresses, including mapped IPv4, share one bucket; IPv6 uses /64 networks.
Buckets are shared across TLS listeners and checked before queuing or starting
TLS work. There are at most 4096 buckets; new sources are refused until a fully
replenished bucket can be reclaimed. Refusals use class `rate-limited`.
Each member may hold eight TLS sessions, counted across inbound and outbound
connections and all listeners. The cap is checked after TLS membership is
verified, before handing the transport to HTTP; excess sessions use class
`session-cap`. A lease lasts until the transport drops, including queued
accepted sockets and failed HTTP upgrades. Rate, burst and cap must be positive.
These settings do not affect legacy connections when TLS is absent.

Reading `noded.info` flushes expired TLS refusal summaries, including a burst
followed by silence. The first overflow for each class retains its peer address.
`tls_refusals` now includes dial connect timeouts; use the separate `outcomes`
counters below to distinguish refusals from timeouts. Additive `meta` fields are:

- `tls_inbound` and `tls_dial`: separate `classes` maps of lifetime totals,
  `total`, `overflow`, and `outcomes` (`admitted`, `refused`, `timeout`).
  Timeout is exclusive of refused. Pre-handshake rate/queue refusals and
  post-handshake capacity refusals count as refused attempts. Admission here
  means TLS transport handoff; D2 and frame admission remain separate checks.
- `tls_sessions_per_member`: current TLS transport leases by signed member.
- `reload_to_drop_ms`: null before an accepted reload; then elapsed local
  reload application time, excluding watch debounce. It waits for retired
  outbound TLS transports to drop and for revoked inbound outboxes to close. It does
  not measure remote TCP acknowledgement. Rejected reloads retain the last value.

Use top-level `mesh_addr` in `node.conf.mix`. The former `wg_ip` spelling is
accepted for one release and warns once per process when loaded. Setting both
names, even to the same value, refuses startup. `noded.peers` emits `mesh_addr`
for self and each peer, with `wg_ip` retained as a one-release JSON alias;
`noded.info` also preserves that alias.

TLS dials use selected signed endpoints with a mandatory member pin. Local
TLS capability comes from a configured TLS listener and successful credential
preparation. A failed TLS dial retries TLS endpoints only and never falls
back to a legacy endpoint.

Both D2 proof directions run inside TLS and bind to its RFC 9266 exporter.
TLS admission always requires both credentials, including when legacy admission
is off or observe. The D2 node must match the TLS member. An accepted reload
checks both exact keys; revoking either closes only affected links and records
which credential failed. Legacy links retain their D2-only check.
Inbound teardown reasons are `d2-key-revoked` for the exact D2 credential,
`tls-key-revoked` for the exact TLS credential, and `unproven-link` when the
link lacks a valid bound proof. Overlapping current credentials remain admitted.

Refusal diagnostics emit the first occurrence, then at most one line per 60
seconds per peer and frame reason (or per peer for admission challenges).
`count` is the interval count and `total` is the lifetime count, including
suppressed occurrences across reconnects. A trailing burst needs no flush:
`noded.info.meta.refusal_totals` exposes `frame_refusals`, `challenge_refusals`
and `unauthenticated_frames` for the broker process lifetime.
`noded.peers.peers[].challenge_epoch` reports the last matching admission
challenge epoch observed for that peer, or null before one is seen. This is
diagnostic data, not authenticated inventory authority; epoch skew stays at debug.

The native ABP broker: service discovery, routing, subscriptions and authenticated local session grants.

Documentation: <https://mixviu.ai/noded/> — source the component manual (not included in this source tree).

## Inter-node frame policy rollout

Set `noded.frame_policy` in the node's `node.conf.mix` (normally
`/opt/mix/etc/node.conf.mix`, or the path selected by `MIX_NODE_CONFIG`):

```mix
noded: {
  admission: "enforce"
  frame_policy: "observe"
}
```

`MIX_NODED_FRAME_POLICY=off|observe|enforce` in the broker service environment
overrides the file; an empty value is unset. Invalid values refuse startup.
The default is `observe`. Both settings are read at startup. Frame enforcement
requires an accepted signed inventory; otherwise startup reports "no identity
source". With an unverified inventory, observe reports `no-identity-source`
rather than claiming a known peer failed admission.

Before upgrading a node that runs admission `enforce`, move **every local
client to the Unix socket**. TCP loopback registrations are refused immediately
at broker upgrade, even with frame policy `observe`. Remove stale explicit
`MIX_NODED_URL=ws://127.0.0.1:4200/ws` values from session environments and
wrappers, or replace them with the configured Unix endpoint. Check the runtime
root and socket placement too; a default path cannot find a broker placed in
a different runtime. A broker-account setting does not make a stale TCP
override safe. This local-client migration is a prerequisite to installation.

Install this build on the brokers with frame policy at `observe`. Watch
`frame.refused` for registration, source-node, wrong-node and relay violations:
observe logs those violations while retaining legacy delivery, including
unadmitted sessions at the frame gate. Admission enforcement still refuses
registration without proof. Once every broker runs this build and normal traffic is clean, set frame policy to
`enforce` per node and restart that broker. Old brokers' bare or absent source
addresses are the main mixed-version risk; do not enable enforcement early.
`off` disables frame-policy checks. Explicit malformed or zero forwarding hop
limits remain refused in all postures.

Local ingress uses the Unix WebSocket endpoint (`noded.unix_socket`, otherwise
the configured runtime's `noded/bus.sock`). Only kernel SO_PEERCRED grants local
origin. TCP, including loopback and this node's own address, never does. The
existing plaintext mesh listener remains for the D2 migration; its off/observe
frame postures allow legacy delivery without local authority. Enforce rejects
unproved TCP application clients. There is no additional trusted loopback lane.

The shared Bus client accepts `unix:///absolute/path` in `MIX_NODED_URL` and
uses Unix discovery by default. `MIX_BUS_SOCKET` and `noded.unix_socket` select
the endpoint. Existing explicit TCP URLs remain legacy, unverified clients.
Monitor and logger use the broker's Unix endpoint. Desktops with a configured
broker account retain the existing verified Unix client path.

With a verified inventory the broker now challenges TCP peers even when
admission is off: that setting controls registration refusal, not whether an
identity can be learned. Diallers additionally challenge the broker and pin
its proof to the member named by the endpoint. Old brokers cannot answer this
reverse proof. Waiting for that answer adds a bounded **one second per dial**
to an old broker, including a re-dial following inventory reload. Off/observe
permit legacy fallback after that wait; enforcement refuses the unproved
connection before registration, publication or application writes.
Observe permits their ordinary traffic but supplies no
authenticated mesh-service assertion; protected cross-node deliveries can
therefore fail during a mixed-version upgrade. Keep enforcement disabled until
both ends support mutual proof. Legacy D2 links remain plaintext and origin-only;
TLS links use the channel-bound authentication described above.
The D2 signing seed is loaded once at startup for both directions. Restart the
broker after changing its seed file, before the old credential window closes.

Accepted reloads retain connections only while their exact proven key remains
current and uniquely assigned. Overlapping current keys coexist. Inbound
tracking starts at proof completion, before registration, in every posture;
outbound attempts recheck the live key authority before publication. The
immutable key lookup is built per accepted revision. Teardown notification and
transport cancellation target less than one second after accepted reload.

## Offline broker principal preparation

`scripts/broker_profile.mix` is an opt-in module for a fresh, explicitly marked
offline rootfs. It never calls a service manager or changes the running system.
`plan(spec)` describes a separate desktop client and broker UID/GID, protected
profile, native Unix endpoint, public client config, dedicated broker environment
and a per-instance `noded@N.service` override. `prepare(root, spec)` requires
namespace root, a canonical root-owned rootfs and an inode-bound
`.broker-rootfs.json` marker. It refuses `/`, existing broker profiles, account
collisions, mismatched desktop accounts and symlink paths. It creates the broker
only in that rootfs's passwd/group/shadow databases. Desktop state is never
recursively chowned. Existing system units and single-account desks are unchanged.

The override retains the existing unit/dependency name, resets inherited desktop
environment files and supplementary groups, and selects the private broker
account, runtime and environment. Client config/environment is separate and
does not change application VAR or the desktop runtime. Preparation creates no
authority baseline, seed or trust anchor. Its receipt starts incomplete and
becomes prepared only after files are synced. No production image consumer or
mesh distributor is enabled by this module; activation still requires effective
unit verification, signed authority and connection identity gates.

`tests/broker_namespace_test.mix` uses real subordinate UIDs in private user,
mount, PID and network namespaces, with native Mix and a candidate noded copied
into a disposable chroot. It preserves the enclosing container's
masked proc mounts. Disposable signing material stays in its temporary root and
is removed. It checks a signed authority query as the desktop UID, repeats the
query after isolated TCP becomes unreachable, verifies private witness/lock
ownership and mode0600, requires actual desktop write denials, and checks parent
mount/loopback state and temporary-root cleanup. With a separately built Mix
candidate that includes the server-PID pin, it also proves that a fresh
correct-PID query succeeds and a wrong-PID query refuses while TCP is unreachable.
It does not boot systemd.

Run through native Mix; `MIX_TEST_NODED_EXE` may select a CBC-built candidate file
for this fixture only. It is copied and hash-checked, never installed to gold.
The candidate must include the explicit private witness/lock mode invariant.
Set `MIX_TEST_MIX_EXE` to an absolute candidate Mix path plus
`MIX_TEST_MIX_SHA256` and `MIX_TEST_NODED_SHA256` to exercise the opt-in
PID-pin proof. The fixture verifies each hash before copying that binary;
without these variables, `pid_pin_tested` stays false. Both candidates remain
uninstalled.
The fixture needs Linux subordinate UID/GID mappings and native `unshare`,
`chroot`, `mount`, `ip`, `readelf`, `ldconfig` and `pidwait` facilities; unsupported
namespace policy is a fixture environment failure, not a noded regression.
## Fixed registration owners

The startup node config may bind fixed legacy names to operating-system accounts:

```mix
noded: {
  name_owners: {maild: "maild", webd: "webd"}
}
```

Only a local Unix peer with the owner's kernel UID, or root, may register a
listed name. Other transports are always refused with `reserved_name`.
Missing accounts prevent startup. An absent or empty table preserves existing
registration behaviour. Names use the normal service-name grammar; accounts
use letters, digits, underscores and hyphens, starting with a letter or underscore.
This table grants no command authority and does not change native-session leases.

When the field is present, noded refuses a config owned by anyone except root
or its effective UID, or writable by group or others (including a writable
POSIX ACL mask). Protect the config's parent directories from replacement too.
Refusals carry only configured name, kernel UID/PID and transport in Bus history
and a warning in the journal, including with `--no-log`.

## System unit names

Check `noded.info` for the read-only boolean `meta.unit_name_binding`.
It is true when noded starts in the system unit
`/system.slice/system-noded.slice/noded@<i>.service`. In that case only a
live Unix connector in the matching system unit can register `secret` or
`portald-secrets`. For instance 5 the exact cgroup v2 paths are

```text
/system.slice/system-secret.slice/secret@5.service
/system.slice/system-portald\x2dsecrets.slice/portald-secrets@5.service
```

Every registration checks the full path and then the pidfd taken at accept.
A missing pidfd, unreadable peer cgroup, exited connector, child cgroup or
non-Unix transport gets rc 10 and `unit_required`, even when the name is
taken. The journal and Bus refusal record use the same reason. No config
can turn this off. Configured account checks still apply. Other names,
including `portald`, keep their existing rules.

Binding requires cgroup v2. The flag is false outside the instanced system
unit or when its membership is visible only in a legacy hierarchy. Noded
warns at startup when it finds the unit only in a cgroup v1 or hybrid layout.
On a kernel without `SO_PEERPIDFD`, the flag is still true if binding is
active, and every registration of either bound name is refused.

Consumers that require binding should treat an absent flag as false. The
flag is the listener's own report. A replacement broker can claim that
binding is active. The `secret@.service` unit passes `--require-broker-unit`.
This requires a cgroup v2 system instance at startup and checks the broker
on every Unix connect. The process that called `listen` must be alive
and in the exact system cgroup for `noded@<same instance>.service`. The check
refuses the broker when the kernel lacks `SO_PEERPIDFD`. D-Bus name ownership
and privileged processes able to move tasks between system units are
outside this protection.

## Remote delivery policy

Set `noded.remote_policy` in `node.conf.mix`. An absent setting selects
`off` and retains the existing wire and history format. `observe` records
the receiving broker's proposed decisions and requires a private Bus history
file unless started with `--no-log`. `enforce` requires admission and frame
policy to be in `enforce`. If `noded.ping` omits `meta.remote_policy`, the
mode is `off`.

A recipient can publish names or descriptors through `noded.commands.set`.
Descriptors accept `kind: "query" | "private" | "intent"` and an optional
`selector: "id"` for `execute`. Bare and undeclared commands are intents.
Directed remote events use the same policy as intents. A topic publish already
permitted by the gate still uses the receiving broker's subscription records
for delivery.

The local operator can discover allow actions with `noded.actions` and call
them with `noded.execute`. The installed `mix remote` command uses this
contract and exposes `actions`, `list`, `show ID`, `grant JSON` and
`revoke ID`. A grant names `node`, `account`, `service` and exact
`commands`. Both runtime and standing allows require one named account.
The wildcard `account: "*"` is refused. Optional fields are `agent`
(`deny`, `allow` or `require`),
`ids`, `transport`, `seconds` and `note`. Runtime grants default to eight
hours and can last at most 30 days. When the caller has a single live inbound
transport, the broker uses it for an omitted transport. Specify `tls` or
`ws-d2` when the link is offline or has multiple transports.

Standing allows use the `noded.remote.allow` array in the root-owned config.
They require one named account, the default agent scope and an operator note.
`noded.remote.never_free` adds exact commands to the broker's floor.
`noded.remote.peers` maps node names to `query` or `none`.

Use `noded.remote.trusted` for standing operator access from an exact node
and resolved account. Trusted entries are set in the receiving broker's
startup config and apply to non-query calls, including directed events,
when no named allow matches.

```mix
noded: {
  remote: {
    trusted: [
      {node: "alpha", account: "operator", agent: "allow", sensitive: true,
       transport: "ws-d2", note: "Example operator access"}
    ]
  }
}
```

The broker accepts up to 32 entries, one per node and account pair.
`agent` defaults to `deny` (unclassified callers only). Use `allow` for
either marker or `require` for registered agents only. `sensitive` defaults
to false. `transport` is `tls` or `ws-d2`. When omitted, the broker
requires a single configured transport for the node. `note` is optional
and can be up to 512 bytes.

The peer policy, work budgets and broker command floor still apply. A
trusted recipient must advertise Bus principal v2 through
`principal_versions` at registration or in `noded.commands.set`. In enforce
mode, an otherwise matching call to a v1 recipient receives a migration
hint. A trusted match records a `trusted` decision in operator history in
both observe and enforce modes. Local operators can see the entries in
`noded.remote.status` and counts by decision in
`noded.info` under `meta.remote_decision_totals`.

Run the production canary as `mix --serve /opt/mix/lib/noded/bus_probe.mix
--name probe` against the node's verified Unix broker. Its queries describe
the delivered caller and local counters. Its intent increments a counter,
and its topic and directed notification paths exercise event delivery.

Run `mix tools/bus_preflip.mix` on the node as root or the broker user over
the local Unix socket before switching from observe to enforce. To select
the target broker from the shared inventory, run
`mix tools/bus_preflip.mix NODES.json example-desk`. Pre-flip reads the
account list on the target and the citizen list over each grant origin's
local broker. Include the grant origins in the inventory. When running on
the target directly, a legacy JSON map of origin names to SSH destinations
can still be supplied for origins with working Unix socket discovery.

Pre-flip emits JSON and exits 1 for blocking citizens or grants, peer
links without an advertised flag, non-zero identity counters, invalid
account names or unreachable grant origins. Every configured peer in
`noded.remote.status.links` must have an advertised link. Investigate
any increment in `unadvertised_origin_assertion_total` or
`invalid_origin_assertion_total` before flipping.

Each inventory record has a node `name` and a broker `kind` of `system`
or `desk-session`. Set `socket` to the absolute Unix socket path on that
node. A desk session can instead use `session_env`, the absolute path to
its systemd session environment file. The tools load that file with
`systemd-run --user` under the desk user's login, which needs access to
the active user manager. Set `host` to the operator's SSH destination.
Omit `host` only for a broker on the machine running the tool.

```json
[
  {"name":"example-system","host":"system.example","kind":"system","socket":"/run/example/system/bus.sock"},
  {"name":"example-desk","host":"operator@desk.example","kind":"desk-session","session_env":"/etc/example/session/5.env"}
]
```

`mix remote readiness NODES.json` reads each local Unix socket as root or
the broker user. It reports the broker
build, remote policy, identity counters
and both ends of each directed link. It accepts the ring inventory and
exits 0 when all listed nodes share a build in observe, both counters
are zero and all directed links advertise. Check the reported build
against the 2c gold and the inventory against the fleet before the first flip.
Readiness and pre-flip fail if the link flags or either counter are missing.
For an enforce node, readiness reports probe query failures in
`probe_query_errors`. It checks `probe.whoami` and `probe.count` from an
eligible peer and identifies handlers refused as intents.

`mix tools/bus_ring.mix NODES.json RECEIPTS [OBSERVE_RECEIPTS]` runs each
ordered cross-node pair. Each input record names a mesh node, the originating
operator `account` and absolute local Bus `history` file in addition to
the shared inventory fields. The SSH
login must be root or the broker user so the ring can read the counters over
the local Unix socket. A node with
`role: "none"` must be refused in enforce. In observe, its probe must reach
the target and leave a would-refuse request in the target's inbound mesh
history after the cursor. The ring requires both `peer` and `caller.node`
to name the source and accepts the probe verb or the projected `unknown`
command.
Supply the observe receipts to compare p99 latency. For the second-account
check (T8), set either `second_host` to a different login on the same node
or `second_uid` to the string `"nobody"`. With `second_uid`, the main login
must be uid 0 and the ring runs the probe as `nobody` via `runuser`. For one
enforce pair per source, the ring verifies the account differs from the main
login and checks that the broker refuses `probe.poke` while the main
account's grant is live.
Supply `health_checks` with local service, command and optional args for
the post-run monitor. Each pair writes its own JSON receipt. The summary
records failures, the two broker counters before and after, and checks
exercised, including the post-run monitor. In enforce, the canary must see
the origin broker's account even when the local request supplied a different
account header. Observe deliveries remain anonymous.

