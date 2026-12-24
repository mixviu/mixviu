# Revision-1 fixture and revision-2 test design

This prerequisite splits historical evidence and test compiler support out of
the authority design-transition PR. Production compilation and
`INTERPRETATION_REVISION = 1` are unchanged.

`libraries/design/tests/fixtures/format6-revision1.conf.mix` was produced by
PR A's unchanged binary at `5143a626dd8da0eaca88e4260c13927adcb5199c` on CBC.
The native settingsd personality opened the existing sealed-profile fixture
using `seed --root <temporary-root> --instance example`. No historical fixture
was regenerated. The output contains non-default authored settings and retains
PR A's original migration receipt.

SHA-256: `112cb1d4aa25572912f2fd92e86364bbe2bd55894455f966b0ddaf8807cda799`.
CBC producer: `20261130-193027-99dc32d7-a1`, `BUILD_RC=0`.
This source commit is fixture provenance, not a shipped bridge gold SHA.

The test-design feature exposes only the isolated #356 window-border derivation.
It never changes the normal compiler. A thread-local test helper applies it to
a copy of the real resolved projection, without a global environment override.
Tests verify the original content/effective seals under current types, non-default
inputs, byte-equality after stripping the added role, and scope restoration.
The following authority PR uses this support to exercise real store paths at
test revision 2. No authority migration or client gates are included here.
