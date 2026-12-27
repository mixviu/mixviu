# Mesh tooling

Generators, signers and deploy scripts for a routed mesh with a Bus broker
on each node. Nothing here names a project or a site: every name comes from
configuration, so a fork can relabel the whole tree.

## Configuration

| Setting | Where | What it names |
|---|---|---|
| `MESH_PROJECT` or `_etc/mesh/project.mix` | env or hub | private hub artifact namespace; units and groups keep their component names |
| `MESH_HUB` | env (required) | the directory that holds `_etc/mesh/` (inventory, epoch, zones) |
| `MESH_NODES_CONFIG` | env, optional | private node settings file, default hub `_etc/mesh/nodes.conf.mix` |

The signer is `mix mesh ...`, invoked through the running interpreter's physical
path (`/proc/self/exe`), including when testing an uninstalled binary. No binary
directory or source checkout setting is needed. Each SSH call passes its
configured interpreter. Roots are queried using that interpreter's
`mix_path` with the system tier, including layout and environment overrides.
Settings are read once per invocation, and each node's first successful root
answer is kept for the whole run. An explicit `roots` setting must contain all
three absolute `prefix`, `etc` and `var` values. Partial, non-map and relative
settings refuse with `MESH_LAYOUT`; they never blend with interpreter defaults.
An older interpreter uses `legacy_defaults:true` with that complete triple.
Any complete explicit roots are returned directly, with no SSH layout query.

When the controller also runs a broker, the hub machine has **two entries**.
`local` supplies the roots used for local
anchors, seeds and freshness witnesses; its roster name supplies `mix_bin` for
tools that reach the hub through SSH. Filling only `local` is insufficient.
For example, this hub and its peer still use a legacy layout:

```mix
{nodes:{
  local:{roots:{prefix:"/srv/legacy",etc:"/srv/legacy-etc",var:"/srv/legacy-state"}},
  hub:{mix_bin:"/srv/legacy/bin/mix",legacy_defaults:true,
    roots:{prefix:"/srv/legacy",etc:"/srv/legacy-etc",var:"/srv/legacy-state"}},
  "node-a":{mix_bin:"/srv/legacy/bin/mix",legacy_defaults:true,
    roots:{prefix:"/srv/legacy",etc:"/srv/legacy-etc",var:"/srv/legacy-state"}}
}}
```

A MixViu hub and peer can instead use their own configured system roots:

```mix
{nodes:{
  local:{},
  hub:{mix_bin:"/srv/example/bin/mix"},
  "node-a":{mix_bin:"/srv/example/bin/mix"}
}}
```

Only a wholly absent `local.roots` queries the running interpreter's system
roots. Remote entries are keyed by admitted node name. Their interpreter is
explicit, and native jobs require the exact configured `<prefix>/bin/mix`.
Native worker binaries must resolve to `<prefix>/bin/mix` or
`<prefix>/bin/noded` as appropriate, with no symlink components and with
root-controlled ancestors. Use physical, normalized installation paths.
An absent entry refuses rather than guessing another installation.

Set `unit` in a system node's entry to restart a custom broker service.
For a broker on the controller, use the `local` entry. The default unit is
`noded.service`. For example, a member with its own broker installation can use

```mix
{nodes:{"node-a":{mix_bin:"/opt/mix/bin/mix",unit:"example-noded.service",
  roots:{prefix:"/opt/mix",etc:"/opt/mix/etc/example",var:"/opt/mix/var/example"}}}}
```

`_etc/mesh/project.mix` is the hub's copy of the project name:

```
{project: {name: "example"}}
```

Each tool that needs a mesh name reads its own `_etc/<tool>.conf.mix`
(`expected_mesh`). The hub copies them from the `.example` files, which this
tree does not ship active.

## Layout

- `_bin/` the tools. Each is run as `mix _bin/<tool>.mix` with the variables above set.
- `_lib/deploy_lib.mix` the shared helpers: names, roots, roster, versions.
- `_lib/mesh_lib.mix` the inventory validator, the zone and WireGuard generators, the write lock.

