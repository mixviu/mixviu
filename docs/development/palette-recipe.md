# Base colours and palette recipe

`design.v1.palette` authors one named OKLCH hue (degrees 0..360) and chroma (0..0.4) per scheme, shared by both modes. Mono has C=0. A new base generates all ten primitives without overrides; the Alpha scheme chooser remains enumerated.

Each step names five parameters: `l` (lightness intercept), `lightness_chroma_scale` (lightness slope per unit base C, default 0), `lightness_cap` (upper lightness bound, default 1), `chroma_scale` (base C multiplier), and `chroma_cap` (absolute maximum C). L = clamp(l + base C × lightness_chroma_scale, 0, lightness_cap); C = min(base C × chroma_scale, chroma_cap). Generated lightness is rounded to 12 decimal places to suppress coefficient round-off at the historical decimal ladder endpoints. Hue is always the base hue. Zero base C remains achromatic. The accent lightness slope fits the brighter dark neutral endpoints and darker light neutral endpoints without separate mode seeds.

| Base | H | C |
|---|---:|---:|
| crimson | 25 | 0.23 |
| forest | 150 | 0.12 |
| mono | 0 | 0 |
| ocean | 220 | 0.12 |
| stone | 60 | 0.05 |
| sunset | 45 | 0.16 |

| Mode / primitive | L intercept | L slope / cap | C scale / cap |
|---|---:|---|---|
| light / palette.accent.default | 0.25 | 4 / 0.5 | 1 / 0.2 |
| light / palette.accent.hover | 0.33 | 1 / 0.45 | 1.1666666666666667 / 0.22 |
| light / palette.background.1 | 0.98 | 0 / 1 | 1 / 0.008 |
| light / palette.background.2 | 0.96 | 0 / 1 | 1 / 0.012 |
| light / palette.background.3 | 0.92 | 0 / 1 | 1 / 0.018 |
| light / palette.background.elevated | 0.85 | 0 / 1 | 1 / 0.018 |
| light / palette.background.muted | 0.89 | 0 / 1 | 1 / 0.012 |
| light / palette.foreground.default | 0.25 | 0 / 1 | 0.5 / 0.08 |
| light / palette.foreground.muted | 0.5 | 0 / 1 | 0.5 / 0.08 |
| light / palette.foreground.quiet | 0.45 | 0 / 1 | 0.5 / 0.08 |
| dark / palette.accent.default | 0.8809090909090909 | -1.0909090909090908 / 0.85 | 1 / 0.4 |
| dark / palette.accent.hover | 0.95 | -1 / 0.92 | 0.8333333333333334 / 0.4 |
| dark / palette.background.1 | 0.1 | 0.4 / 0.12 | 1 / 0.015 |
| dark / palette.background.2 | 0.16 | 0 / 1 | 1 / 0.02 |
| dark / palette.background.3 | 0.22 | 0 / 1 | 1 / 0.025 |
| dark / palette.background.elevated | 0.34 | 0 / 1 | 1 / 0.025 |
| dark / palette.background.muted | 0.26 | 0 / 1 | 1 / 0.02 |
| dark / palette.foreground.default | 0.95 | 0 / 1 | 0.16666666666666669 / 0.02 |
| dark / palette.foreground.muted | 0.61 | 0 / 1 | 0.33333333333333337 / 0.04 |
| dark / palette.foreground.quiet | 0.65 | 0 / 1 | 0.33333333333333337 / 0.04 |

Regeneration covers all 120 historical primitives: absolute dL ≤ 0.03, dC ≤ 0.015, dh = 0 degrees (1e-12 rounding allowance). Twelve explicit per-primitive exceptions remain; the count may only shrink. Each stores only the required components and a reason, including endpoints needed to preserve the unchanged pair-miss ratchet. The frozen reference is test evidence, never runtime authoring. Applied deviations and overrides are listed in the PR body.

Source admission expands the recipe before the existing compiler, contrast solver and live family projection. Generated modifier values omit base restatements and apply below every authored modifier, regardless of selector specificity; authored app foreground overrides retain their normal validation. The generated and authored layers validate duplicates independently. Status hues remain independent. ANSI tables remain unchanged: the arbitrary historical slot colours are not a close fit to status/base hues. ANSI consolidation is a later step. The seventh-base test uses the unchanged known-miss ratchet by mode/contrast and pair, checks every other floor, and admits no new missing pair.

## Live semantic tint recipe

`appearance.ink_tint` and `appearance.border_tint` are finite numbers in 0..1, default 0, classified as paint changes. Zero returns the current roles byte for byte. For a positive amount t, request C = current C + t × (min(base C, maximum C) − current C), at the shared base hue. `INK_CHROMA_MAX` and `BORDER_CHROMA_MAX` both name a maximum C of 0.10. These caps are shared recipe parameters, with no scheme or mode tables. A zero-chroma base always requests zero chroma.

Ink covers body, muted, faint, muted hover and icon roles. Border covers ordinary/strong outlines, separators and active/inactive window outlines. Status hues, accent and paired selection roles retain their existing policy. The body ink floor is 7:1 on the shared surface in both contrasts; control ink follows the existing PAIRS floor (4.5 normal, 7 high). Strong border keeps 3:1. Other tinted roles retain their existing surface floors, including the 2.5:1 active window outline. The inherited muted-menu/highlight miss is unchanged at the defaults and remains visible in the inspector.

The solver searches lightness at fixed hue/chroma intent using the existing gamut mapper. It evaluates the drawn sRGB8 colours, including hue within ±2 degrees. Full requested chroma nearest the original lightness wins; if gamut and contrast cannot retain it, the passing colour retaining most chroma wins. A coarse 0.005 lightness scan is refined in 0.0001 steps. No contrast floor is lowered. Any requested colour that misses a contrast floor marks the role HELD, even for a sub-0.002 lightness repair. A lightness move over 0.002 or chroma shortfall over 0.002 also marks gamut limits. Palette detail reports the two effective amounts and each held role.

Controls travel in the normal appearance context/cache key, compact settings snapshots and paint classification. Compositor chrome, toolkit themes and Viu appearance use this one recipe through the existing live follower. Zero settings are omitted from historical wire records so their seals remain unchanged. The Colours page coalesces continuous drags in 100 ms windows, uses one settingsd transaction at a time, and resets both keys through settings.apply. No restart or direct configuration write is involved.
