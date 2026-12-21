# Bus Phase 2c discovery lab

Two broker processes use the existing D2 fixture and isolated node roots. A
asserts the calling Unix account and registered service. B takes the command
kind from the recipient's manifest and makes the delivery decision at its
existing membership fence.

## Proving test

`remote_query_free_intent_needs_allow` passed on specimen commit `9c23a51a5`.
The [recorded fixture](fixtures.json) is the oracle's public projection of
16 real call results, 281 caller rows from A, 273 from B and one from B in
observe mode. The fixture uses A, B and `u1` as labels and omits link and
connection diagnostics.

| Step | Result | Evidence |
| --- | --- | --- |
| A/u1 calls `peek` | Pass | rc 0, delivery 1, v2 `peer-admitted`, A/u1, service asserted, agent null, kind `query`. |
| A/u1 calls `poke`, `diary`, `mystery` and `execute` | Pass | All four returned rc 10 `remote_not_allowed` with grant commands in their hints. `diary` was `private`. The other three were `intent`. The delivery count stayed at 1. |
| B grants `poke` to A/u1 for 60 s | Pass | The Mix operator created the grant. The next call returned rc 0 with that allow ID in the principal. |
| A/u2 calls `poke` | Fail for the exact two-UID step | The fixture connects both Rust callers from one process UID. A real A/u1 call refused a grant naming a different account, so the matching rule passed. A second kernel account still needs a fixture. |
| A/u1 calls from an agent-shaped registration | Pass | The ordinary account grant refused it. The `agent: allow` grant returned rc 0 with the matching allow ID and `bound: false`. |
| `execute` grant with `ids: ["a"]` | Pass | `a` returned rc 0 and the allow ID. `b` and a numeric ID returned rc 10. |
| Revoke and expiry | Pass | The next call after revocation returned rc 10. A one-second grant worked before expiry and the next call after expiry returned rc 10. The list was empty. |
| Client-supplied principal and account headers | Pass | The call reached B with the kernel-derived account and broker-stamped principal. The fixture marker appeared in neither. |
| V1-only reader | Pass | The verified reader closed without yielding the v2 delivery or returning success. |
| B restarts in observe mode | Pass | `poke` returned rc 0 with no principal. B recorded `would-refuse`. |
| Caller history on A and B | Pass | Projected operator rows recorded the origin node, account, kind, decision and matching allow ID. The agent claim appeared as a per-boot handle on both sides. |
| Routed-call latency and frame count | Pass | One mesh request and one mesh reply per call in both modes. |

| B's policy | Samples | p50 | p99 | Mesh frames per call |
| --- | ---: | ---: | ---: | ---: |
| Enforce | 256 | 1.844 ms | 3.204 ms | 2 |
| Off | 256 | 1.592 ms | 2.938 ms | 2 |

Each run used sequential `poke` calls after eight warm-up calls. A's
existing mesh request and response observations were paired by correlation
ID. These are end-to-end timings through both brokers and the Mix citizen.
The gate added 0.252 ms at p50 and 0.266 ms at p99 in this run. Both
measurements used the same origin-side assertion path.

## Where the model met the code

- The accepted bridge runs routed RPCs through noded's normal pending-response
  table. The dialled transport's incoming queue handles unsolicited frames
  and has no correlated reply lane. The lab proves the normal routed RPC
  path. Enforce drops unsolicited RPC shapes on the dialled lane.
- Only B knows the permission decision and allow ID. B sends the verdict in
  a broker-owned header on the existing correlated reply. A uses it to
  complete its outbound history row and strips it before client delivery.
- The verified native reader closes its lane on an unsupported principal
  version. The Mix lab citizen explicitly opts into passing the v2 envelope
  as delivery metadata. The typed v1 principal API carries local authority
  only.
- Mix's serve runtime publishes handler names automatically. The lab
  citizen replaces that manifest from its own registered connection after
  startup. This also lets it serve `mystery` without declaring it.
- Caller information uses the history subscription's existing projection.
  The lab attaches it to the existing request observation. An unbound agent
  claim becomes a per-boot handle in both histories. The history dispatcher
  copies projected fields individually, so adding the field to the stored
  row also required wiring it into that copy.

## Questions for the derived build

- Where should clients negotiate principal version, and should a v1 citizen's
  refusal become an explicit reply when the recipient lacks v2 support?
- Should an origin learn the verdict through a receipt on the reply? How
  should its history represent deliveries whose reply never arrives?
- How should Mix publish permission kinds as part of each serve generation,
  and how should the registry and the configured never-free floor constrain
  those declarations?
- How should account lookup, a two-UID fixture and later agent-session
  binding fit together? How should handles be shared with the existing
  history identity map?
- What durable rows should record grants, revocations, expiry and membership
  removal? The lab uses in-memory expiry and traces expired entries when
  looked up.
