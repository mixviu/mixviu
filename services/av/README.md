# av

av is a standalone command-line tool for everyday audio, video and image conversion.
It inspects media files, converts and resizes images, extracts video frames,
makes GIF clips and slideshows, and renders audio or video from JSON timelines.
It runs locally without the MixViu Bus, a desktop session or ffmpeg.

**Licence** — MIT OR Apache-2.0. You can take and reuse the code under either licence. [MIT](../../LICENSE-MIT) · [Apache-2.0](../../LICENSE-APACHE)

## Formats

| Kind | Format | Read | Write | Compression |
| --- | --- | --- | --- | --- |
| Video container | WebM | AV1 video and Opus audio | AV1 with optional Opus, or audio-only Opus | Lossy |
| Video container | MP4 | H.264 video and AAC-LC audio | H.264 with optional AAC-LC, or audio-only AAC-LC | Lossy |
| Audio container | M4A | AAC-LC | AAC-LC | Lossy |
| Audio | MP3 | MP3 | MPEG-1 Layer III, CBR or VBR | Lossy |
| Audio | FLAC | FLAC | 16- or 24-bit FLAC | Lossless at the coded sample depth |
| Audio container | Ogg | Vorbis, and mono or stereo Opus | Vorbis (`.ogg`) or Opus (`.opus`) | Lossy |
| Audio container | WAV | PCM as a timeline source or for inspection | Float PCM for masters and most decodes, integer PCM for FLAC decode | Uncompressed |
| Raw video | Y4M | — | 8-bit 4:2:0 decoded frames | Uncompressed |
| Still image | PNG | Still PNG | 8- or 16-bit still PNG | Lossless |
| Still image | JPEG | Including progressive JPEG | Baseline JPEG | Lossy |
| Still image | AVIF | Still AVIF with alpha support | Still AVIF with alpha support | Lossy output |
| Still image | WebP | Lossy, lossless and animated WebP | Lossy VP8 or lossless VP8L stills | Lossy or lossless |
| Still image or animation | GIF | Still and animated GIF | Still and animated GIF | Lossless for indexed pixels. Encoding can lose colour when choosing the palette. |
| Vector image | SVG | Convert inputs and render timeline stills | — | Rasterised at the requested size |

For `av audio`, `.opus` writes Ogg Opus, `.webm` writes Opus in WebM and `.ogg`
writes Ogg Vorbis. Opus is 128 kbit/s stereo.

## Everyday examples

Substitute your own filenames and adjust the timestamps and sizes for your media.

| Job | Command |
| --- | --- |
| Inspect a photo | `av probe holiday.jpg` |
| Convert PNG to AVIF | `av convert harbour.png harbour.avif` |
| Make a lossless WebP preview and remove EXIF and XMP | `av convert holiday.jpg holiday-preview.webp --lossless --max-size 1920 --strip` |
| Batch-convert JPEGs to AVIF in sRGB | `av convert holiday.jpg headland.jpg --srgb --strip --to avif --out photos-avif` |
| Make a slideshow from two pictures | `av slideshow holiday.jpg harbour.png holiday.webm --each 3s --size 1920x1080` |
| Save the picture at a timestamp | `av frame holiday.webm postcard.jpg --at 0:03.50` |
| Save thumbnails at regular intervals | `av thumbs holiday.webm contact-sheet --every 2s --max-size 480` |
| Export a numbered PNG sequence at 10 fps | `av frames holiday.webm holiday-frames --fps 10` |
| Make a GIF excerpt with three repeats after its first play | `av gif holiday.webm preview.gif --from 0 --to 4.5s --width 480 --fps 12 --loop 3` |
| Turn an animated GIF into MP4 | `av convert preview.gif preview.mp4` |
| Frost personal areas of a screenshot | `av redact desk.png desk-public.png --regions regions.json` |
| Render a video timeline as MP4 | `av render episode.json --out episode.mp4 --progress` |
| Master audio to AAC and keep the PCM master | `av audio narration.json --out narration.m4a --wav narration-master.wav --aac-kbps 128` |
| Decode AAC to WAV | `av decode narration.m4a --wav narration-decoded.wav` |

Output extensions select the format. Use new output filenames. For image
conversion, `--max-size` fits within a square without upscaling and `--size`
sets exact dimensions. `--strip` keeps the colour profile and `--srgb` converts
to sRGB and drops the original profile. GIF conversions and slideshows use
the image track only. Set `--loop 0` to repeat a GIF indefinitely.

SVG conversion uses the document's width and height by default, with the
viewBox supplying missing dimensions. The default `image-svg` feature enables
SVG input. Embed referenced images before rasterising an SVG.

SVG text requires explicit local font files. Repeat `--font FILE` for each
file, up to eight files of 32 MiB each. SVG text is limited to seven text
elements (`text`, `tspan` and `textPath` combined), 4,096 input characters and
4,096 shaped glyphs in total across the document. av never reads system fonts or
fontconfig. Name a family provided by the supplied files in the SVG.
SVG font URLs, embedded fonts and `@font-face` are refused. Without font
files, convert the text to paths before rasterising the SVG.

