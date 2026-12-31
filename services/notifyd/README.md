# notifyd

The desk's notifications as a Bus service: agents and apps post them, optionally with buttons, and get back what the human did.

`notify.send` accepts `actions: [{id, label, confirm?}]` (up to four).
`confirm` is optional and must be a boolean when supplied, including on restored
records. It is stored and published unchanged with the action. Existing actions
without the field keep their shape. Use `confirm: true` for destructive actions.

The toast ignores action activation for 1000 ms after appearing or changing
content/layout. A confirming action first displays `Confirm: <label>`; a second
activation within five seconds answers. The changed label also settles for
1000 ms. Another button, closing, dismissal or expiry disarms it. Pointer and
keyboard activation share this guard; there is no default confirmation key.
The surface handles `confirm` independently of the service's caller check.

## Answers from a person

`notify.send` accepts an optional boolean `human_only`. When true, both
approval and rejection require a local `scene-toast` or `scene-notes`
caller reporting `viu_input: "physical"`. The scenes take that label only
from the local shell. Other presses return `HUMAN_ONLY` with a `hint` and
leave the question open. Omit the flag or set it to false for the usual
local and mesh actions. Dismissal, withdrawal and expiry never grant permission.

`notify.get`, `notify.changed` and `notify.list` history include the flag
when supplied. For a button action, `outcome.press` records the broker's
`from`, `broker_origin`, `broker_connection`, `broker_peer` and `broker_service` fields and the
reported `viu_input` (`physical`, `bus` or `unknown`). Older outcomes can
lack this record. Agentd leaves an unverified answer pending until a
person responds or the permission's own deadline expires. A press at or
after the notification deadline returns `EXPIRED` (rc 15), even if the
expiry task has yet to run.

Update notifyd, the viu shell and both scenes before or alongside agentd.
An older shell or scene cannot report physical input. The updated scenes
log `HUMAN_ONLY` when notifyd refuses a press. Workshop and the terminal
remain available until the deadline.

This checks how viu classified the input. A program running as the same
user could report a press that never happened. Input on the agent seat, the
default for `comp.input.*`, counts as `bus`. Input sent through `comp.input.*`
on the human seat still looks physical to viu. The seats also share keyboard
focus: a button an agent focused with `Tab` takes the person's Enter as theirs.
Proving a
person pressed this button requires a viud proof bound to the request.
`outcome.press.viud_proof` is reserved for that proof and is currently null.

At most eight notifications with buttons can be open at once. The next one with
buttons is refused with `TOO_MANY_OPEN` (rc 16) and a `hint`. If no answer is needed, send
it without `actions`: it doesn't count towards the eight, and with
`urgency: "critical"` the toast keeps it until someone closes it, for a day at
most; after that it stays open on the Notifications page. Otherwise answer one,
or withdraw it with `notify.close {id}`. At 200 open notifications of any kind,
every new one is refused the same way; `notify.close_all` closes those that
have no buttons.

Documentation: <https://mixviu.ai/notifyd/> — source the component manual (not included in this source tree).