## Retired members

A retired member keeps its inventory entry for ever with `status:
"tombstoned"`: its name, address and closed keys stay reserved, and
validation, allocation, admission and drift checks keep seeing it. It is never
**shown** unless asked for. `mesh -a` and `mesh -j` list active members only,
and `mesh --retired` adds the retired ones. `mesh_reconcile` still reports a
retired member that is on the wire (`STALE-ON-WIRE`), but prints the
"absent (expected)" row only with `--retired`. Apps that read `noded.peers`
(the Monitor, the tray, the MCP `bus_list_peers` tool) drop
`routing_view` entries whose class is not `active-bus`.

## External binaries

The tools call native project components:

- `mix mesh` signs the inventory and prints its public key.

Bus TLS enrolment generates its independent Ed25519 seed inside the guest:
`mix mesh bus-tls-gen [--path /opt/mix/etc/noded/bus-tls.seed]`. The parent
directory must already exist. The command creates the file exclusively,
root:noded 0640 as root or euid-owned 0600 otherwise. Its JSON output contains
only `path`, base64 `pubkey` and a BLAKE3 public-key `fingerprint`. It never
stores the seed in the hub secrets database. `--rotate` creates a unique
`.next-<uuid>` sibling without replacing the active seed; the owner authors
the new key's future epoch window and activates that file separately.
`mesh_join.mix` collects this public credential from the node or configured
desk guest and includes it alongside the D2 credential and any WG credential.
Desk key authoring is available independently of the guarded desk distributor.

### Routed members and WireGuard artifacts

A routed member uses its signed `mesh_ip` directly over the routed subnet.
Every active Bus member needs a current D2 credential. To enrol a routed
member, pass `-` in place of the WireGuard public key:
`mix _bin/mesh_join.mix node-a - /home/user/inventory.mix`. Epoch windows and
closed-key checks apply to credentials that are present.

For meshes that specify a WireGuard overlay, a full seal writes the hub
interface with peers for active members whose WG credentials are current at
the signed epoch. The hub must have a current WG credential, and each active
member with a current WG credential must have a `mesh_iface` entry.
Routed and expired members have no WG peer or client config.
They still appear in the ordinary Bus rosters when active and Bus-enabled.
The public sealer writes the hub file; client configuration is managed
separately. The sealed `[Peer]` stanzas are the deployment comparison point.
Each contains the member name in a comment, its `PublicKey` and `AllowedIPs`.
A deploy tool can also call `mesh_lib.hub_wg_peers(verified.inventory)` for the
exact same records, including both current keys during an overlap. Compare
these records with the deployed peers before applying a new configuration.

Optional member `endpoints` are signed fallback locations, each with numeric
`addr` and `transport: "tls"` or `"ws-wg"`. Routed TLS addresses may differ
from `mesh_ip` during migration. Duplicate typed address/transport pairs,
hostnames, unknown transports and ports outside 1..=65535 are refused. This
change exposes locations without dialling them. Missing endpoints preserve
the existing routing view and behaviour.

`mix mesh verify inventory.signed --genesis-pub genesis.pub` prints the
authenticated payload JSON and exits non-zero on refusal. Use
`--genesis-pub-base64` for a literal public key; omitting both uses the
signer's secrets-DB root. Existing `--json` report and `--include-payload`
options remain available. The v1 JSON report adds `discovery` without changing
the format identifier or existing fields. It contains one object per strict
routing member in signed order: `name`, signed `bus` (boolean or null if
absent), signed `status` (string or null if absent), `d2_keys`, `bus_tls_keys`,
and `endpoints`. Keys use inventory base64 encoding and the shared selectors
at the accepted epoch, preserving selector order. Parsed endpoints retain
signed order as `{"addr":"198.51.100.5:4200","transport":"tls"}` or
`{"addr":"192.0.2.5:4200","transport":"ws-wg"}`; absent endpoints are
`null`, while an explicit empty list stays `[]`. Invalid endpoints fail verify
with `endpoints_invalid` and identify the member.

