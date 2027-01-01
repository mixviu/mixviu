# Building scenes with layout.mix

From an app directory, load the same library that ships beside `gold-frame.mix`.

```text
$l=require("../../libraries/viu/mix/layout.mix")
$preview=$l.document("preview","sample",[
  $l.card("root",["reader"],{spacing:"joined"}),
  $l.pane("reader",["Preview"],["hint"]),
  $l.empty_state("hint","Choose an item")
])
```

The empty state above produces this scene fragment inside the document.

```mix
{
  hint:{widget:"control",definition:{id:"hint",kind:"label",label:"",initial:"Choose an item",properties:{weak:true}}}
}
```

## Scene parts

Parts are maps of node ids to ordinary scene nodes. Give every part an id and pass its children's ids in focus order. Supply each node exactly once, including controls you build yourself. A binding such as `"= !$model.ready"` works wherever the corresponding scene port accepts one. Options are optional maps. Unknown names raise `LAYOUT` with the valid names. Choose a spacing or inset by purpose. The library owns the design names.

| Function | Purpose and options | Example |
| --- | --- | --- |
| `document` | Write a scene string from a name, citizen and list of parts. Checks for a root, missing children and duplicate ids. | `$l.document("preview","sample",[$root,$reader])` |
| `nodes` | Combine parts into one node map, refusing duplicate ids. | `$l.nodes([$head,$body])` |
| `pane` | Build a section with titles or a titles binding. Accepts `frame` (plain, dock, sidebar), `focused`, `hidden`, `leading`, `actions`, `on_action`. The leading id goes first automatically. | `$l.pane("reader",["Reader"],["body"],{leading:"toggle"})` |
| `side_list` | Put a list or tree under a sidebar title. Accepts `focused`, `hidden`. | `$l.side_list("places","Accounts","tree")` |
| `tool_row` | Lay out tools in order. Accepts `spacing` (inline, compact, roomy, joined, native, default), `cross_align` (center), `wrap`, `hidden`. Default delegates to the row widget. | `$l.tool_row("tools",["open","save"],{spacing:"compact"})` |
| `card` | Group a column without an outline. Accepts `spacing` (native, joined, compact, snug), `inset` (body, top), `expand`, `hidden`, `scroll`. | `$l.card("body",["text"],{inset:"body"})` |
| `field_row` | Centre a field and its action on the same line. Accepts `hidden`. | `$l.field_row("entry","address","add")` |
| `empty_state` | Show a muted hint or wrapped explanation. Accepts `wrap`, `hidden`. | `$l.empty_state("empty","Choose a folder")` |
| `notice` | Show a status label. Accepts `tone` (hint, quiet, body, warning, error), `hidden`. Use a tool row for a recovery action. | `$l.notice("failure","Try again",{tone:"error"})` |
| `footer` | Group controls at the foot of a dock. Accepts card `spacing` and `hidden`. The parent owns placement. | `$l.footer("foot",["status","editor"],{spacing:"compact"})` |
| `rule` | Preserve an existing document hairline. Keep panes free of separators. | `$l.rule("message-rule")` |

## Model parts

Use these in the model with a bound control or a native overlay. Keep action ids, enablement, choice order and data in the app.

| Function | Purpose and options | Example |
| --- | --- | --- |
| `pane_toggle` | Build a toolbar icon or a section command bar. Accepts `in_section`, `enabled`, `selected`. Route a standalone button by its id. | `$l.pane_toggle("show","view.toggle","Folders",{in_section:true})` |
| `badge` | Build a small count label. | `$l.badge("unread","3")` |
| `dialog` | Create an open native form overlay from id, intent command, kind and options. All kinds take `instance` and `title`. | See below. |

About takes `body` and shortcuts takes `grid`. Both supply a Done button. Confirm and prompt take `body`, `choices`, `error` and `details`. Prompt also accepts `fields`, `items` and `row_layout`.

```text
$choices=[{id:"save",label:"Save",enabled:true,default:true},{id:"cancel",label:"Cancel",enabled:true,cancel:true}]
$about=$l.dialog("help","help.intent","about",{instance:1,title:"About Sample",body:"A viewer"})
$keys=$l.dialog("help","help.intent","shortcuts",{instance:2,title:"Keyboard shortcuts",grid:$actions})
$save=$l.dialog("save","save.intent","confirm",{instance:3,title:"Save changes?",choices:$choices})
$name=$l.dialog("name","name.intent","prompt",{instance:4,title:"Rename",choices:$choices,fields:[{id:"name",label:"Name",value:"",enabled:true}]})
```

## Static app bundles

Edit `apps/email/email-layout.mix` and the chat parts in `chat-scene.mix`. Run `mix apps/email/layout-test.mix --write` and commit both generated documents with their sources. Run the same test without arguments to check for drift and `mix libraries/viu/mix/layout-test.mix` to test the parts.

The host opens `scene.mix` before the app script runs. The composer reads `composer-scene.mix` once and uses the native window descriptor. Neither document needs generation at launch. The host handles `viu-local` model updates in process.
