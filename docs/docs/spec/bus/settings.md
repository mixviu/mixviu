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
An advance with no moved values has `changed: {}`. When any of `mode`,
`accent` or `source_digest` moves, `resolved` carries just those members.

Subscribe first and buffer events until a scoped read returns. Drop events
with a different binding or a revision at or below the held revision. With
the same incarnation and `prev` equal to the held revision, apply the
selected keys and advance the fence, even if no key matched. For a gap, a
new incarnation or `bus.connected`, read the scope again. settingsd does
not replay deltas after a broker reconnect.

The retained `settingsd.desktop.snapshot.<profile>`,
`settingsd.desktop.look.<profile>` and
`settingsd.desktop.keys.<profile>.<prefix>` keep their schema 3 bodies.
