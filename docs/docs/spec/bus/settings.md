# Settings reads and topics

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

After settingsd reconnects to its broker, or detects a failed or dropped delta
publication, it sends a repair fence at its current revision without waiting
for a write. The fence has `prev` equal to `revision`, `changed: {}` and no
`resolved`. A follower behind the fence sees a gap and reads its scope again.
A mirror waits for its attach to resolve before publishing. Failed attempts
retry with backoff while connected. `settings.status.delta_publish_failures`
counts failed attempts, including broker-reported drops, since settingsd started.

The retained `settingsd.desktop.snapshot.<profile>`,
`settingsd.desktop.look.<profile>` and
`settingsd.desktop.keys.<profile>.<prefix>` keep their schema 3 bodies.
