use super::{Info, Result, Samples, Tags, tags};
use craft_audio::{mp3, mpa};
use craft_media::bitstream::BitReader;

// The gapless tag splits the total codec delay into the LAME encoder delay
// and the conventional 529-sample decoder delay.
const DECODER_DELAY: u32 = 529;

pub(super) fn sniff(bytes: &[u8]) -> bool {
    mpa::parse_header(bytes).is_ok_and(|h| h.layer == 3)
}

fn frame(bytes: &[u8]) -> Result<(mpa::Header, &[u8])> {
    let header = mpa::parse_header(bytes)?;
    if header.layer != 3 {
        return Err("MP3: expected Layer III".into());
    }
    if header.frame_bytes == 0 {
        return Err("MP3: free-format bitrate is unsupported".into());
    }
    let frame = bytes
        .get(..header.frame_bytes)
        .ok_or("MP3: truncated frame")?;
    Ok((header, frame))
}

pub(super) struct Stream<'a> {
    bytes: &'a [u8],
    packets: usize,
    skip: u64,
    frames: u64,
}

impl<'a> Stream<'a> {
    pub(super) fn open(mut bytes: &'a [u8], mut tags: Tags) -> Result<(Info, Self)> {
        if bytes.len() >= 128
            && let Some(legacy) = bytes
                .get(bytes.len() - 128..)
                .filter(|tail| tail.starts_with(b"TAG"))
        {
            for (name, range) in [
                ("title", 3..33),
                ("artist", 33..63),
                ("album", 63..93),
                ("date", 93..97),
                ("comment", 97..127),
            ] {
                let text: String = legacy[range]
                    .iter()
                    .take_while(|&&b| b != 0)
                    .map(|&b| char::from(b))
                    .collect();
                let text = text.trim_end();
                if !text.is_empty() {
                    tags.entry(name.into()).or_insert_with(|| text.into());
                }
            }
            bytes = &bytes[..bytes.len() - 128];
        }
        let (_, first) = frame(bytes)?;
        let gapless = mp3::InfoTag::parse(first).and_then(|tag| {
            bytes = &bytes[first.len()..];
            tag.delay_padding
        });
        let (first, _) = frame(bytes)?;
        let mut rest = bytes;
        let mut packets = 0;
        let mut samples = 0;
        let mut rates = 0_u64;
        while !rest.is_empty() {
            let (h, packet) = frame(rest)?;
            if h.sample_rate != first.sample_rate || h.channels() != first.channels() {
                return Err("MP3: sample rate or channel count changes inside the stream".into());
            }
            rest = &rest[packet.len()..];
            packets += 1;
            samples += h.samples() as u64;
            rates += u64::from(h.bitrate_kbps);
        }
        let (skip, frames) = if let Some((delay, padding)) = gapless {
            let trim = u64::from(delay) + u64::from(padding);
            let skip = u64::from(delay + DECODER_DELAY);
            (
                skip,
                samples
                    .checked_sub(trim.max(skip))
                    .ok_or("MP3: invalid gapless trim")?,
            )
        } else {
            (0, samples)
        };
        let info = Info {
            container: "mp3",
            codec: "A_MPEG/L3",
            rate: first.sample_rate,
            channels: first.channels().try_into()?,
            frames: Some(frames),
            packets: Some(packets),
            bitrate: Some(rates * 1000 / packets as u64),
            bits: None,
            tags,
        };
        Ok((
            info,
            Self {
                bytes,
                packets,
                skip,
                frames,
            },
        ))
    }

