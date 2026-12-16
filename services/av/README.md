# av

Offline media executor. WebM is the default workflow and uses AV1 with Opus.
MP4 provides H.264 and AAC-LC for older media programs. Both use the same
mastering process and report the encoded audio's measured loudness and true
peak. MP4 puts its index before the media data for fast start. Mix owns scene planning.

```text
av render TIMELINE.json --out FILE.webm|FILE.mp4 [--cpu N] [--mem BYTES] [--progress] [MP4 OPTIONS]
av audio TIMELINE.json --out FILE.webm|FILE.opus|FILE.m4a|FILE.mp4|FILE.mp3|FILE.flac|FILE.ogg [--wav FILE.wav] [--cpu N] [--mem BYTES] [--progress] [FORMAT OPTIONS]
av decode FILE.webm|FILE.mp4|FILE.m4a|FILE.mp3|FILE.flac|FILE.ogg [--y4m OUT.y4m] [--framemd5 OUT.txt] [--wav OUT.wav] [--max-output-bytes N]
av probe FILE.webm|FILE.mp4|FILE.m4a|FILE.wav|FILE.mp3|FILE.flac|FILE.ogg
av help
av --help
```

| MP4 option | Accepted values | Default |
| --- | --- | --- |
| `--h264-crf N` | Integer 0–51 | 18 |
| `--h264-profile PROFILE` | `baseline`, `main`, `high` | `high` |
| `--keyint-s S` | Closed GOP interval in seconds, from 1/30 to 10800, rounded to frames | 2 |
| `--bframes N` | Integer 0–3 with the pinned encoder, or 0 for Baseline | 2 for Main and High, 0 for Baseline |
| `--aac-kbps N` | Integer 64–512 kbit/s for 48 kHz stereo AAC-LC | 384 |

WebM rejects all five MP4 flags. The MP4 `encode` receipt gives the settings
applied to the streams. Audio-only output validates the H.264 flags and
records the AAC setting. The audio subcommand takes the audio timeline in
`libraries/media/audio/README.md` and can also write the float PCM master
with `--wav`. The CPU and memory options are validated for audio and apply
resource admission to render. `--mem` accepts bytes or binary `K`, `M` or
`G` suffixes. `--progress` writes AVP records to stderr.

The output extension selects MP3, FLAC or Ogg Vorbis. Each uses the same
timeline mastering as Opus and AAC. The receipt's `encoded` meter measures
decoded output. FLAC also records `bit_exact: true` for samples quantised to
the selected depth. `--wav` on encode still writes the float PCM master.

| Output | Option | Accepted values | Default |
| --- | --- | --- | --- |
| MP3 | `--mp3-kbps N` | MPEG-1 CBR kbit/s: 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320 | 320 |
| MP3 | `--mp3-vbr Q` | Integer 0–9, with 0 highest. Mutually exclusive with `--mp3-kbps`. | CBR |
| FLAC | `--flac-level N` | Integer 0–8 | 5 |
| FLAC | `--bits N` | 16 or 24 | 24 |
| Ogg Vorbis | `--vorbis-quality Q` | Number from -1 to 10 | 6 |

MP3 writes an Info header for CBR and a Xing header for VBR. Both include
a seek table and LAME-style gapless delay and padding. If a VBR frame needs
its original bit reservoir, the stream retains its original CBR frames.
Each codec flag requires its listed output.
`--title`, `--artist`, `--album`, `--date` and `--comment` take UTF-8 text up
to 64 KiB per tag. MP3 writes ID3v2.4. FLAC and Ogg write Vorbis comments.
The pinned MP4 muxer lacks an `ilst` writer, so `.m4a` refuses tag flags.

