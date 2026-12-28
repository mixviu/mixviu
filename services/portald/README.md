# portald

The MixViu desktop portal on the session bus: `org.freedesktop.portal.Settings`, answered from settingsd; `org.freedesktop.portal.FileChooser` version 4, forwarded to `files.choose`; and with `--screencast` `org.freedesktop.portal.ScreenCast`, monitor sources from viud screencopy delivered as PipeWire video nodes.

FileChooser serves `OpenFile`, `SaveFile` and `SaveFiles` on the existing
Desktop object for trusted unsandboxed callers, including rfd. DOpus must
serve `files` (`dopus --choose-service`) on the same native Bus. Missing or
lost providers answer Response 2. Each caller owns its Request; Close or a
disconnect cancels it without a Response. Byte paths keep their exact bytes.
The bridge subscribes before forwarding and recovers missed outcomes using
the contract's temporary five-second list/result check.

`cargo test -p portald` runs mapping, lifecycle and private D-Bus/noded tests,
including early outcomes, timeout, Close, token reuse and provider loss.

Documentation: <https://mixviu.ai/portald/> — source [`docs/portald/README.md`](../../docs/portald/README.md).

portald writes no toolkit files. GTK and Qt follow settingsd through
[`services/exportd`](../exportd/gtkqt.md); with
`appearance.export_toolkits` false the portal states no preference.

## Notifications

On the same session connection, portald owns `org.freedesktop.Notifications`
and serves `/org/freedesktop/Notifications` (specification 1.2), forwarding
Notify and CloseNotification to notifyd through the native `notify` citizen.
An existing notification owner is logged and the portal continues.
Capabilities are `actions` and `body`: body text passes through as given.
The first four action pairs are retained; empty labels use the key. Positive
timeouts are capped at 24 hours; zero and -1 use notifyd defaults.

IDs are private to portald and replacement and close require the creating
D-Bus sender. ActionInvoked and NotificationClosed are unicast to that sender.
Mappings are removed on settlement or sender disconnect, with limits of 256
per sender and 1024 total. notifyd failures return errors naming notifyd.
Summary and body text are never logged. Sender departures are handled by
`NameOwnerChanged`; native Bus lifecycle events retire stale mappings.
Notification state follows events without periodic reads.

## Secret Service

`portald secrets` serves `org.freedesktop.secrets` in the optional
`portald-secrets@.service` system unit. The unit ships disabled and requires the
session environment. The process disables dumps before connecting and requires a
broker with unit-name binding. The unit passes `--require-broker-unit`. The
face verifies the broker for its own system unit instance and waits for the
store to confirm its broker check before taking the D-Bus name. The
`--allow-unbound-test-broker` flag is for
synthetic fixtures and is reported in `portald-secrets.status` and the log.

There is one collection, `login`, with the `default` alias. Collection
`Created` and `Modified` are both zero (unknown). Item timestamps come from
`secret.item.info`. The store owns the items and lock state. A store fault or
outage is reported as a D-Bus failure. See the [store contract](../secret/README.md).

KWallet 6 uses this service when `kwalletrc` has `Enabled=false` in `[KSecretD]`,
and its default wallet is then `Login`. KWallet refuses requests for other
wallet names such as `kdewallet`. A MixViu desk does not start `kwalletd6`
automatically.

D-Bus Lock returns an empty list for a key-file collection. Passphrase
collections forward Lock to the store. When a call encounters a recoverable
storage fault, the face tries unlock once before repeating the call.
An item change may have been made even if the call times out.

The face sends property invalidations with names only and reads properties
from the store on demand. A full property read returns one error on a store
fault, so a client cannot mistake an empty property map for a healthy store.
An occasional read repairs gaps in the item path set. The face keeps the D-Bus
name across store and broker restarts.

Restarting the face ends its sessions and prompts. Clients see the name's
owner change. Prompts of the old process receive no further `Completed`
signal. Prompt state lives in memory.

Session keys and owned secret buffers are cleared when released. D-Bus message
buffers in zbus, the D-Bus daemon and clients, native Bus frame buffers, and
temporary copies inside the crypto primitives have independent lifetimes.
Plain sessions carry clear values over D-Bus.
