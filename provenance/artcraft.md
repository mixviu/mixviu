# ArtCraft provenance

## av dependencies

`services/av` uses `craft-video`, `craft-media` and `craft-audio` as
unmodified git dependencies (Mark, 2026-12-15). They come from
[storytold/craft-libs](https://github.com/storytold/craft-libs) at revision
`1076f1a27c8b07c367d4f53dac715e18b1a8203a` and are licensed MIT OR Apache-2.0.

Copyright (c) 2026 ArtCraft Team and the craft-libs contributors

Thanks to the ArtCraft team for the H.264, ISO BMFF, Ogg, AAC, MP3, FLAC and
Vorbis implementations. The audio integration uses the native per-codec
features and the Ogg container feature, with default features disabled.

The image integration uses the same revision and licence. Thanks to the
ArtCraft team for the clean-room AV1 decoder, the VP8 key-frame encoder, the
JPEG decoder and baseline encoder, and the bounded GIF and WebP container
code. The image closure includes `craft-image-codecs`, `craft-cms`,
`craft-color`, `craft-color-transform`, `craft-dds`, `craft-gif`, `craft-jpeg`,
`craft-metadata`, `craft-tiff`, and `craft-webp`.

## Code imports

- `crates/theme/src/contrast.rs@2d21b372f` → `libraries/design/src/roles.rs`: quantised multi-background lightness repair, searching both directions; extended to score the existing PAIRS constraints together.

MIT License

Copyright (c) 2026 ArtCraft Team and the craft-libs contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
