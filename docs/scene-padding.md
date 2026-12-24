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
