# dlnad

A DLNA / UPnP AV media server for MixViu, written in Mix: it serves one media directory to TVs and other renderers, and answers on the Bus.

Documentation: <https://mixos.dev/dlnad/> — source the component manual (not included in this source tree).

Requires Mix 0.118.0 or later for offset file reads and discovery sockets.

SSDP is on by default once configured; dlnad requires an explicit config,
`media_root` and IPv4 `listen` to start. SSDP listens on UDP 1900 on every
interface; the multicast join and all sends use `listen`'s interface. It answers
searches only from private, link-local and same-/24 sources and the listed
`renderers`. Set `ssdp: false` to turn discovery off.

Offline tests: `mix services/dlnad/tests/dlna_test.mix`,
`mix services/dlnad/tests/oracle_test.mix` (sanitised VuIO captures), and
`mix services/dlnad/tests/limits_test.mix` (resource policy).

Limits: no GENA notifications; subscriptions are acknowledged but never fired.
Sorting is fixed ascending (folders first), with empty `SortCaps`.
`max_conns` (default 64) evicts the oldest idle connection when full, or closes
the newcomer if all are busy. Renderer history keeps the 256 most recently
seen peers. `announce_s`, `max_age` and `max_conns` must be positive numbers;
`max_conns` must also be an integer.
