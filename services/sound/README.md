# Sound

One `mix --serve` citizen, named `sound`, on the session's existing PipeWire
server. `sound.actions` describes typed actions; `sound.execute` accepts
`{id, params}`. Read actions return the shared audio snapshot (outputs in
`sinks`, inputs in `sources`, per-app playback in `streams`). Writes return
`{ok, message}`. `test` waits for the player to exit and reports failure.

Requires pactl (libpulse); test playback prefers pw-play (pipewire), falling
back to paplay (libpulse). wpctl (wireplumber) is available for future work;
the service currently needs no wpctl calls or parser. No linked audio code.
The installed `share/scenes/lib/audio.mix` is the existing volume-lab parser.

settingsd owns `sound.preferred_output` (stable node name or null),
`sound.test_enabled`, `sound.alerts_enabled`, and `sound.test_sound` (chime or two-tone).
The service never stores live volume/mute. Preferred output is reapplied when
it appears; a matching live default absorbs the write's echo. Only local
settingsd publications for the bound profile trigger a refresh. Reconnection
and a five-second retry read the current settings owner before applying.

The original generated chime is covered by this repository's MIT/Apache-2.0
licences. Regenerate with `mix services/sound/generate.mix`; for the alternate,
`mix services/sound/generate.mix services/sound/scripts/two-tone.wav two-tone`.
Neither command plays audio.

Install the rendered sound@ unit and include it in the desk session target,
using the same session environment as notifyd. This PR does not enable units
or change a desk. Confirm the edge tools before enabling the unit.
