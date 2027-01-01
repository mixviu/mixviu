# Calendar alarms

Install the desktop bundle and rendered unit. Enable `alarms@SESSION.service`
for the same session as settingsd and notifyd. Start it once that session is
running. Use a Mix build with `http_stream`'s `on_open` option and a maild
with the Alarm push type, `Alarm/get` and `Alarm/set`.

Set up an enabled account and its password in Email. Email may then stay
closed. The listener uses the same session environment and the same private
`config/secrets.conf.mix` under Email's app root (owner only, mode 0600 or
0400). Editing the account or replacing the password wakes a stopped stream.

`alarms.status` reports account IDs, state, time of the last transition and
ringing counts. `alarms.list` gives the last known ringing rows to the local
owner. Dismissing a card only silences it here. Seen marks it on the server.
Dismissing the card that counts further alarms silences none of them: they
get a card of their own when there is room, and the count shows again when
it changes or another alarm is behind it.
notifyd settles a button immediately, so a failed mark gets a replacement
card with the error and a fresh Seen button.

The listener keeps pairs, display state and notifyd references under
`$XDG_STATE_HOME/mix/alarms` (default `~/.local/state/mix/alarms`).
Only maild decides when alarms stop ringing. After a partial list or a
failed read the listener asks again a minute later, then every quarter of
an hour until an answer is complete. Otherwise it reads only after a push.