Decode writes 8-bit 4:2:0 Y4M, [frame hashes](FRAMEMD5.md) and optional float
WAV, using the same formats for both containers. Video WebM requires `--y4m`
or `--framemd5`. Audio WebM, including the `.opus` files av writes, can be
probed and decoded to WAV. MP4 also supports `--wav` alone, including AAC-only files,
and uses the AAC edit list to trim priming and padding. A leading empty edit
adds silence for AAC or offsets the video timestamps. Decode accepts one
normal-speed media segment per track and refuses edits that trim AVC samples.
For unsupported edits it prints an external ffmpeg stream-copy command that
drops the edit timing, followed by the command to resume decoding.

MP4 probe and decode detect the format by its file header, cap input at
256 MiB and check the sample tables before opening the file. Preflight caps
the scan at 250,000 boxes (`MAX_BOXES`), 256 tracks and 1,000,000 samples
across tracks and fragments (`MAX_SAMPLES`). Probe lists
audio and video tracks, with chapters reported separately. Decode also caps
AVC coded dimensions at 8192 × 8192. Decode-memory admission requires one
coded frame to fit the remaining output budget, including for hash-only
decodes. All selected outputs count against
`--max-output-bytes` (64 GiB by default).

MP4 renders with B-frame reordering use unsigned composition offsets
(`ctts` version 0). A video edit cancels the shift so presentation starts at
zero.

For MP3, FLAC and Ogg Vorbis, `av decode INPUT` validates and decodes the
audio. Add `--wav OUT.wav` to save it. MP3 and Vorbis write float WAV.
FLAC writes integer WAV, preserving the coded samples at their full precision.
MP3 and FLAC accept trailing ID3v1 or APEv2 tags and zero padding.
These audio inputs refuse video output flags and suggest the WAV command.

Help prints usage and exits 0. Unknown subcommands and flags print usage
and exit 64.

## Credits

