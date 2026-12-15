# Bus chat L0

Run the proofs from the repository root with Mix. Each uses a disposable store,
signed lab broker and loopback endpoints. Evidence stays in the temporary
directory printed by the proof.

```text
mix lab/bus-chat/proof.mix
mix lab/bus-chat/attachment-proof.mix
mix lab/bus-chat/mail-proof.mix
```

On CBC, run `mix lab/bus-chat/cbc.mix` through the build service at the pushed
lab commit. It builds candidate binaries and repeats the headless tests. Its
second chat run enables the lab-only socket frame counter. The native
`chat_host` test drives the archived app on its native Jobs and scene owner
against the same private broker.

The service runs with `CHAT_LAB_DB` pointing at its own SQLite file.
`mix --serve lab/bus-chat/chat.mix --name chat-home` leaves the `chat` route
available for the archived app. The other fixtures run the service as `chat`
and call `chat.actions` and `chat.execute` on that route.

The gateway exercises one channel and one outside fixture account.
It submits plain text with JMAP, files replies with maild's inbound filter
and Sieve, wakes on IMAP IDLE, and reads the filed replies with JMAP. The
outside Mix client uses IMAPS and SMTP submission on loopback. The gateway
accepts the fixture address and matches replies to known outbound Message-IDs.
