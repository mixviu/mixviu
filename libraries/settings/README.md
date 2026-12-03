# settings

Headless desktop settings types, validation and resolution, and the shared consumer.

The live Input settings for window focus are `window.focus_follows_cursor`
(Bool, default true), `window.focus_delay_ms` (integer 0–2000, default 250,
used only with pointer focus), and `window.click_raises` (Bool, default false,
independent of the focus mode). Preferences exposes these together under
Desktop → Window management. Stored explicit values override the defaults.

Documentation: <https://mixos.dev/settings/> — source the component manual (not included in this source tree).
# Registry transitions

Every registry bump declares its defaults, remaps and retired keys beside the
registry. See [data migration and integrity rules](../../docs/settings-transitions.md)
for the transition table, receipt format and exact kept-copy rollback procedure.
