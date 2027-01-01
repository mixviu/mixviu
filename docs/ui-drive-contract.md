# MixViu UI drive contract

The `<app>.ui.*` Bus surface belongs to MixViu. Toolkit adapters implement
this vocabulary; changing a toolkit must not change these names or reply fields.

## Keys and text

`ui.key` takes `key` (a case-sensitive string from the complete JSON list
below) and optional `modifiers` (an array of `ctrl`, `command`, `shift`, `alt`).
Duplicates are harmless; order does not matter. `ctrl` and `command` are
synonyms: both set control and the platform command flag. No other spelling,
case folding or whitespace trimming is performed. Unknown keys produce an
`ARGUMENT` error naming the rejected key. A key is pressed and released in
successive passes, with modifiers held around it. A key event does not itself
insert printable text; use `ui.type` for text entry.

This list is exactly what the Bus accepted before this document existed.
It includes compatibility aliases such as literal space, arrow
symbols, browser key codes and numpad spellings. Numpad aliases do not identify
a separate physical key. Digits use `0` or `Digit0`, not `Num0`.

Exactly `alt` with the space key is refused with `COMPOSITOR_KEY`: Alt+Space
opens the window menu, which belongs to the compositor. The `hint` names the
call that opens it, `comp.window.menu {id, generation}`. In a fullscreen window
the chord is the app's, so there the verb sends it; so it does on a host that
reports no window state.

Shift is explicit: for a terminal control chord use, for example,
`{"key":"2","modifiers":["ctrl","shift"]}` for Ctrl+@,
`6` with those modifiers for Ctrl+^, and `Minus` for Ctrl+_. Characters
without a key name (`@`, `^`, `_`, non-Latin text, for example) travel as text
via `ui.type`, not as newly invented key names. Physical terminal input can
carry a base key with Shift as well as the layout's resulting text. Named
punctuation such as `?` remains accepted without inferring a Shift modifier.

The test compares this list with the toolkit table in both directions.

