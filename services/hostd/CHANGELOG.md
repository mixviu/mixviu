# hostd contract changes

## 0.1.0 (draft)

- Read commands `host.info`, `net.state`, `hostd.status`, `hostd.receipt` on the
  local socket and the Bus; retained `hostd.info` topic.
- `hostd.freeze` accepts any local caller. Writes and `hostd.thaw` require
  uid 0 or group `hostd` on both the socket and verified Unix Bus, read
  afresh from local passwd/group files. Bus uid/gid come only from the
  verified principal; absent principals fail closed. The Bus lane is bounded
  and supervised, with no TCP fallback. Reads and socket mode 0666 stay open.
- Ambiguous caller account names or uids and duplicate `hostd` groups fail closed.
- Granted write commands have
  receipts, health-checked rollback and per-caller and host-wide rate limits.
  Mesh-origin writes stay refused.
- Desk power commands take an explicit `{desk}` argument. Unit control takes
  `{unit, action}`. Socket access is open to all local accounts (mode 0666).
- Local socket: NUL-framed JSON, kernel caller identity read per request,
  per-uid connection cap, connection lifetime, read and write deadlines. A
  caller over the cap gets rc 10, status `busy` and a hint; its request is
  not run.
- `hostd.status` reports freeze state and caller origin.
- Write command `net.wg.apply`: networkd-native WireGuard, key made and kept by
  hostd (0640 root:systemd-network, never returned), the handshake dead-man
  check. The unit gains `CAP_CHOWN` and `CAP_NET_ADMIN` for it.
- Write commands `net.wifi.scan` and `net.wifi.connect` through iwd: no files,
  the passphrase only through a one-connect agent, put back by forgetting
  and reconnecting.
