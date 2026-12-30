# Settings reads, imports and topics

`settings.get` on `settingsd` accepts `{binding, keys?, prefixes?, prefix?}`
for the default `values` view. It returns `binding`, `incarnation`, `revision`,
`values` and `resolved`, along with status fields. Selectors are unioned and
deduplicated. Prefixes match whole dot-separated segments. The singular
`prefix` still supplies its `changed_at` stamp where available. Omitting
every selector returns the entire values view and logs a debug message.

`settingsd.desktop.delta.<profile>` is node-local and non-retained. The
authority and each mirror emit one event when their revision advances:

```text
{schema: 1, binding, incarnation, prev, revision, changed, resolved?}
```

Both revisions are canonical decimal strings. `prev` is the publisher's
preceding revision. An authority advances by one, whereas a mirror can
jump to a newer authority revision. `changed` maps just the moved keys to
their new filled values, including `null` where a scoped read returns it.
A changed path unknown to the publisher's registry also carries `null`.
An advance with no moved values has `changed: {}`. When any of `mode`,
`accent` or `source_digest` moves, `resolved` carries just those members.

Subscribe first and buffer events until a scoped read returns. Drop events
with a different binding. For the same incarnation, drop revisions at or
below the held revision. If `prev` equals the held revision, apply the
selected keys and advance the fence, even if no key matched. For a gap, a
new incarnation or `bus.connected`, read the scope again.

When settingsd starts, reconnects to its broker, or detects a failed or dropped
delta publication, it sends a repair fence at its current revision without waiting
for a write. The fence has `prev` equal to `revision`, `changed: {}` and no
`resolved`. A follower reads its scope again even at the same revision,
since a settingsd restart can keep both the stored incarnation and revision.
A mirror waits for its attach to resolve before publishing. Failed attempts
retry with backoff while connected. `settings.status.delta_publish_failures`
counts failed attempts, including broker-reported drops, since settingsd started.

The retained `settingsd.desktop.snapshot.<profile>`,
`settingsd.desktop.look.<profile>` and
`settingsd.desktop.keys.<profile>.<prefix>` keep their schema 3 bodies.

## Session binding and scoped writes

Set `MIX_SETTINGS_PROFILE` before starting the session. The desk unit falls
back to `default`, and the Rust and Mix binding helpers share that fallback
through `default-profile.mix`. A selected profile needs
its own provisioned settings store. The scoped helpers capture the binding
and accept only matching replies and deltas.

Use `settings::consumer::ScopedFollower` in Rust or
`libraries/settings/mix/scoped.mix` in Mix to follow 1–64 exact keys. The
caller runs the returned subscribe work on its receiving connection, then the
targeted read. Feed deltas while the read is in flight and return its reply
with the work ticket. A fence buffered during a read triggers one repair read
even if the reply has the same incarnation and revision. Feed verified local
`noded.props.changed` deliveries through the registration handler and pass
connection changes to the follower. A failed subscription or read waits
for a settingsd registration or a reconnect. A registration also invalidates
an already confirmed scope, and a registration received during a read schedules
one fresh read even if that read fails. A failed retry waits for more lifecycle
evidence. The follower refuses edits with a retry hint until
the scope is confirmed, then builds an ordinary `settings.apply` request with
the current fence. It never polls.

## One-time imports

`settings.import` accepts `binding`, `group`, `source`, up to 64 `changes`
and optional `seed_ambiguous` (a list of destination keys). Each migration
registers one group, source identifier and set of allowed destination paths.
The importer maps its source fields to those paths. Set
`copy_to_profile: true` when explicitly copying an unscoped legacy source
into a profile other than `default`.

The authority preserves existing values and claims from explicit writes and
resets recorded while the group is eligible. Keys with ambiguous older
history need individual opt-ins. An empty batch records a completed skip.
The authority stores its `imported`, `kept` and `refused` results in
`state.imported.<group>` in the same commit as the imported values. If the
resulting batch violates a coupled constraint, the whole request is refused
and can be corrected. To recover a missing reply, repeat the import or read
that exact marker key with `settings.get`. A completed marker returns the
original outcome through restarts and receipt eviction. Per-key refusals have
a `code` and a `hint` and remain in the completed outcome. A completed reply
also reports the authority's current revision and whether publication is pending.
