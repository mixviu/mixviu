# Solid AVIF fixtures

Both fixtures were generated with MixViu's `av` at `817766d10813` from a
synthetic 16 × 16 PNG filled with RGBA (80, 128, 176, 255). They contain no
third-party artwork. The larger fixture exercises desktop wallpaper decoding.

```text
av convert solid.png solid.avif
av convert solid.png solid-4k.avif --size 3840x2160
```