<!-- key-names -->
```json
["⏷","ArrowDown","Down","⏴","ArrowLeft","Left","⏵","ArrowRight","Right","⏶","ArrowUp","Up","Escape","Esc","Tab","Backspace","Enter","Return","NumpadEnter","Insert","Delete","Home","End","PageUp","PageDown","Copy","Cut","Paste"," ","Space",":","Colon",",","Comma","NumpadComma","-","−","Minus","NumpadSubtract",".","Period","NumpadDecimal","+","Plus","NumpadAdd","=","Equal","Equals","NumpadEqual",";","Semicolon","\\","Backslash","/","Slash","NumpadDivide","|","Pipe","?","Questionmark","!","Exclamationmark","[","OpenBracket","BracketLeft","]","CloseBracket","BracketRight","{","OpenCurlyBracket","}","CloseCurlyBracket","`","Backtick","Backquote","Grave","'","Quote","0","Digit0","Numpad0","1","Digit1","Numpad1","2","Digit2","Numpad2","3","Digit3","Numpad3","4","Digit4","Numpad4","5","Digit5","Numpad5","6","Digit6","Numpad6","7","Digit7","Numpad7","8","Digit8","Numpad8","9","Digit9","Numpad9","a","A","KeyA","b","B","KeyB","c","C","KeyC","d","D","KeyD","e","E","KeyE","f","F","KeyF","g","G","KeyG","h","H","KeyH","i","I","KeyI","j","J","KeyJ","k","K","KeyK","l","L","KeyL","m","M","KeyM","n","N","KeyN","o","O","KeyO","p","P","KeyP","q","Q","KeyQ","r","R","KeyR","s","S","KeyS","t","T","KeyT","u","U","KeyU","v","V","KeyV","w","W","KeyW","x","X","KeyX","y","Y","KeyY","z","Z","KeyZ","F1","F2","F3","F4","F5","F6","F7","F8","F9","F10","F11","F12","F13","F14","F15","F16","F17","F18","F19","F20","F21","F22","F23","F24","F25","F26","F27","F28","F29","F30","F31","F32","F33","F34","F35","BrowserBack","BrowserForward","BrowserRefresh","BrowserSearch","BrowserHome","BrowserFavorites","BrowserStop","MediaPlayPause","MediaTrackNext","MediaTrackPrevious","MediaStop","AudioVolumeMute","AudioVolumeDown","AudioVolumeUp","LaunchMail","LaunchApp1","LaunchApp2","ShiftLeft","ShiftRight","ControlLeft","ControlRight","AltLeft","AltRight","SuperLeft","MetaLeft","OSLeft","SuperRight","MetaRight","OSRight","IntlBackslash","CapsLock","NumLock","ScrollLock","PrintScreen","Pause","ContextMenu","Menu","Apps","Fn","FnLock","Globe","Eject","Help","Power","Sleep","Standby","Clear"]
```

## Tree

`ui.tree` returns an object with exactly `root`, `focus` and `nodes`.
`root` and `focus` are decimal unsigned 64-bit id strings or null. `nodes`
is a flat array in depth-first preorder, following each node's `children`
order. Missing child records are skipped. The root is the window's tree root,
or the first supplied node when there is no explicit root. Before any frame,
the command returns `BUSY`.

Each node has the following fields (nullable fields are present even when null):

| Field | Type and meaning |
| --- | --- |
| `id` | Decimal unsigned 64-bit string, unique within this window tree |
| `role` | Case-sensitive MixViu role string from the vocabulary below |
| `label` | String or null; a plain Label's value supplies its label when needed, and any other node without one takes the text of the label that names it, such as the caption beside a field |
| `value` | String or null |
| `placeholder` | String or null |
| `rect` | `[x0,y0,x1,y1]` numbers or null, window-local logical points, x right/y down |
| `enabled` | Boolean, false for a disabled node |
| `focused` | Boolean, whether `id` equals the tree's focus id |
| `selected` | Boolean or null (not applicable) |
| `checked` | `"true"`, `"false"`, `"mixed"` or null (not applicable) |
| `children` | Ordered array of child id strings |
| `key` | Stable scene node id, or null for a node without a scene identity |
| `depth` | Non-negative integer, root zero |

Logical points are converted to pixels with `window.state`'s pixels per point.
Bounds describe layout geometry; they do not promise visibility or clipping.
Ids are opaque despite their decimal spelling. They remain usable while the
widget identity survives in the current window, with no guarantee across
rebuilds, reordering, removal/recreation, windows or process runs. Re-read the
tree after structural changes. Do not persist ids as application identifiers.

For `ui.tree`, optional `label` filters by case-insensitive substring. `exact:true`
compares the entire label case-sensitively. Optional `role` matches exactly.
Filters retain original ordering, depth, child references, root and focus;
they do not reparent nodes. The focused-node record in input replies uses the
same fields except `depth` is absent.

## Click targets

`ui.click` accepts exactly one of `id`, `label` or `key`. Pass the decimal id
string from `ui.tree` or an exact unsigned 64-bit integer. A `key` matches the
scene id exactly, including repeated-row instance prefixes. Keys identify
scene scopes whose children keep their native accessibility roles and actions.

`label` compares labels and placeholders exactly and case-sensitively. When
neither `within` nor `index` is set, placeholders are considered only if no
label matches.

`within` limits the search to a scope and its descendants. It resolves a
scene key first and tries a label only when no key matches. An ambiguous key
or label is an error.

`index` selects a zero-based match in tree reading order, with or without
`within`. If any label
matches are actionable, only actionable matches count. An out-of-range
index reports `index N of M matches`. Without an index, multiple matches
are an error. Use `ui.pointer` for coordinate-level move, press and release.

## File requester closure

A `files.ui.*` input that ends the file requester gets rc 0 with
`closed: true` and `outcome`, the body returned by its chooser effect.
Inputs queued behind it get rc 0 with `closed: true` and no `outcome`.
An input whose effect reaches the engine after a caller cancel gets the same
closure reply without an `outcome`. An input still waiting when the window is
retired without an effect in flight can receive `CHOOSER_CLOSED`. One still
queued behind it then gets `OWNER_CLOSED`.

`files.view.*`, `files.ui.*`, `files.window` and `files.window.state` take a
JSON object. An empty body and `null` count as no arguments. The `viewport`
may be left out while only one window is open; a command that needs more, such
as the `size` of `files.window`, still needs it. Anything else, such as a bare
id, is refused with `INVALID_ARGUMENT` and does not reach a window.

## Roles

Tree-table scroll bodies use `Table`, labelled with their scene node title
when supplied, otherwise their scene node id. Their rectangle covers the
scroll body so a driver can target it with `ui.scroll`.

The complete supported role vocabulary follows. It retains existing strings,
including roles not emitted by every widget. The adapter maps each explicitly;
new backend roles require a deliberate contract update. A headless fixture
window also pins the roles actually emitted by representative controls.

<!-- role-names -->
```json
["Unknown","TextRun","Cell","Label","Image","Link","Row","ListItem","ListMarker","TreeItem","ListBoxOption","MenuItem","MenuListOption","Paragraph","GenericContainer","CheckBox","RadioButton","TextInput","Button","DefaultButton","Pane","RowHeader","ColumnHeader","RowGroup","List","Table","LayoutTableCell","LayoutTableRow","LayoutTable","Switch","Menu","MultilineTextInput","SearchInput","DateInput","DateTimeInput","WeekInput","MonthInput","TimeInput","EmailInput","NumberInput","PasswordInput","PhoneNumberInput","UrlInput","Abbr","Alert","AlertDialog","Application","Article","Audio","Banner","Blockquote","Canvas","Caption","Caret","Code","ColorWell","ComboBox","EditableComboBox","Complementary","Comment","ContentDeletion","ContentInsertion","ContentInfo","Definition","DescriptionList","Details","Dialog","DisclosureTriangle","Document","EmbeddedObject","Emphasis","Feed","FigureCaption","Figure","Footer","Form","Grid","GridCell","Group","Header","Heading","Iframe","IframePresentational","ImeCandidate","Keyboard","Legend","LineBreak","ListBox","Log","Main","Mark","Marquee","Math","MenuBar","MenuItemCheckBox","MenuItemRadio","MenuListPopup","Meter","Navigation","Note","PluginObject","ProgressIndicator","RadioGroup","Region","RootWebArea","Ruby","RubyAnnotation","ScrollBar","ScrollView","Search","Section","SectionFooter","SectionHeader","Slider","SpinButton","Splitter","Status","Strong","Suggestion","SvgRoot","Tab","TabList","TabPanel","Term","Time","Timer","TitleBar","Toolbar","Tooltip","Tree","TreeGrid","Video","WebView","Window","PdfActionableHighlight","PdfRoot","GraphicsDocument","GraphicsObject","GraphicsSymbol","DocAbstract","DocAcknowledgements","DocAfterword","DocAppendix","DocBackLink","DocBiblioEntry","DocBibliography","DocBiblioRef","DocChapter","DocColophon","DocConclusion","DocCover","DocCredit","DocCredits","DocDedication","DocEndnote","DocEndnotes","DocEpigraph","DocEpilogue","DocErrata","DocExample","DocFootnote","DocForeword","DocGlossary","DocGlossRef","DocIndex","DocIntroduction","DocNoteRef","DocNotice","DocPageBreak","DocPageFooter","DocPageHeader","DocPageList","DocPart","DocPreface","DocPrologue","DocPullquote","DocQna","DocSubtitle","DocTip","DocToc","ListGrid","Terminal"]
```

## Passive frame statistics

`ui.stats` accepts optional `output` (layer output name) and `viewport`
(window id or `root`). It never wakes or repaints a surface. The shell
host supports the root viewport and returns `{available, surfaces}`, with
one `{output, surface, stats}` entry per layer surface; `output` filters
that list. Native single-surface replies retain their existing shape.

A generic `viu run` root reply also includes the
[`launch` map](viu-baseline.md#uistats) with monotonic launch milestones and
the first three recorded frame timings. Asked without `viewport`, it has a `bus`
map too, which counts the Bus events that waited for the app since it started:
`most_waiting` is the most at one time (without the notices `bus.connected`,
`bus.disconnected` and `bus.overflow`), and `lost` is how many never reached it,
in the Bus client or for want of room. With `bus_metadata_v2`, `lost` is only a
lower bound (see
[events and admission](scene-widget-adapter.md#events-and-admission)).

Each available statistics record retains `frames_drawn`, the last 256
frames in `cpu_frame_ms`, and the existing adapter and surface fields.
`cpu_frame_total_ms` sums CPU frame time since the surface started;
`cpu_frame_max_ms` is its maximum since start. Subtract total CPU time and
frame count between observations to calculate a whole-run mean. The
lifetime maximum cannot be subtracted to recover an interval maximum.
The baseline tool stores scroll-only start/end timestamps and statistics
in `workload_run`, and derives frame rate and mean for single-surface
replies using that interval, excluding the idle lead-in.
