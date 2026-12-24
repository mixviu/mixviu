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
This is a surface guard: `notify.action` itself retains its existing contract.

At most eight notifications with buttons can be open at once. The next one with
buttons is refused with `TOO_MANY_OPEN` (rc 16) and a `hint`. If no answer is needed, send
it without `actions`: it doesn't count towards the eight, and with
`urgency: "critical"` the toast keeps it until someone closes it. Otherwise
answer one, or withdraw it with `notify.close {id}`. At 200 open notifications
of any kind, every new one is refused the same way; `notify.close_all` closes
those that have no buttons.

Documentation: <https://mixviu.ai/notifyd/> — source the component manual (not included in this source tree).