Closed keys and tombstoned records must stay in
authored inventories; reload also checks against the currently accepted
inventory, without persisted key history. Every accepted `d2` and `bus-tls`
key must remain under the same purpose. If all its accepted records are
tombstoned or closed at the accepted epoch, every candidate record must be
tombstoned or closed at the candidate epoch; future and bus:false staging
cannot reopen it. Overlapping keys and rotation to a new key remain legal.
A second record of the same key must overlap the first; abutting windows are refused.
Recover a refused reload by signing a higher epoch with the retained records
restored. This protection carries only the process's accepted snapshot:
restarting resets key history to the signed inventory on disk. The persisted
epoch baseline still refuses older inventories.
- `noded` is the broker each node runs.

`noded` is found under the remote node's reported prefix.

## Checks

DNS overlays accept `published` (A, MX, mail SRV and PTR) and optional
`published_address_only` (A and PTR only). Owners must be unique across both
lists, declared active inventory members and have numeric entries in `serials`.
Only `published` requires `bus:true`, because it advertises mail services.
An `extra` entry for an address-only owner is refused, not silently dropped.
For example: `published_address_only: ["desktop"]` with `serials: {desktop: 1}`.
`mesh_gen preview --out DIR` writes unsigned DNS output to `DIR/zones.mix` when
the overlay and header exist; seal and `mesh_zones_check` share the same recipe.

System-target sync normally verifies through the local broker first. A member
whose address moved is verified on the target over SSH. The same fallback
applies to a member new in this epoch (no D2 credential admitted it at the
previous epoch) when the local broker answers "Unknown mesh node". Other
routing failures stop the rollout. Both paths require verified posture and
the exact epoch and canonical inventory hash, and each target logs its path.
Before publishing the canonical inventory, every member verified over SSH is
checked again over the Bus, once every node runs the new epoch.
Run `mix tests/new_members_test.mix` with the mesh environment set for offline
policy, probe and DNS fixtures. It never contacts a broker or SSH host.

On a controller outside the mesh, configure `_etc/mesh_sync.conf.mix` as

```mix
{mesh_sync:{schema_version:1,expected_mesh:"example.org",remote_only:true}}
```

Omit `local_node` in this mode. The controller reads its trust anchor from
`$MESH_HUB/_etc/mesh/genesis.pub`. An absolute `genesis_pub` in the
`mesh_sync` map overrides the default. The controller retains its local
freshness witness and verifies each target's epoch and hash through that
target's broker. The optional `local.roots` sets the controller's witness
location through its `var` root. The controller uses the interpreter's system
roots when `local.roots` is absent. A dry run reports read-only signed-endpoint
findings for system targets when the system inventory specifies a broker
port. Desk targets are previewed without guest operations.

When the authenticated proposal moves a member to a different `mesh_ip`,
`mesh_sync` updates the target's `etc/noded/service.env` and
`etc/node.conf.mix` together before restarting the broker. It preserves
comments, the node's choice of `wg_ip` or `mesh_addr`, and the port in the
literal `LISTEN=` assignment. The assigned address must already be
available in the target namespace. The rollout checks the broker's bound
address as well as the verified epoch and hash. A retry accepts address files
at either the last completed address or the proposed address, including a
partially placed pair.