To rasterise a 4K wallpaper with Inter, run
`av convert wallpaper.svg wallpaper.avif --size 3840x2160 --font /path/Inter.ttf`.

`av render timeline.json --out clip.webm --font /path/Inter.ttf` supplies
the default fonts for all SVG stills. A still can supply its own list with
`{"still":"logo.svg","fonts":["fonts/Inter.ttf"],"at_s":0,"duration_s":2}`.
Those font paths are relative to the timeline directory and must resolve
inside it.

`av frames` and `av thumbs` publish numbered PNGs in batches of 64, with a
final batch for any remaining frames. If decoding, encoding or publication
fails, completed batches stay in the output directory and the current batch
is cleaned up. Existing files are never overwritten. Use a fresh output
directory to retry after a partial export.

`av decode` can also write Y4M video and [frame hashes](FRAMEMD5.md). Video
WebM requires one of those outputs. Audio files and MP4 support `--wav` alone.
See `av --help` for codec options and the
[audio timeline format](../../libraries/media/audio/README.md#episode-timelines)
for `av audio`.

## Redact

`av redact IN OUT --regions FILE [--factor N]` covers parts of a still with
a frosted blur that destroys text rather than softening it. It reads and
writes PNG, JPEG, AVIF and WebP. The output carries no EXIF, XMP or text
metadata, is sRGB with no ICC profile, and has any alpha flattened over black.

The regions file is an ordered paint list in physical pixels:

```json
{"regions":[
  {"op":"cover","x":0,"y":0,"w":1280,"h":720},
  {"op":"keep","x":40,"y":40,"w":300,"h":32}
]}
```

`cover` replaces the rectangle with its frosted version and `keep` puts the
original pixels back. Later entries win, and every cover is computed from the
original picture. Each rectangle must lie inside the image, with whole
numbers: av refuses fractions and out-of-range rectangles rather than
clamping them, so round outward before writing the file. The list must hold
at least one `cover`.

A cover keeps only the rectangle's average colour over a grid of
`--factor` pixels (24 by default; the floor of 16 cannot be lowered), then
smooths that grid back to size with a Gaussian blur of about half the factor
and a slight lift towards the mean colour. Nothing outside the rectangle is
sampled, and pixels outside every cover are left exactly as decoded. The JSON
receipt lists the SHA-256 of the input and output files and the regions as
applied. Lossy outputs (JPEG, AVIF and WebP) use quality 80; write PNG to keep
the uncovered pixels bit-exact.

## Scope

av focuses on common jobs and uses its own command syntax. Use ffmpeg for
filter graphs, capture and streaming. HEVC (H.265) is patent-encumbered and
will stay out of av.

`av render` writes MP4 and WebM. Use `av audio` for an audio-only output.
Older versions of av wrote Opus in WebM under the `.opus` name. Those files
still probe and decode, because av goes by the content and not the name.
MP3 writes a seek table and LAME-style gapless metadata. MP3 and FLAC read
audio followed by ID3v1 or APEv2 metadata or zero padding.

For unsupported formats and options with a known workaround, av prints the
reason and a `Try:` command with your filenames. Add `--json` to
`probe`, `decode`, `render`, `audio` or an image command to include
`hint.reason` and `hint.command` on stdout when av has a workaround.
Successful commands that report results already write JSON receipts.
Probing an HEVC file can suggest this command:

```sh
ffmpeg -i 'phone clip.mp4' -c:v libaom-av1 -c:a libopus 'phone clip.mp4.av1.webm' && av probe 'phone clip.mp4.av1.webm'
```

## Limits on untrusted files

| Input family | File size cap |
| --- | --- |
| WebM (video or Opus audio) | 256 MiB |
| MP4 and M4A | 256 MiB |
| MP3, FLAC, Ogg Vorbis and Ogg Opus | 256 MiB |
| WAV (probe) | 256 MiB |
| PNG, JPEG, AVIF, WebP and GIF | 64 MiB |
| PNG stills used by a render timeline | 64 MiB per still |
| SVG for conversion or a render timeline | 1 MiB per SVG |

SVG rasterisation uses viu's limits of 4,096 elements, 128 levels of nesting,
8,192 pixels per side and 8 Mi pixels per raster, within av's image limits.

MP4 preflight checks
sample tables against the file and caps the scan at 250,000 boxes
(`MAX_BOXES`), 256 tracks and 1,000,000 samples across tracks and fragments
(`MAX_SAMPLES`). H.264 coded dimensions are capped at 8192 × 8192.
Decode-memory admission requires one coded frame to fit the remaining
output budget, including for hash-only decodes. Every decoded output
counts against `--max-output-bytes` (64 GiB by default).

MP4 decode accepts one normal-speed edit per track with an optional
leading gap. For other edit lists it prints an ffmpeg stream-copy
command that drops the edits, including any AAC priming trim, followed by
the av command to continue. Negative video presentation timestamps get
an ffmpeg re-encode command. MP4 files av writes use unsigned composition
offsets (`ctts` version 0), which older players expect.

| Exit code | Meaning |
| --- | --- |
| 0 | Success |
| 2 | Input or execution error, including unsupported formats and options |
| 3 | Mastering refused |
| 4 | Output published but receipt delivery failed |
| 64 | Command-line usage error |

`av render` checks every audio source before it encodes anything, and stops
encoding the video if the audio fails or its mastering is refused.

## Build it on its own

From the repository root, with Rust, Cargo and `nasm` installed, run:

```sh
cargo build --release -p av
```

The result is `target/release/av`. On x86-64, the assembled AV1 encoder and
decoder use `nasm`. For a pure-Rust build, disable both assembly paths by
setting the `media-av1` dependency in `services/av/Cargo.toml` to
`{ path = "../../libraries/media/av1", default-features = false }`, then run
the same build command. This removes both the explicit `asm` feature and
`media-av1`'s default `decode-asm` feature. Cargo's `--no-default-features`
on `av` disables the default image features.

## Install

Build from source using the command above.

## Credits

`av` uses `craft-video`, `craft-media` and `craft-audio` from
[storytold/craft-libs](https://github.com/storytold/craft-libs) at revision
`1076f1a27c8b07c367d4f53dac715e18b1a8203a` as unmodified git dependencies
(Mark, 2026-12-15). They are licensed MIT OR Apache-2.0.

Copyright (c) 2026 ArtCraft Team and the craft-libs contributors

Thanks to the ArtCraft team for the H.264, ISO BMFF, Ogg, AAC, MP3, FLAC and
Vorbis implementations.

## Inside MixViu

The episode pipeline uses Mix to prepare a JSON timeline and calls `av render`
to assemble captured VFL frames, PNG or SVG stills and solid colours at 30 fps.
For example, `{"still":"logo.svg","at_s":0,"duration_s":2}` draws the SVG once,
centred on the timeline's black canvas with its aspect ratio preserved, and
reuses the result. PNG stills use the same framing.
The timeline carries trims, fades, chapters and 48 kHz stereo audio with
loudness and true-peak targets. `av` renders to WebM or fast-start MP4 and
returns a JSON receipt. See the [render fixture](tests/mp4.rs) for a complete
timeline and the [progress protocol](PROGRESS.md) for live status records.

`av probe TAKE.vfl --json` reports `width`, `height`, `fps`, `frames`,
`complete` and the recorded `error` (or null). It counts usable frames,
including the valid prefix of an interrupted take with a torn final record.
A take with no usable frames is refused.

VFL segments normally require a complete take at 30 fps. To use an interrupted
take, set `"interrupted": true` on its segment and keep `to_slot` at or below
the usable frame count. The render receipt lists those paths in
`interrupted_sources`.

Prefix a command with `av --private` to create its output and staging files
with permissions restricted to the current user.

A `frames` segment plays a folder of PNGs, such as a renderer's PNG sequence
export, one file per frame in name order:
`{"frames":"card-frames","at_s":0,"duration_s":6}`. It counts as one source
and is coded with prediction between frames, so it is much smaller than the
same pictures as separate `still` segments, each of which starts a keyframe.
`from_slot` starts part way in, and the last frame holds if `duration_s` runs
past the end. Every frame must match the first frame's size. Name order is
byte order, so zero-pad frame numbers (`frame0009.png` before `frame0010.png`;
unpadded, `frame10.png` sorts before `frame9.png`). A folder may hold up to
three hours of frames at 30 fps, the longest a timeline may be.

Set `"hold_identical": true` in `encode` to code one picture per run of
identical slots in WebM or fast-start MP4. The default is false. The renderer
compares every sample of the composed YUV planes after scaling and fades.
The first picture is a keyframe. A hold can span a segment or keyframe
boundary, in which case the next changed picture starts the new chunk.
WebM block starts use the original 30 fps grid in milliseconds. The last
block ends at the nearest millisecond and the container records the exact
48 kHz sample duration. MP4 sample durations count slots, switching to
48 kHz ticks for a fractional final slot even if no pictures merged.

MP4 holds disable B-frames, including when requested with `--bframes`.
The receipt reports `encode.bframes` as zero. Keeping decode and display
order identical prevents a long hold from delaying earlier pictures or
advancing audio past them. This can cost some compression on moving scenes.

Both containers keep audio timestamps intact. During a hold, a whole
hold's worth of Opus or AAC packets can appear together. A streaming
reader may need to read through that audio to reach the next picture.

With this option, `frames_out` counts timeline slots, `frames_encoded` counts
coded pictures and `repeats` counts slots covered by holds. Only chunks
that emit pictures count towards `chunks` and video `codec_attempts`. For example,
30 identical slots produce one picture lasting a second. Use presentation
timestamps when playing the result. A lossy encoder can reconstruct a
different picture when its prediction history changes.
