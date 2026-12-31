# Calculator

Launch **Calculator** from the desktop, or run `/opt/mix/bin/calc`.
It uses the native Viu host, shared CSD frame, fonts, icons and theme roles.
The window follows the session's light/dark appearance; its header also offers
a window-local mode toggle and Backspace.

Type digits, decimal point, `+ - * /`, Enter or `=` (including the numpad). Escape clears all;
Delete or C clears the current entry. Tab and Shift+Tab move the accent focus
ring; Space presses that key. The top-left key shows AC for a ready zero or
completed result, and C otherwise. The header arrow removes the last typed digit.
C keeps the pending left operand and clears the current entry to zero:
`9 + 5 C × 2 =` gives `18`, and `9 + C =` gives `9`.

Arithmetic is immediate, from left to right: `2+3*4` gives `20`. Repeat equals
reuses the last operator and right operand. For addition/subtraction, `%` is
relative to the left operand (`200+10%` gives `220`); otherwise it divides
the current entry by 100. Division by zero and overflow show Error; the next
key starts afresh. After `%`, a digit appends to the transformed entry:
`1 % 5` gives `0.015`. A result followed by `±` stays a result, so the next
digit starts a new entry: both `7 = ± 5` and `2 + 3 = ± 5` give `5`.

Mix numbers are binary floating point. Entries retain their typed decimal
text, up to 12 digits, counting the leading zero in `0.123…` (also inserted
when an expression starts with `.123…`) but excluding
the sign and decimal point. Arithmetic keeps the full binary number internally;
only the display rounds to 12 significant decimal digits. Thus `0.1+0.2`
displays `0.3` and `1/3*3` displays `1`. This display policy does not make
binary floating point exact decimal arithmetic.
Results above magnitude `1e99` show Error. Small results and large results
past 12 significant digits can use scientific notation (for example `1e+12`).
Long displays shrink their text and elide if necessary.

`core.mix` owns pure arithmetic and entry behaviour. `scene.mix` describes
the display and five keypad rows; the zero spans two key widths. `model.mix`
projects state into that scene. `app.mix` handles native events and publishes
models. `actions.mix` validates the agent interface; it shares the same core.
Native numpad multiplication arrives as text, rather than a named key. The app
opts into Viu's text events for `*` and ignores the accompanying Shift+8 key
on the main keyboard, so multiplication is handled once. Other printable keys
use the normal key channel.

With the app running, use the Bus:

```mix
send calc calc.actions body={}
send calc calc.execute body={id:"calc.expression",params:{expression:"0.1+0.2"}}
send calc calc.execute body={id:"calc.press",params:{key:"="}}
send calc calc.execute body={id:"calc.read"}
send calc calc.execute body={id:"calc.clear"}
```

The convenience commands `calc.press`, `calc.read` and `calc.clear` also
accept their parameters directly (for example `send calc calc.read body={}`).
They use the same core and argument validation as `calc.execute`.

Expression input is a restricted key sequence, never evaluated as Mix code.
It accepts decimal numbers, a leading minus, the four operators (`+ − × ÷`
or `+ - * /`), `%` and an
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
and enforces both standalone suites' five-second limit and a clean worker fmt diff.

The Edit, View and Help menus come from the same registry as `calc.actions`.
Menu clicks and shortcuts run the same `calc.execute` actions: Copy result
(Ctrl+C), Paste expression (Ctrl+V), Backspace, Clear entry (Delete),
All clear (Esc), Light/dark (Ctrl+Shift+L), and Keyboard shortcuts (Ctrl+F1).
Copy and paste use clipd; paste applies the expression validator and displays
a refusal in the hint line. Ctrl+F1 opens a dialog with the registry shortcut list.
The keypad retains digits, operators, Enter, equals, decimal point and percent.
While help is open, `keyboard_capture` routes key/text events to Mix before
widgets consume them: bare Escape, Enter or Space closes help; other keys are
swallowed. Closed help keeps keypad Tab cycling. The scene declares
`key_focus: "app"`, so Tab, Space and Enter reach the calculator alone and one
press never also acts on a native button.

The default window is 380×553 pt, fitted to the natural keypad and readout.
With a larger text size the text grows to 1.5 times at most, which the keys
still hold. A long number in the readout grows less, so that every digit shows.
The hint and keypad anchor to the bottom with an 18 pt margin, matching the
keypad side padding. Taller windows expand the readout area while keys keep
their 54 pt height. Operator keys use the readout card role in both modes;
equals and the pressed flash use design.accent_button with its foreground role. Focus keeps the card and adds a 2 pt border in the same accent surface role. These roles follow appearance.accent in light and dark. Shared frame and terminal geometry are unchanged.

Bare F1–F24 and Right Ctrl/Alt/Shift-only arrows belong to the operator; calc uses none. The shortcut guard runs in the app_mix pool.
