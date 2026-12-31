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
prefill after seeking and resume. `close()` or Drop shuts down the owner.

One dedicated thread owns all PipeWire objects, as in portald. The process
callback runs on its main loop (no RT_PROCESS), uses a short shared ring mutex,
and allocates nothing. It fills only what the graph requests for the cycle, or
the whole buffer when PipeWire requests no amount. Control submits to a one-request channel without
waiting for space, then waits up to six seconds for the backend reply. A
control timeout disconnects the command channel. Later writes, control calls
and `close()` immediately return an error telling the caller to reopen the
output. An exited owner also returns an error immediately. Call from the
player thread.

`open()` waits up to six seconds for the stream to become ready. A failed
open, `close()` after its control request, and Drop give a still-connected
owner up to 100 ms to finish after the command channel is disconnected.
If the owner is stuck, its detached thread, PipeWire connection and stream,
and per-output ring and clock state can remain until it unwinds or the process
exits. Each new output has its own stream, state and command channel.

`clock()` is a cycle-granularity snapshot, not wall-clock extrapolation.
Position is submitted frames minus backend queue, converter buffering and
nonnegative device delay, clamped to the previous position. Graph ticks are
converted with PipeWire's reported fraction into input-rate frames. Latency
also includes the application ring. Timestamp is PipeWire's monotonic report
time. Position freezes while paused, counts underrun silence while running,
and never decreases across seeks. Map `epoch_origin` to the seek target when
`epoch` changes. `valid` is false until the first timing report of each epoch, and once
the output has failed or its owner has exited.
`underrun_frames` counts inserted silence over the output's lifetime.

`reachable()` probes the configured PipeWire Unix socket with a 100 ms limit.
A blocked socket connection can leave one probe thread waiting for the
kernel. Other probes return false while that connection is pending.

Headless tests cover buffering, clock/seek arithmetic and stalled or exited
owners. The live test uses `reachable()` and opens and closes a paused stream
when the daemon is reachable. For a later authorised desk check, the command
below plays one second of 440 Hz audio.

`cargo run -p media-out --example tone`
