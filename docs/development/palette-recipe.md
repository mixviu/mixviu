# Base colours and palette recipe

`design.v1.palette` in the embedded theme is the palette authoring surface.
Each scheme declares a name, OKLCH hue `h` (degrees, 0 inclusive to 360
exclusive) and chroma `c` (0 to 0.4). Mono has chroma zero. Adding a base
generates both modes; the Alpha's settings scheme chooser remains enumerated.

Each mode has the same ten named recipe steps. Every step has three params:
`l` is absolute OKLCH lightness (0 to 1); `chroma_scale` multiplies base
chroma; `chroma_cap` limits the resulting chroma. All steps keep the base hue.
Background steps use absolute caps; foreground and accent steps scale with
the base. Zero base chroma stays zero. Status hues remain independent.

| Primitive suffix | Light L | Light scale / cap | Dark L | Dark scale / cap |
|---|---:|---|---:|---|
| background.1 | .98 | 1 / .008 | .12 | 1 / .015 |
| background.2 | .96 | 1 / .012 | .16 | 1 / .02 |
| background.3 | .92 | 1 / .018 | .22 | 1 / .025 |
| background.muted | .89 | 1 / .012 | .26 | 1 / .02 |
| background.elevated | .85 | 1 / .018 | .34 | 1 / .025 |
| foreground.default | .25 | .5 / .4 | .95 | 1/6 / .4 |
| foreground.muted | .50 | .5 / .4 | .61 | 1/3 / .4 |
| foreground.quiet | .45 | .5 / .4 | .65 | 1/3 / .4 |
| accent.default | .50 | 1 / .4 | .75 | 1 / .4 |
| accent.hover | .45 | 7/6 / .4 | .85 | 5/6 / .4 |

The initial fit preserves all 120 historical primitives within dL and dC
1e-12, hue exactly, and sRGB8 exactly. There are 62 explicit compatibility
overrides, each with a reason and only the exceptional L/C components. Their
count may only shrink. Overrides preserve historical choices; new bases
need none. They are not a scheme-authoring template. The frozen reference
fixture is test evidence, not a runtime colour table.

Expansion at source admission supplies ordinary compiler primitives and
modifier blocks. Existing derivation, contrast solves and runtime projections
remain in charge. The retained terminal ANSI tables are unchanged: deriving
their arbitrary historical slot colours from status hues would change output.
ANSI authoring consolidation is a later step; the runtime already derives its
contrast-safe text hues separately.
