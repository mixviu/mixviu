# olmd

The optional Matrix crypto personality of `mixd`, registered as `olm`.
HTTP, room membership, sync scheduling and application policy stay in Mix.

Build the Matrix role with `cargo build -p mixd --features olmd`. The default
feature set excludes it; mail and DNS role builds do not select it. The
installer discovers personalities from `mixd --personalities` and installs
the `olmd` symlink to that same binary. `tools/olmd_gate.mix` separately builds
the crypto service with `CC_FORCE_DISABLE=1`; existing mixd C debt is outside
that standalone build. Maintainer builds run on the build service.

Configure `$XDG_CONFIG_HOME/mix/olmd.conf.mix` (default
`$HOME/.config/mix/olmd.conf.mix`) as strict data:

```text
token_file: "/home/user/.config/mix/matrix/token"
passphrase_file: "/home/user/.config/mix/matrix/crypto.passphrase"
caller: "uid"
max_machines: 4
```

`grant` is reserved and refused. There are no new runtime environment names.
Run as the citizen's user. A dedicated user without agent sessions is
recommended and required for AuditLab.

Calls require a principal received on the verified Unix lane, matching the
effective UID, configured local node and current broker epoch. Names carry
no authority. `olm.open {user_id,device_id}` selects that pair for the calling
connection and takes its feeder fence. Existing opens are idempotent. Other
connections receive `NOT_OWNER` for mutations; admitted callers may read
status, actions and history. Identity uses the connection ID only; PID is a
diagnostic hint. Broker epoch changes void every owner.
Takeover records `owner-changed` with old/new PIDs. This protects against a
leaked server database and other servers; does not protect against code
running as the same user on the agent host.

`olm.sync` receives to-device events, device lists, key counts, fallback-key
types, next_batch and rooms. Each room has `events`, joined `members`, optional
`encryption` settings and `membership_changed`. To-device input is processed
first. Membership changes discard the outbound session. Rotation limits are
persisted through the SDK store and retained as public metadata across device
reset; they also survive ordinary process restarts. The reply contains
decrypted `events` and ready-to-send HTTP `requests`. `olm.sent` acknowledges
each HTTP response. Failed responses remain pending for a later attempt.
`olm.encrypt` returns requests to complete before retrying, or encrypted
content. `olm.decrypt` accepts only caller-supplied `{room,event}` rows.

Every successful decryption includes `trust`: `verified`, `cross_signed` or
`unverified`, derived from SDK verification metadata. Failed events contain
only `NO_KEY` or `MISMATCH` with event/room identifiers, never plaintext.
`olm.status`, `olm.actions` and `olm.history` export no keys or bodies.
Integrity and refusal history have separate bounded stores, so a refusal
flood cannot evict owner changes, resets or machine creation. Refusals
aggregate by reason and UID for one minute, with a count. History is metadata
only, not a durable security audit log. There is no execute verb until Phase
2c; actions declares that exception. Unknown sent IDs are successful no-ops.

Store directories are 0700 under
`$XDG_STATE_HOME/mix/matrix/crypto/<account>/`, defaulting to
`$HOME/.local/state/mix/matrix/crypto/`. `<account>` is the BLAKE3 hex digest
of the user ID; each device has a hash-named directory beneath it. The
instance admits at most four pairs (`max_machines`, 1–4), checking the cap
before creating directories. The passphrase is read through an owned 0600 regular file
descriptor beside the token, outside the entire crypto root. A per-account
file lock excludes concurrent daemon/provisioner store access. The passphrase
is never an argument, environment variable or Bus value.

After restoring a CT or store, explicitly call `olm.reset` with the account
and a **new device ID**, then restore history from server-side backup. The
old store is archived under the crypto root; it is never resumed as the new
device. Open the restored pair to select it, then reset before feeding sync
or sending messages. Reusing an existing device ID is refused. Normal token
rotation must preserve the device ID.

Stop olmd before running the Matrix provisioning script. Its offline
`olmd --provision INPUT_FILE OUTPUT_FILE` helper retains private cross-signing
keys in the encrypted store and emits only public upload requests to a 0600
file. Password authentication and every HTTP call remain in Mix. Backup and
recovery integration follows the separate discovery results; no recovery key
is exported by a Bus verb. SAS and encrypted attachments remain later work.

The protected recipient uses `SupervisedClient::verified_unix`, with fatal
registration rejection and no anonymous fallback. Native hello epoch and
live generation fence queued deliveries across reconnects. Production
logging is pinned to warn before constructing the SDK, overriding inherited
RUST_LOG; the personality exposes no filter reload. No bodies or keys are logged.