`av` uses `craft-video`, `craft-media` and `craft-audio` from
[storytold/craft-libs](https://github.com/storytold/craft-libs) at revision
`1076f1a27c8b07c367d4f53dac715e18b1a8203a` as unmodified git dependencies
(Mark, 2026-12-15). They are licensed MIT OR Apache-2.0.

Copyright (c) 2026 ArtCraft Team and the craft-libs contributors

Thanks to the ArtCraft team for the H.264, ISO BMFF, Ogg, AAC, MP3, FLAC and
Vorbis implementations.

## Render timeline

```json
{
  "version": 1,
  "duration_s": 4,
  "video": {
    "width": 3840, "height": 2160, "fps": 30,
    "segments": [
      {"path": "take.vfl", "from_slot": 0, "to_slot": 120, "at_s": 0}
    ],
    "crossfades": [],
    "fade_in_s": 0.6, "fade_out_s": 1.0
  },
  "audio": {
    "sample_rate": 48000, "channels": 2,
    "sources": [{"path": "voice.wav", "at_s": 0}],
    "master": {"integrated_lufs": -14, "true_peak_dbtp": -1}
  },
  "encode": {
    "speed": 10, "qp": 100, "tile_cols": 4, "tile_rows": 4,
    "threads": 8, "chunks": 2, "keyint_s": 60
  }
}
```

Times round to the nearest 30 fps slot. Trims are half-open. Segments start in
strictly increasing order; the most recently started segment supplies the frame.
After its trim ends, its final frame is held until the next segment or output
end. A gap before the first segment is refused (`gap_before_first_segment`).
The output contains exactly `round(duration_s * 30)` video blocks. Audio length
is `round(duration_s * 48000)` samples, within half a video frame of that grid.

Three segment kinds are accepted, with exactly one source selector:

```json
{"solid": "black", "at_s": 0, "duration_s": 0.6}
{"solid": [30, 60, 90], "at_s": 1, "duration_s": 1}
{"still": "steps/step-01.png", "at_s": 2, "duration_s": 3}
```

Solid colours are `black` or three integer RGB channels in 0..255. They access
no files. Solids and stills require a positive duration that rounds to at least
one slot, and refuse VFL trim fields; VFL segments refuse `duration_s`.
Their slot count is `round((at_s + duration_s) * 30) - round(at_s * 30)`.
They hold their last frame using the same rule as VFL trims and participate in
the same frame-count, memory, chunk and crossfade rules.
Repeated static frames use `show_existing_frame`, with the existing keyframe
successor exception. Fade frames encode normally.

PNG input uses the already locked pure-Rust `png 0.18.1` decoder (foreign-policy
`allow`, forbidden to the shell by Tier 2). Named bounds are
`STILL_FILE_BYTES_LIMIT` (64 MiB of input, including a bounded decoder read),
`STILL_DIMENSION_LIMIT` (7680 on either axis), `STILL_PIXELS_LIMIT` (7680*4320)
and `STILL_DECODE_BYTES_LIMIT` (256 MiB decoder allocation budget and output
buffer cap). Dimensions are checked from the header before allocating pixels. The full
256 MiB decoder allowance is also charged per concurrent chunk in the
render memory admission estimate whenever the timeline includes stills.
Animated PNG is refused. Palette, greyscale, RGB, alpha and 16-bit PNGs are
expanded to 8-bit BGRA; transparency is composited onto black. The existing
scaler and padding run only when the source differs from the output canvas
(normally 3840x2160). No alternate image scaler is used.

Still sources use lexical relative-path checks and descriptor-resolved
confinement beneath the opened timeline directory, require regular files and
share the 256 video-source-name cap with VFL sources. Repeated still names
share a retained descriptor and one decoded, scaled canvas per output size,
across all segments and chunks. Admission counts each retained canvas once,
in addition to each chunk's working allowance. Decode reads reopen the descriptor through
`/proc/self/fd` for independent offsets, never the original path. Refusals
include `segment_kind`, `segment_kind_fields`, `solid_colour`,
`segment_duration_s`, `still_regular_file`, `still_file_bytes_limit`,
`still_dimensions_limit`, `still_decode_bytes_limit`, `still_colour_type` and
`still_animation`. `still_colour_type` is a defensive refusal for unexpected
decoder output after palette expansion and 16-bit stripping.
`still_cache_poisoned` refuses a still cache whose lock was poisoned by a panic.

`av probe FILE` detects RIFF WAV, WebM, MP4, MP3, FLAC and Ogg Vorbis.
MP3, FLAC and Ogg Vorbis report duration in seconds, a single audio track
with rate and channel count, `bitrate` in bits per second for MP3 and Vorbis
or `bits_per_sample` for FLAC, and a `tags` object.
WAV uses the audio reader's
validation and reports format, PCM sample format, rate, channels, sample-frame
count and duration. PCM16/24/32 and float32 mono/stereo are supported, including
ancillary RIFF chunks. Streaming WAVs with unbounded chunk lengths are refused
by the same reader used for render inputs.
WAV probe input is capped at 256 MiB before sample decoding, matching WebM's
input cap (`PROBE_INPUT_LIMIT` for oversized WAV files). The `frames` key counts
audio sample frames for WAV (one sample per channel), and decoded AV1 video
frames for WebM. MP4 counts video samples in its track tables. Audio-only
WebM and MP4 report zero video frames.

A crossfade starts at an incoming segment's start. The preceding segment's held
last frame can cover a fade after its trim ends. Fades are sorted once and must
not overlap; an advancing cursor replaces per-frame searches. The frame count is
`round((at_s + duration_s) * 30) - round(at_s * 30)`. The weight runs from 0 to
255 inclusive over that interval (255 for a one-frame fade), using media-frame's
integer encoded-BGRA interpolation.
Crossfades always encode. Overlaps without a crossfade are cuts.

Optional `video.fade_in_s` and `video.fade_out_s` apply a programme envelope
after segment selection, scaling, padding, ordinary crossfades and conversion
to BT.709 limited-range I420. They fade the composed picture against black
(Y=16, U=V=128), including across any still, solid or VFL cuts. Mix supplies
the durations; source trims, holds, cut times and audio remain unchanged.
Omitted or zero durations disable the envelope and preserve existing output.

Each nonzero duration rounds to N slots and must cover at least two slots.
Fade-in occupies [0,N); fade-out occupies [programme_slots-N,programme_slots).
Their first/last weights include both endpoints: fade-in runs from black to
the composed picture over N-1 steps; fade-out runs from the composed picture
to black. This matches ffmpeg `fade=t=in:s=0:n=N-1` and
`fade=t=out:s=programme_slots-N:n=N-1` on the same composed yuv420p source.
Signed plane deltas from black use nearest-integer rounding.

Negative, non-finite, sub-two-slot and longer-than-programme nonzero durations
refuse as `programme_fade_range`. Envelopes may touch but cannot overlap
on either the seconds or rounded-slot grid (`programme_fade_overlap`).
Every slot inside either envelope encodes, even when the source repeats or
the envelope endpoint matches a neighbour; no `show_existing_frame` is used
there. Those slots count in `frames_encoded`, not `repeats`; output frame
count, timestamps, chunk boundaries and the 64 MiB chunk payload cap remain
unchanged. The plane transform runs in place on the existing output YUV
frame, using constant scratch space and the existing memory allowance.
The CBC oracle test compares decoded AV1 to ffmpeg's fade on that same
composed source with maximum absolute error of 3 in each 8-bit Y/U/V plane.

Scaling uses media-frame's separable Catmull-Rom bicubic filter (a=-0.5), with
pixel-centre alignment, clamped edges and an antialias kernel for reduction.
It maintains aspect ratio and centres on opaque black padding. Conversion is
BT.709 limited-range I420 with centred 2x2 box chroma. MP4 signals this colour
description in the H.264 SPS VUI. Filtering stays in
gamma-encoded BGRA space to match the current UI/video and
crossfade contract; it does not introduce a separate linear-light workflow.

Each WebM chunk starts at a segment boundary or at most the timeline's
`encode.keyint_s` apart. MP4 chunks start at intervals set by `--keyint-s`.
`chunks`
limits concurrent encoders; omitted, it is available cores / 8, minimum one.
`chunks * threads` must not exceed twice the available cores
(`encode_thread_budget`). Explicit `--cpu N` reserves one slot for audio and
clamps video to N−1; N=1 runs the stages serially. A conservative admission
estimate must fit `--mem` (8 GiB by default, `encode_memory_budget`): per concurrent chunk, eight times the
largest source BGRA canvas, the largest horizontal scaler intermediate
(`scaled_width * source_height * 16`), 448 bytes per output pixel for frame and
encoder working storage, 64 MiB for compressed payloads and 64 MiB for metadata.
The encoder allowance was raised after a 4K episode measured 6.61 GiB process
high-water RSS. The shared scaled-still cache adds one output-sized BGRA canvas
per distinct source, charged once across segments and chunks. Audio mastering
runs alongside the full video encode, so its conservative peak is reserved once
alongside that cache before clamping concurrent chunks:
`audio_peak + still_cache_bytes + chunks * video_working_bytes <= mem`.
See [PROGRESS.md](PROGRESS.md) for the audio allowance and stage accounting.
This is an admission estimate, not an operating-system RSS limit. Real episode
peak RSS is reported with the worker receipt. Audio retains the bounded
three-hour contract documented by media-audio. Both stages join before mux;
video packets spool to a temporary file while audio completes.
The receipt records the audio admission allowance as `audio_peak_estimate_bytes`
(bytes), alongside `peak_rss_kib` (whole-process high-water RSS in KiB). The
estimate covers audio only; compare it with RSS allowing for video and caches.
If video encoding fails while audio mastering returns a refusal, the video
error takes precedence and no audio refusal receipt is emitted. Both stages
still join and temporary files are removed. An audio preparation error takes
precedence over a video error.
WebM render uses pinned rav1e 0.8.1, Main 8-bit 420, low latency,
error-resilient frames, constant QP,
no reordering and one GOP. Actual sequence OBUs must match across chunks.
The bitstream parser reads refresh masks to choose the last shown frame's slot.
It accepts only shown key/inter frames, no frame IDs, timing models or OBU
extensions. Size overrides and non-error-resilient frames are refused before
reading refresh flags; OrderHintBits follows enable_order_hint per the AV1 spec.
Unsupported headers return `unknown_reference_state`; differing
sequence headers return `sequence_header_mismatch`. No slot-index formula is used.
The first successor of each keyframe is encoded because a displayed keyframe
cannot be re-shown. Later VFL repeats become five-byte show-existing units.

WebM includes a block for every output frame, BlockDuration on video blocks and
cues for each keyframe. Millisecond timestamps alternate 33/34 ms; the segment
duration retains the exact audio sample duration. Sparse VFR playback and upload
behaviour remain outside this CFR contract. Audio uses the same mastering,
Opus reconstruction ceiling checks, pre-skip and terminal padding as `av audio`.

The render timeline accepts optional top-level `"chapters": [{"t": 0.0,
"title": "Introduction"}, {"t": 1.5, "title": "Proxmox — HA"}]`. Starts are
seconds: the first must be zero, all must be strictly ascending (also after
rounding to nanoseconds) and less than `duration_s`. Titles must be nonblank
after trimming; their original text is retained. Invalid chapters fail before
encoding. Absent or empty chapters preserve the existing WebM bytes. Nonempty
chapters are stored as Matroska Chapters before the first Cluster, with English
display language. MP4 writes QuickTime chapter text and Nero `chpl` chapters.
`av probe` includes `"chapters": [{"t": 0.0, "title":
"Introduction"}]`, using seconds, or an empty list when none exist.

Unknown JSON fields, non-relative or parent-traversing paths, oversized timelines,
more than 10,000 segments/fades, duration over three hours, non-30-fps/incomplete
VFL, out-of-range trims and invalid encoder settings are refused. Exit 2 means
input/execution error; exit 3 means refused mastering; exit 4 means published
output with an undelivered receipt (EPIPE preserves the outcome). Output stages beside the
destination and publishes atomically without replacing an existing file.

The JSON receipt reports frame/encode/repeat/keyframe/chunk counts, stage wall
and process CPU seconds, effective fps, bytes and the complete audio receipt.
`peak_rss_kib` reads the Linux process high-water RSS (`VmHWM`) at receipt time,
covering validation, audio and all video workers, rather than summing per-thread
resident pages. It is null if Linux process metrics are unavailable.
`repeats` counts injected units; keyframe successors are included in encoded
frames. CPU accounting uses Linux process counters, including encoder threads.
The nested audio byte count is codec payload bytes. The outer byte count is
the complete output file. Only the active/outgoing segment pair retains decoded canvases per
chunk. A completed batch is muxed in order and released before another starts;
at most `chunks` results are retained. Each chunk's coded payload is capped at
64 MiB (`chunk_bytes_limit`), plus at most 324,000 five-byte repeats and bounded
frame/position metadata. Whole-episode compressed video is never retained.

At most 256 distinct normalised relative VFL and still path names are accepted
(`too_many_sources`); this conservative source-name cap is checked before any
VFL directory is opened, even if some names would resolve to the same source.
Repeated names share one open and one frame-count scan. Distinct names are opened
with O_DIRECTORY and O_NOFOLLOW, confined, then deduplicated by descriptor-resolved
canonical path: aliases share the retained descriptor and cached frame count,
and their temporary duplicate descriptor is immediately closed. At most 256
source directory descriptors are retained, plus one temporary validation open.
Their descriptor-resolved paths must lie beneath the canonical directory of the
opened timeline file. Every reader, scan and lazy chunk read uses that retained
descriptor via `/proc/self/fd`; original source paths are never reopened. Files
inside the VFL must be regular and cannot be symlinks. Segment slots are bounded
by a verified frame scan and all subsequent slot/coverage arithmetic is checked.
Source canvas sizes and all memory-estimate products and sums use checked
arithmetic, refusing overflow as `encode_memory_budget`.
Audio must explicitly request 48 kHz stereo (`audio_sample_rate`, `audio_channels`).

Worker-only benchmark reference: `cargo build --release -p av --example reference`,
then `reference TIMELINE.json` writes lossless Y4M through the exact same pixel
composition path. Captures and benchmark outputs must stay outside the repository.

The example QP, keyframe interval and chunk count are provisional measurement
settings. Choosing the YouTube master settings requires quality/performance
results; this command does not upload or install anything.

## Still images and image sequences

| Format | Read | Write |
| --- | --- | --- |
| PNG | Still PNG | Lossless |
| JPEG | JPEG, including progressive | Baseline JPEG |
| AVIF | Still AVIF, including alpha | Lossy AVIF, including alpha |
| WebP | Lossy, lossless and animated WebP | Lossy VP8 and lossless VP8L stills |
| GIF | Stills and animated GIF | Stills and animated clips |

AVIF and WebP are web choices for photos with transparency. JPEG has the
widest compatibility and composites transparency onto white. Use WebP with
`--lossless` or PNG for bit-exact 8-bit pixels. The rav1e (BSD-2-Clause)
AVIF encoder cannot encode bit-exact AVIF. The pure-Rust container wrapper
is avif-serialize (BSD-3-Clause), also used by ravif.

```text
av convert poster.png poster.avif --quality 78 --max-size 1920
av convert *.jpg --to webp --out web --quality 80 --strip
av convert poster.png poster.webp --lossless --srgb
av probe poster.webp --json
av frame clip.mp4 cover.jpg --at 0:42
av thumbs clip.webm thumbs --every 10s --max-size 320
av frames clip.webm frames --fps 12
av slideshow slides slideshow.mp4 --each 3s --size 1280x720
av gif clip.mp4 excerpt.gif --from 2s --to 5s --fps 12 --width 480 --loop 0
av convert excerpt.gif excerpt.webm
av convert excerpt.webm excerpt-again.gif
```

- File extensions select input and output formats for conversion. Batch
  conversion creates the output directory and keeps each input's stem.
  Outputs must be new files.
- `--quality` runs from 0 to 100 and defaults to 80 for JPEG, AVIF, WebP
  and still GIF, where it controls palette quantisation effort. PNG refuses
  the quality flag. `--lossless` selects VP8L
  for WebP. `--size` sets exact dimensions. `--max-size` fits within a
  square, preserving aspect ratio without upscaling.
- `--strip` removes EXIF and XMP and keeps ICC. `--srgb` converts
  managed colours to sRGB and removes the original profile. GIF can
  carry an ICC profile. Use `--strip` before writing GIF from a file with
  EXIF or XMP.
- `probe` reports width, height, bit depth, alpha, ICC or CICP information
  and frame count. An animated input needs an animation output path.
  Use `convert` on animated GIF or WebP to produce MP4 or WebM.
- `frame` grabs the picture at the given presentation timestamp. `thumbs`
  defaults to one frame every 10 seconds. `frames` defaults to all video
  frames. Both write numbered PNG files to the given directory.
- `slideshow` uses directory name order or the order of explicit inputs.
  It holds each picture for three seconds by default. Slideshows and
  animated GIF conversions to video use the 30 fps render path and omit
  audio. GIF clips use a shared palette with ordered dithering, and
  `--loop 0` repeats indefinitely.
- Image commands accept `--dry-run` to print the job and `--json` to include
  a machine-readable `hint` on unsupported formats and options.

All image families are on by default. A lean binary can be built with
`cargo build --release -p av --no-default-features`. Enable selected
families with `--features image-png,image-jpeg,image-avif,image-webp,image-gif`.
The other image features enable `image-png` for common PNG I/O and frame
staging. Timeline rendering retains its existing PNG support in lean builds.
