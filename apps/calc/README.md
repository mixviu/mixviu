# Calculator

Launch **Calculator** from the desktop, or run `/opt/mix/bin/calc`.
It uses the native Viu host, shared CSD frame, fonts, icons and theme roles.
The window follows the session's light/dark appearance; its header also offers
a window-local mode toggle and Backspace.

Type digits, decimal point, `+ - * /`, Enter or `=`. Escape clears all;
Delete or C clears the current entry. Tab and Shift+Tab move the accent focus
ring; Space presses that key. The top-left key shows C during an operation
and AC after a result. The header arrow removes the last typed digit.

Arithmetic is immediate, from left to right: `2+3*4` gives `20`. Repeat equals
reuses the last operator and right operand. For addition/subtraction, `%` is
relative to the left operand (`200+10%` gives `220`); otherwise it divides
the current entry by 100. Division by zero and overflow show Error; the next
key starts afresh.

Mix numbers are binary floating point. Entries retain their typed decimal
text, up to 12 digits. Completed results round to 12 significant decimal
digits; `0.1+0.2` displays `0.3`. This is bounded calculator precision.
Results above magnitude `1e99` show Error. Small results can use scientific
notation. Long displays shrink their text and elide if necessary.

`core.mix` owns pure arithmetic and entry behaviour. `scene.mix` describes
the display and five keypad rows; the zero spans two key widths. `model.mix`
projects state into that scene. `app.mix` handles native events and publishes
models. `actions.mix` validates the agent interface; it shares the same core.

With the app running, use the Bus:

```mix
send calc calc.actions body={}
send calc calc.execute body={expression:"0.1+0.2"}
send calc calc.execute body={id:"calc.press",params:{key:"="}}
send calc calc.read body={}
send calc calc.clear body={}
```

Expression input is a restricted key sequence, never evaluated as Mix code.
It accepts decimal numbers, a leading minus, the four operators, `%` and an
optional final equals. It has the same left-to-right semantics as the keys.
An expression stops at its first arithmetic error; the next separate key or
request can clear that error. Whitespace may separate tokens, but cannot split
a number.
Invalid requests return rc 10 with an error code and leave state unchanged.

Standalone checks: `mix apps/calc/core-test.mix` and
`mix apps/calc/bus-test.mix`. Both are discovered by the existing app pool.
The `lib-viu` integration test `calc` exercises actual handlers, native key
names, scene lint and light/dark layout. Run Rust checks through CBC using
`mix tools/calc_check.mix` on the worker.
That script also enables `test-support` for the real-broker/native-input test
and enforces the standalone core suite's five-second limit.
