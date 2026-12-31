# Scene padding

Scene padding lengths (`padding`, `padding_top`, `padding_right`,
`padding_bottom`, `padding_left`, `padding_x`, `padding_y`) accept 0 through
1024 logical pixels inclusive. Fractional lengths are retained. Static values
and resolved bindings are validated against this range; an invalid value
reports the node and port. Row and column frame insets use floating point
geometry rather than egui's signed 8-bit margins.

Each side uses the most specific value: `padding_left` / `padding_right`
override `padding_x`, `padding_top` / `padding_bottom` override `padding_y`,
and both axes override `padding`. An explicit zero overrides a broader inset.
The supported `design.*` length tokens resolve from the current appearance
before measurement and paint. In the flex renderer, a fixed-height container
reduces vertical padding when needed to preserve its children's intrinsic height.

## Shared scene sizes

Use `design.<name>` in a length port and `tune.style.<name>` in settings.
The house form supplies the defaults in logical pixels. An older custom theme
that omits one of these shared names follows the live house form (including
later changes to the house form) rather than a frozen compatibility table
entry; the compiler records its source as `house-form` in
`dictionary.defaulted` and emits a `defaulted-style-token` info diagnostic.

### Space steps

All space steps scale with density (compact ×0.85, comfortable ×1,
spacious ×1.2):

| Name | Comfortable (px) |
| --- | ---: |
| `space_xs` | 2 |
| `space_sm` | 4 |
| `space_snug` | 6 |
| `space_md` | 8 |
| `space_roomy` | 12 |
| `space_lg` | 16 |
| `space_xl` | 24 |

### Layout roles

These roles also scale with density (compact ×0.85, comfortable ×1,
spacious ×1.2): `row` (28), `row_tall` (36), `row_double` (44), `control` (28),
`control_small` (24), `pane_header` (44), `pane_control` (32),
`pane_footer` (30), `pane_inset` (8) and `section_gap` (16). The pane header
and its square control round to even pixels (38/28, 44/32, 52/38), `pane_inset`
rounds to whole pixels, and the control uses `icon_small` at all three
densities.

When two names share the same default value, pick by intent:

- Use a **role name** (`pane_footer`, `pane_inset`, `section_gap`, `control`,
  `control_small`) when sizing that UI role so tuning it (for example
  `tune.style.pane_footer` or `tune.style.control`) changes only that role and
  does not alter general spacing or native chrome (`status_bar`, `icon_button`,
  `interact`, `field_height`).
- Use a **plain space step** (`space_xs` through `space_xl`) for general gaps
  and padding that should move with the spacing scale.

Keep `pane_*` distinct from the older `panel_*` tokens: `pane_header` (44 px,
density-scaled) is the heading strip of a pane, whereas `panel_header` (24 px)
is the older dock/panel header height. Likewise, `pane_inset` (8 px) and
`section_gap` (16 px) are density-scaled shared scene sizes, whereas
`panel_card_inset` (16 px) and `panel_section_gap` (10 px) are fixed
panel-specific lengths.

### Icons and text steps

Density leaves `icon_small` (16), `icon_medium` (24), `icon_large` (32) and
the text steps unchanged: `text_caption` (11), `text_small` (12),
`text_label` (13), `text_title` (14), `text_subheading` (16),
`text_heading` (18) and `text_display` (24).

Use `design.text_*` in scenes rather than the older `*_size` tokens
(`small_size`, `body_size`, `title_size`, `heading_size`). A `text_*` step
behaves like typing its number: the renderer and toolkit apply font and text
scale once, without scaling a separately specified box or line height. The
older `*_size` tokens are pre-scaled in the resolved style and carry
`__design_size`, which also scales a node's `height` and `line_height` in
`engines/viu`.

### Widget and panel lengths

Lists use the compact collection sizes (24 px rows) at compact and
comfortable density. Spacious uses the roomy sizes (30 px rows). A table
can select either set independently. Text can still grow a row to fit.
The panel, notification, Notes pager and calendar lengths keep their
fixed defaults at every density. The Notes header still follows the
rounded menu row height.
