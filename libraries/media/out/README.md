# media-out

Output only: native-endian interleaved f32, mono or stereo at 44.1/48 kHz,
autoconnected to the default PipeWire sink. No capture, sink selection, volume,
mute, decoding or player policy. Uses portald's pinned PipeWire 0.10.1 and
v0_3_34 features; the timing call requires system PipeWire >= 0.3.50.
The admission's exit is a pure-Rust PipeWire native-protocol client.

`Output::open(rate, channels, capacity_frames)` opens paused. On the player's
thread, call `write(&interleaved_samples)` and retain any unaccepted frames;
the return value is frames accepted. Capacity is fixed (maximum ten seconds),
and partial frames are errors. Prefill, then `resume()`. `pause()` preserves
queued PCM. `flush()` pauses, drops both queues and starts a new clock epoch;
prefill after seeking and resume. `close()` or Drop disconnects and joins.

One dedicated thread owns all PipeWire objects, as in portald. The process
callback runs on its main loop (no RT_PROCESS), uses a short shared ring mutex,
and allocates nothing. Control has a one-request bounded channel; methods
acknowledge backend calls synchronously. Do not call from a realtime thread.
Backend failure makes subsequent writes/control return errors.

`clock()` is a cycle-granularity snapshot, not wall-clock extrapolation.
Position is submitted frames minus backend queue, converter buffering and
nonnegative device delay, clamped to the previous position. Graph ticks are
converted with PipeWire's reported fraction into input-rate frames. Latency
also includes the application ring. Timestamp is PipeWire's monotonic report
time. Position freezes while paused, counts underrun silence while running,
and never decreases across seeks. Map `epoch_origin` to the seek target when
`epoch` changes. `valid` is false until the first timing report of each epoch.
`underrun_frames` counts inserted silence over the output's lifetime.

Headless tests cover buffering and clock/seek arithmetic. The live test probes
the daemon socket, prints SKIP if unreachable, and opens/closes paused without
playing anything. For a later authorised desk check only:
`cargo run -p media-out --example tone` plays one second of 440 Hz audio.
