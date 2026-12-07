# Agent cursor and Stop

The agent seat has a compositor-owned cyan arrow and a short name tag. It
appears after pointer input and disappears at the existing idle deadline,
on `comp.input.pointer.off`, or when agent input is cleared. Held buttons
and pointer grabs retain the existing idle rules.

The fixed seat palette is cyan `#38BDF8`, violet `#A78BFA` and green
`#34D399`; the single agent seat uses cyan. Amber remains the OSD provenance
mark. `comp.props.get` at `input.seats.agent` reports `colour` and `label`.
Current Bus admission supplies credentials and session identifiers but no
holder display name, so the label is `Agent`. Neither label nor colour is
taken from client cursor surfaces or caller arguments.

**Super+Shift+Escape** stops agent input, even with ordinary compositor
interception disabled. It releases agent keys and buttons, cancels queued
agent work and removes the pointer, without clearing the human seat.
The compositor publishes `comp.agent.stopped` with `seat: "agent"` and
`event_seq`. A session runner can subscribe to end its session and grants.

Users can assign `comp.agent.stop` to a user key through the existing
`keymap.v1` mechanism, for example a physical F12 row (`code: 88`) with
`action: "comp.agent.stop"`, `service: "comp"` and `args: {}`. It is
handled inside the compositor, without a Bus round trip.

Both `comp.capture.frame` and `comp.record` include the arrow and label
when `cursor: true`, and omit them when false. Session lock hides agent
artwork. The human cursor's artwork and capture policy are unchanged.
