# settingsd

The headless native ABP desktop settings authority.

Documentation: <https://mixos.dev/settingsd/> — source the component manual (not included in this source tree).

`settings.palette {binding, mode?, detail?: bool}` is a read with the same
authorisation and `{status, binding, incarnation, revision, palette}` envelope
as the exporter palette. Omit `mode` for both modes; omit `detail` (or pass
false) for the unchanged exporter response. Scheme and contrast come from
the accepted settings record, as before.

With `detail: true`, each `palette.dark` / `palette.light` also has `detail`:

- `roles`: every canonical role keyed by name, with `hex` (`#rrggbbaa`),
  `oklch` (`[L, C, H]`, L in 0..1 and H in degrees), `alpha` (0..1),
  `origin` and the `pairs` involving that role on either side. Values describe
  the quantised sRGB8 output. Roles currently all have origin `derived`:
  they are recipe outputs, not the input seeds. Pins arrive separately.
- `pairs`: `{foreground, background, kind, value, floor, pass}` from
  `design::roles::PAIRS`. `contrast` values are quantised WCAG ratios;
  `lightness_delta` values are absolute OKLCH L differences (minimum 0.02,
  two L points). Normal/high contrast selects the table's corresponding
  floor. Failed pairs stay visible; this read never repairs a colour.
- `duplicates`: groups of role names with identical quantised RGBA values,
  including alpha. Only groups of two or more are returned, sorted by name.

For example, send `settings.palette` to `settingsd` with
`{binding:{instance:"desktop",profile:"default"},mode:"dark",detail:true}`.
Detail and exporter reads have separate per-record caches, both invalidated
when the accepted record changes. The read never writes settings or publishes
an appearance change.