`mix _bin/mesh_targets.mix TARGETS.conf.mix` previews explicit system and
desk target paths without contacting a host or writing anything. Optional
`--probe` uses the existing native SSH/Mix path and a namespace stdin pipe to
query only noded.info and noded.peers as the session account. It requires an
`MESH_HUB` and the explicit per-node interpreter/root settings above; missing
node settings raise `MESH_LAYOUT`. Process success is reported separately from Bus
reply codes; neither is an admission or deployment verdict. The version1
schema has `project` and a nonempty `targets` list. Each target has `node`,
`host` (an SSH alias) and `kind` (`system`, `desk` or `desk-server`). A desk also names its
`account`, integer `session` from 1 to 6, and `profile` as one direct
child of `/var/lib/<project>`. See `tests/targets.conf.mix`.
A desk using nspawn names its `machine` (the default `transport:"machine"`).
A Proxmox CT desk uses `transport:"pct"` and an integer `ctid` in its place.
The target's `host` is the Proxmox host's SSH alias. The host needs Mix and
permission to run `sudo -n pct exec`; optionally set `host_mix_bin` in the
nodes config when the host uses a different Mix path from the guest.

The model distinguishes the host SSH endpoint from the admitted node and the
container namespace. It derives profile-local genesis, seed, inventory and
anti-rollback baseline paths and `noded@N.service`. The distributor integration
uses the checked worker for schema 1 CT inventory sync and leaves the existing
nspawn mutation and schema 2 preview guards in place. Existing read-only
probes remain available.
Run `mix tests/targets_test.mix` for the hermetic model checks.

### Separate broker principal preview (schema 2)

Schema 1 retains the existing single-account description. Schema 2 is an
opt-in, read-only identity contract: desk entries use `client_account` and
`broker_account` instead of `account`. Both must be unprivileged and different.
The desktop account remains the citizen execution identity. The broker account
is resolved independently by native clients; it is never inferred from the
socket's owner. System entries retain their existing description and transport.

```mix
{schema_version:2,project:"example",targets:[
  {node:"desk-a",host:"host-a",kind:"desk",machine:"desk-a",
   profile:"/var/lib/example/broker-a",session:3,
   client_account:"desktop",broker_account:"noded",
   admission:"enforce"}
]}
```

The desktop runtime remains `/run/example/session/3`. The explicit broker
endpoint is `/run/example/broker/3/noded/bus.sock`, reached through root-owned
ancestors and a broker-owned 0711 leaf. The broker's private witness directory
is owned by its dedicated UID with mode 0700. The desktop must not share that
UID or its private group. The public `etc/client.conf.mix` contains only node,
mesh, WireGuard address, broker port and explicit Unix endpoint; the private
broker node configuration and seed are separate. A citizen job sets the public
client config and broker account, and does not set the broker's private VAR.
Existing application state/runtime environment is not migrated by this model.

`_lib/broker_identity.mix` validates resolved identity metadata, exact protected
directory snapshots and matching broker/public-client configurations without
performing I/O. `tests/broker_identity_test.mix` uses synthetic distinct IDs;
it is not an OS ownership or monotonic-witness isolation test. Schema 2 remains
`mutation_supported:false` and the remote worker explicitly refuses it. No
account, unit override, endpoint or profile is provisioned by this source.

Activation still requires separate UID/group provisioning, a dedicated effective
broker environment and unit contract, native namespace ownership/adversarial
replay tests, the independently reviewed Bus server-PID pin, and one complete
reviewed distributor path. Existing system units and single-account desks are
unchanged. Neither this preview nor schema 1 establishes resistance to a
compromised desktop account until those isolation gates pass.

`_bin/name_gate.mix` fails when a project or site name appears as a literal in
this tree. Run it before a merge.

The pure `stdin_job` helper describes namespace invocation and profile context.
It separates source/bindings from process argv and distinguishes administrator
from session-account jobs. It performs no execution and does not enable a
distributor write path. Its namespace stdin, account and profile boundaries
are covered by hermetic tests.

## Guarded desk distributor draft

Both `mesh_sync` and `mesh_d2_seed` now consume the same optional private
`$MESH_HUB/_etc/mesh_targets.conf.mix`. Without it, existing system-node dispatch
is preserved. When present it must describe **every** fleet roster node exactly
once; system entries retain `host == node`, and desk entries explicitly state
`admission` (`off`, `observe` or `enforce`). Omission or
malformation cannot silently fall back to system paths. For example:

```mix
{schema_version: 1, project: "example", targets: [
  {node: "hub", host: "hub", kind: "system"},
  {node: "desktop", host: "example-host", kind: "desk", transport: "pct", ctid: 123,
   profile: "/var/lib/example/desktop-bus", session: 3, account: "desktop",
   admission: "observe"}
]}
```

This describes prepared targets; it does not create accounts, profiles, units,
network routes or membership. Use a **fresh dedicated noded profile**, preserving
the desk's old anchor/baseline and all app/settings data. Profile, etc, etc/noded
and var directories must be root:session-group0750; var/noded must be
session-account:session-group0700. Existing distributor-owned files must be
root:session-group0640. A baseline, when present, stays account-owned0600 and is
never copied, deleted or reset by these tools. Root-controlled ancestors and
native binaries are mandatory.

The namespace-local `noded@N.service` must retain one native `Type=simple` start,
`KillMode=control-group`, its session runtime directory, and the declared account.
Its **last mandatory** EnvironmentFile is the root-owned0640
`<profile>/etc/noded/service.env`, containing only these literal assignments:

```text
EXAMPLE_ETC=/var/lib/example/desktop-bus/etc
EXAMPLE_VAR=/var/lib/example/desktop-bus/var
EXAMPLE_NODE_CONFIG=/var/lib/example/desktop-bus/etc/node.conf.mix
EXAMPLE_RUN=/run/example/session/3
EXAMPLE_BROKER_ACCOUNT=desktop
EXAMPLE_NODED_URL=
```

The profile environment may also carry the authenticated member's literal
broker endpoint, for example `LISTEN=192.0.2.14:4200`. During a move it may
still carry the accepted IP before placement. Sync updates the assignment
together with the profile node config and checks both before restart.

The empty broker URL prevents inherited host/desk overrides; native clients read
the explicit node configuration. That root-owned0640 config must match the
authenticated node, mesh, WG address/port, roster path, Unix socket and explicit
policy. Service environment, static executable/argv, runtime uid/environment and
binary hashes are checked independently. Runtime pid/timestamp fields do not
change the static unit fingerprint. Installed native Mix must expose all needed
filesystem-event and transaction primitives; no alternate interpreter is used.

Seeds travel as data through native SSH/Mix stdin and a namespace pipe, never
source argv or a second broker. `mesh_d2_seed` keeps its verified-inventory,
coherent secrets snapshot and current-public-key checks; it writes a root-owned
seed provenance receipt and **never restarts**. The receipt is deployment
provenance, not an independent authority: `mesh_sync` checks its seed hash/key
against the current authenticated D2 credentials before installing inventory.
Existing system seed dispatch retains its private file transport.

The worker snapshots preimages in protected `<profile>/.mesh-rollout/<token>`
directories, records absent files, uses exclusive staging beside destinations,
rechecks preimages and verifies publication. Failure logs identify the proposed
receipt path even if transport dies. Seed/roster preimages can be restored only
if no concurrent update occurred; once inventory was published, recovery requires
a higher signed epoch. The existing single-writer proposal, hubs-last order and
canonical-cache rules remain with the owning distributors.

Desk restart waits on native filesystem events for its new broker socket, with
a whole-operation deadline, not polling. A fresh session-account interpreter
checks local node/WG identity and verified mesh/epoch/hash. This is local rollout
verification; production acceptance still requires addressed cross-node ABP and
the separately reviewed WG, service/client environment, canary and rollback plan.

Run `tests/desk_ops_test.mix` for real native filesystem failure/restoration
fixtures and `tests/desk_flow_test.mix` for typed executor order/failure, unit
binding and generated-source/RPC fixtures. Neither contacts production SSH,
services or secrets. A real disposable namespace exercise remains a separate
proof requirement before claiming deployed readiness.

Run `mix tools/mesh/tests/all.mix` from the checkout root for the offline
suite, including a temporary signed SDN seal, CT dispatch, remote-only anchor
selection and address-move retries.
