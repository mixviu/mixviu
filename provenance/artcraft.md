# ArtCraft provenance

## av dependencies

`services/av` uses `craft-video`, `craft-media` and `craft-audio` as
unmodified git dependencies (Mark, 2026-12-15). They come from
[storytold/craft-libs](https://github.com/storytold/craft-libs) at revision
`1076f1a27c8b07c367d4f53dac715e18b1a8203a` and are licensed MIT OR Apache-2.0.

Copyright (c) 2026 ArtCraft Team and the craft-libs contributors

The pinned upstream files are [LICENSE-MIT](licences/craft-libs/LICENSE-MIT),
[LICENSE-APACHE](licences/craft-libs/LICENSE-APACHE) and
[NOTICE](licences/craft-libs/NOTICE).

Thanks to the ArtCraft team for the H.264, ISO BMFF, Ogg, AAC, MP3, FLAC and
Vorbis implementations. The audio integration uses the native per-codec
features and the Ogg container feature, with default features disabled.

The image integration uses the same revision and licence for `craft-cms`,
`craft-color`, `craft-gif`, `craft-jpeg` and `craft-webp`. It also enables
`craft-video`'s VP8 key-frame encoder.

## Code imports

- `crates/theme/tests/dumps/tokens/artcraft-dark-standard-comfortable.txt@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/design/src/family/button.rs`: size, spacing, shape and typography tokens for comfortable buttons.
- `crates/ui-widgets/src/buttons/face.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/design/src/family/button.rs`: inline button padding derived from the capsule radius and icon gap.
- `crates/ui-panels/src/sections/footer.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/dialog.rs`: platform footer order adapted to the available MixViu choice roles.
- `crates/ui-contract/src/contract/overlay/placement.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/menu.rs`: point-anchored placement with viewport flipping, using the measured MixViu menu frame.
- `crates/ui-widgets/src/controls/disclosure.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/design/src/geometry.rs`: submenu triangle proportions, stored in width and height order.
- `crates/ui-contract/src/primitives/scroll_bar.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/design/src/geometry.rs`: scroll strip triangle proportions.
- `crates/ui-contract/src/primitives/scroll_bar.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/scrollbar.rs`: outer-edge thumb and rounded track/thumb geometry adapted to MixViu's vertical viewports and existing style roles.
- `crates/ui-contract/src/contract/tooltip.rs@60f7753d93f0093503759d4dd3900073106fa601` and `crates/ui-contract/src/contract/overlay/props.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/tooltip.rs` and `libraries/design/src/tooltip.rs`: shared dwell, neighbour grace, placement and viewport width cap. Compact label and popup metrics from `crates/theme/tests/dumps/tokens/artcraft-dark-standard-compact.txt@60f7753d93f0093503759d4dd3900073106fa601`. MixViu retains its own colours, rich copy and window previews.
- `crates/theme/tests/dumps/tokens/pro-dark-standard-compact.txt@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/design/src/text_field.rs`: Pro Compact text field geometry and typography, using MixViu palette roles.
- `crates/theme/sizes/compact.json@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/design/src/forms/mixviu.form.conf.mix` and `libraries/design/src/defaults/legacy-styles.conf.mix`: compact choice and slider geometry and ruled dialog title metrics mapped to existing tokens.
- `crates/ui-contract/src/primitives/glyph.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/toggle.rs`: proportional tick and radio dot drawn with the existing MixViu palette.
- `crates/ui-widgets/src/choice/switch.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/toggle.rs`: compact switch proportions through the existing geometry tokens.
- `crates/ui-widgets/src/display/progress.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/progress.rs`: determinate groove sized from the slider groove, with the MixViu progress readout and accessibility value.
- `crates/ui-widgets/src/choice/segmented.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/tabs.rs`: segment sizing composed from the active MixViu control and spacing tokens.
- `crates/ui-contract/src/style/cx.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/chrome.rs`: focus ring at the control outline, using the active MixViu focus width and palette.
- `crates/theme/sizes/compact.json@60f7753d93f0093503759d4dd3900073106fa601` and `crates/theme/sizes/comfortable.json@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/design/src/collection.rs`: collection sizing and type metrics.
- `crates/ui-widgets/src/controls/disclosure.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/design/src/collection.rs`, `libraries/toolkit/src/collection.rs`: triangle proportions, drawn in the existing tree hit box.
- `crates/ui-contract/src/contract/items/header.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/collection.rs`: header label and adjacent sort mark using MixViu fonts, icons and scheme roles.
- `crates/ui-panels/src/dialog/frame.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/dialog.rs`: flat title strip and corner close action, using the active MixViu palette and existing modal dismissal.
- `crates/ui-widgets/src/tabs/tab.rs@60f7753d93f0093503759d4dd3900073106fa601` → `libraries/toolkit/src/panel.rs`: panel tab label geometry and rectangular selection mark, adapted to the shared MixViu overflow menu and scheme accent.

- `crates/testkit/src/hostile.rs@2d21b372f` → `libraries/media/test_support/hammer.rs`: mutation iterator; local channel-based deadline runner, no environment knobs or runtime dependencies.

- `crates/cms/src/builtin.rs@1076f1a27` → `services/av/src/still/rgb_profiles.rs`: construct av's CICP and sRGB display profiles through the matrix/TRC API without linking the press-profile catalogue.
- `crates/image-codecs/src/codecs/avif_decode.rs@1076f1a27` → `libraries/media/av1/src/avif.rs` and `services/av/src/still.rs`: AVIF item parsing, grid and alpha composition, and colour reconstruction, using rav1d.
- `crates/color/src/lib.rs@1076f1a27` → `libraries/media/av1/src/avif.rs`: PQ and HLG transfer functions used to linearise HDR RGB.
- `crates/image-codecs/src/image.rs@1076f1a27` → `services/av/src/still/image.rs`: interleaved image layout, sample representations and metadata scaffolding.
- `crates/image-codecs/src/codecs/png.rs@1076f1a27` → `services/av/src/still/png_image.rs`: IDAT size check and bounded PNG read/write.
- `crates/image-codecs/src/codecs/jpeg.rs@1076f1a27` → `services/av/src/still/jpeg.rs`: JPEG marker, scan budget and metadata handling for craft-jpeg.
- `crates/image-codecs/src/raw_metadata.rs@1076f1a27` → `services/av/src/still/jpeg.rs`: JFIF, EXIF, XMP and ICC APP segment assembly.
- `crates/image-codecs/src/format.rs@1076f1a27` → `services/av/src/still.rs`: AVIF brand and JPEG-LS marker checks.
- `crates/metadata/src/edit.rs@1076f1a27` → `services/av/src/still/orientation.rs`: EXIF and XMP orientation only.

- `crates/theme/src/contrast.rs@2d21b372f` → `libraries/design/src/roles.rs`: quantised multi-background lightness repair, searching both directions; extended to score the existing PAIRS constraints together.
- `UCSLabs/mailcraft@0760c222e23b53719bd7f42e4425f16519ae74f3` (MIT OR Apache-2.0) is maild’s dev-only JMAP and CardDAV test oracle.
- MailCraft `crates/ical/src/{patch,lines}.rs@93d33b410953a9b64277beb4c0181b31cc4b64a7` → `libraries/davproto/src/ical/document.rs`: logical lines and component-scoped edits that preserve the original bytes (MIT OR Apache-2.0, copyright 2026 the MailCraft contributors).
- MailCraft `crates/ical/src/{zones,zone_tests}.rs@93d33b410953a9b64277beb4c0181b31cc4b64a7` → `libraries/davproto/src/ical/{zones,zone_tests}.rs`: file-provided offsets and yearly observances, adapted to written local times and Jiff (MIT OR Apache-2.0, copyright 2026 the MailCraft contributors).
- MailCraft `crates/ical/src/{rrule,repeat_tests}.rs@93d33b410953a9b64277beb4c0181b31cc4b64a7` → `libraries/davproto/src/ical/rule.rs` and `services/maild/src/calendar_occurrence/tests.rs`: recurrence fields and cases adapted to bounded server-side civil dates (MIT OR Apache-2.0, copyright 2026 the MailCraft contributors).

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
