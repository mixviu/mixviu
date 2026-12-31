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
The house form supplies the defaults in logical pixels. At comfortable density,
`space_xs/sm/snug/md/roomy/lg/xl` give 2, 4, 6, 8, 12, 16 and 24.
Spaces, `row`, `row_tall`, `row_double`, `control`, `control_small`,
`pane_header`, `pane_footer`, `pane_inset` and `section_gap` follow density
(compact ×0.85, comfortable ×1, spacious ×1.2).

Density leaves `icon_small/medium/large` and
`text_caption/small/label/title/heading/display` unchanged. A text step
behaves like typing its number. The toolkit applies the same font and text
scale once, without scaling a separately specified box or line height.

Lists use the compact collection sizes (24 px rows) at compact and
comfortable density. Spacious uses the roomy sizes (30 px rows). A table
can select either set independently. Text can still grow a row to fit.
The panel, notification, Notes pager and calendar lengths keep their
fixed defaults at every density. The Notes header still follows the
rounded menu row height.
