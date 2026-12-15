# Audio fixtures

`lame-chirp.mp3` is an original synthetic mono chirp, encoded with LAME 4.0.
Create `tone.raw` with Mix:

```mix
$pcm = buffer()
for $i in range(0, 11999)
  $phase = 0.6 + (0.067 * $i) + (0.000005 * $i * $i)
  $word = trunc(15000 * sin($phase)) + 65536
  buffer_push($pcm, $word % 256, trunc($word / 256) % 256)
end
write_file("tone.raw", $pcm)
```

```text
lame --silent -r -s 48 --bitwidth 16 --signed --little-endian -m m -b 192 tone.raw lame-chirp.mp3
```
