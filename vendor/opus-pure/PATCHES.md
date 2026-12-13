# opus-pure 0.2.3

Source: registry archive SHA256
`5afacd236411dddcc284983066ef66b27e306e53ce4de85cd745b3da9be8a0be`.
Upstream licence and attribution are retained unchanged.

The sole runtime patch clamps the CELT pitch period after half-rate refinement,
before the prefilter uses it. Refinement can return 1023 even though the search
was capped at 1022. Signalling 1023 requires octave 6, outside the six-symbol
octave alphabet (0..5), corrupting the packet's entropy stream. The decoder's
largest representable period is 1022.

Regression: `media-opus`'s `low_pitch_prefilter_stays_in_bitstream_range`, a
generated quiet sawtooth around the period boundary, checks encoder/decoder
entropy agreement and decoded amplitude. No recorded audio is included.

Remove this patch when a pinned upstream release includes the boundary repair
and passes the same regression and media mastering/oracle tests.
