# noded changes

## Unreleased

Every `services.registered` notice on `noded.props.changed` carries a
top-level `reregistered` list: the names in `new` that registered since the
previous notice, sorted and always present (`[]` when none). A service that restarts inside the 100 ms change cap, or registers
again under its own name, used to leave both lists alike, so the shell and
the scene panel read every service again on each notice; they now read only
what arrived or is listed. A name that registers again under an unchanged
roster publishes such a notice as well. The ids stay off the wire, and a
reader that sees no field, from an older noded, reads as before. A native
session that attaches again under its name, as after a resume, is listed the
same way: its attachment stands in for the registration id it never has.

An operator can allow another node's maild for good, for chat between nodes:
`maild.peer.hello`, `.line`, `.person` and `.withdraw`, for the service `maild`
only. Every other `maild.` command still takes only an allow that ends.

## 0.18.3

Add a structured rejection body to the different-channel `noded.register`
collision refusal: `{"schema": "noded.registration-rejection.v1",
"error_code": "NAME_TAKEN", "message": …}` alongside the unchanged `rc=10`
reply and `error` header. The body is additive only — ABP framing, return
codes, admission refusals and session transcript bytes are untouched — and
lets clients classify a collision without matching diagnostic text. The bus
client decodes it through a bounded typed envelope whose classification is
pinned by noded and bus tests.

## 0.18.2

Transplant the native broker, session authority and mesh routing to the MixOS
workspace. Preserve ABP commands, admission domains and session transcript bytes.
Use strict MixOS configuration and owned shutdown signalling.
