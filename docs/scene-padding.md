# Scene padding

Scene padding lengths (`padding`, `padding_top`, `padding_right`,
`padding_bottom`, `padding_left`, `padding_x`, `padding_y`) accept 0 through
1024 logical pixels inclusive. Fractional lengths are retained. Static values
and resolved bindings are validated against this range; an invalid value
reports the node and port. Row and column frame insets use floating point
geometry rather than egui's signed 8-bit margins.