    pub(super) fn decode(&self, mut emit: impl FnMut(Samples<'_>) -> Result<()>) -> Result<usize> {
        let mut decoder = mp3::Decoder::new();
        let mut bytes = self.bytes;
        let mut skip = self.skip;
        let mut remaining = self.frames;
        while !bytes.is_empty() {
            let (_, packet) = frame(bytes)?;
            let mut pcm = decoder.decode(packet)?.channels;
            let len = pcm[0].len() as u64;
            let start = skip.min(len);
            skip -= start;
            let n = (len - start).min(remaining);
            for plane in &mut pcm {
                plane.truncate((start + n) as usize);
                plane.drain(..start as usize);
            }
            emit(Samples::Float(&pcm))?;
            remaining -= n;
            bytes = &bytes[packet.len()..];
        }
        if remaining != 0 {
            return Err("MP3: stream is shorter than its declared duration".into());
        }
        Ok(self.packets)
    }
}

pub(super) fn encode(
    rate: u32,
    pcm: &[&[f32]],
    kbps: u32,
    vbr: Option<u8>,
    tags: &Tags,
) -> Result<Vec<u8>> {
    // Q controls the native quantizer's bitrate budget and low-pass. VBR then
    // stores each frame at the smallest legal bitrate that carries its bits.
    const VBR_BUDGETS: [u32; 10] = [320, 256, 224, 192, 160, 128, 112, 96, 80, 64];
    let bitrate = vbr.map_or(kbps, |q| VBR_BUDGETS[usize::from(q)]);
    let mut encoder = mp3::Encoder::new(mp3::Config::cbr(rate, pcm.len(), bitrate))?;
    let mut frames = encoder.encode(pcm);
    frames.extend(encoder.flush());
    let (_, first) = frame(&frames)?;
    let side = if pcm.len() == 1 { 17 } else { 32 };
    let mut info = first.to_vec();
    info[4..].fill(0);
    if vbr.is_some() {
        frames = reframe(&frames, side)?;
    }
    let count = u32::try_from(encoder.frames())?;
    let audio_bytes = u32::try_from(info.len() + frames.len())?;
    let delay = encoder.delay() - DECODER_DELAY;
    let padding =
        u32::try_from(encoder.frames() * encoder.frame_samples() as u64 - pcm[0].len() as u64)?
            - delay;
    let at = 4 + side;
    info[at..at + 4].copy_from_slice(if vbr.is_some() { b"Xing" } else { b"Info" });
    info[at + 4..at + 8].copy_from_slice(&3_u32.to_be_bytes());
    info[at + 8..at + 12].copy_from_slice(&count.to_be_bytes());
    info[at + 12..at + 16].copy_from_slice(&audio_bytes.to_be_bytes());
    // The LAME-style extension signals gapless trimming to external decoders.
    let extension = &mut info[at + 16..at + 40];
    extension[..9].copy_from_slice(b"LAME-av  ");
    extension[21..24].copy_from_slice(&((delay << 12) | padding).to_be_bytes()[1..]);
    let mut output = tags::write_id3(tags);
    output.extend(info);
    output.extend(frames);
    Ok(output)
}

// Repack the native MPEG-1 encoder's long-block frames. Its bit reservoir
// places each frame's main data in a concatenation of slots, potentially
// beginning in an earlier frame. Recover that byte-aligned data and place it
// wholly in the new frame, with main_data_begin reset to zero.
fn reframe(mut bytes: &[u8], side: usize) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    let mut reservoir = Vec::new();
    let slot = 4 + side;
    while !bytes.is_empty() {
        let (h, packet) = frame(bytes)?;
        let mut reader = BitReader::new(&packet[4..slot]);
        let back = reader.read_bits(9)? as usize;
        reader.skip(if side == 17 { 9 } else { 11 })?; // private bits and scfsi
        let mut bits = 0;
        for _ in 0..h.channels() * 2 {
            bits += reader.read_bits(12)? as usize; // part2_3_length
            reader.skip(47)?;
        }
        let start = reservoir
            .len()
            .checked_sub(back)
            .ok_or("MP3: invalid reservoir offset")?;
        reservoir.extend_from_slice(&packet[slot..]);
        let coded = reservoir
            .get(start..start + bits.div_ceil(8))
            .ok_or("MP3: truncated reservoir payload")?;
        let rates = mp3::bitrates(h.sample_rate);
        let (index, size) = rates
            .iter()
            .map(|rate| (144_000 * rate / h.sample_rate) as usize)
            .enumerate()
            .find(|&(_, n)| n >= slot + coded.len())
            .ok_or("MP3: VBR frame exceeds maximum bitrate")?;
        let offset = output.len();
        output.extend_from_slice(&packet[..slot]);
        output[offset + 2] = output[offset + 2] & 0x0d | ((index + 1) as u8) << 4;
        output[offset + 4] = 0;
        output[offset + 5] &= 0x7f;
        output.extend_from_slice(coded);
        output.resize(offset + size, 0);
        // A later frame can refer to at most the last 511 bytes.
        let discard = reservoir.len().saturating_sub(511);
        reservoir.drain(..discard);
        bytes = &bytes[packet.len()..];
    }
    Ok(output)
}
