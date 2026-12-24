# Sound

One `mix --serve` citizen, named `sound`, on the session's existing PipeWire
server. `sound.actions` describes typed actions; `sound.execute` accepts
`{id, params}`. Read actions return the shared audio snapshot (outputs in
`sinks`, inputs in `sources`, per-app playback in `streams`). Writes return
`{ok, message}`; choosing a device whose socket is empty succeeds, and the
message says so. `test` waits for the player to exit and reports failure.

Input volume/mute/default and per-stream volume/mute are also writable.
`step_volume {target: out|in|stream, delta: -5|5, stream?}` reads the live
target and applies the panel's existing ceiling (100%, or its current
amplified level, at most 150%). Stream indices must be unsigned integers.

Requires pw-dump and pw-play (pipewire) and wpctl (wireplumber).
Reads use one graph snapshot; writes resolve stable device names against
that snapshot before passing node IDs to wpctl. No linked audio code.
The installed `share/scenes/lib/audio.mix` is the existing volume-lab parser.

`toggle_mute {target: out|in|stream, stream?}` toggles the chosen target.

settingsd owns `sound.preferred_output` (stable node name or null),
`sound.test_enabled`, `sound.alerts_enabled`, and `sound.test_sound` (chime or two-tone).
The service never stores live volume/mute. Preferred output is reapplied when
it appears; a matching live default absorbs the write's echo. Only local
settingsd publications for the bound profile trigger a refresh, and reconnection
reads the current settings owner before applying. One `pw-dump --monitor` stream
says when something changes; the service does nothing in between. It tries
again on its own only after a failure, from 5 to 60 seconds apart.
Once applied, the preference leaves later live output picks alone until the
preference changes or the device reappears.

`sound.changed {facilities: [sink|source|sink-input|server|card]}` is published
when any of these change, at most four times a second and never at rest. It
says what kind of thing changed, not the new state: read `state` for that.
Prefs follows it while its Sound page is open.

prefs embeds the panel's native nodes through a bounded `scene-fragment`
browser row. `share/scenes/lib/volume-nodes.mix` is the sole node definition;
`volume-view.mix` supplies its scene and delegates to `models.volume`.
Regenerate the panel document with `mix tools/volume-view-generate.mix`.
Panel and prefs use the same scene/model; their write transports stay separate.

The original generated chime is covered by this repository's MIT/Apache-2.0
licences. Regenerate with `mix services/sound/generate.mix`; for the alternate,
`mix services/sound/generate.mix services/sound/scripts/two-tone.wav two-tone`.
Neither command plays audio.

Install the rendered sound@ unit and include it in the desk session target,
using the same session environment as notifyd. This PR does not enable units
or change a desk. Confirm the edge tools before enabling the unit.
