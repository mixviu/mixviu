use super::{Info, Result, Samples, Tags, plane_len, tags};
use craft_audio::{mp3, mpa};
use craft_media::bitstream::BitReader;
use std::borrow::Cow;

// LAME's VbrTag.c stores encoder delay only. FFmpeg's mp3dec.c adds the
// decoder's 529 samples to the head trim and subtracts them from the tail.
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
    pub(super) fn open(bytes: &'a [u8], mut tags: Tags) -> Result<(Info, Self)> {
        let mut bytes = tags::strip_trailing_metadata(bytes, &mut tags)?;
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
        while !tags::is_padding(rest) {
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
            let skip = u64::from(delay) + u64::from(DECODER_DELAY);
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
                bytes: &bytes[..bytes.len() - rest.len()],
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
            let len = plane_len(&pcm)? as u64;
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
    let (header, _) = frame(&frames)?;
    let side = if pcm.len() == 1 { 17 } else { 32 };
    let frames = if vbr.is_some() {
        reframe(&frames, side)?
    } else {
        Cow::Borrowed(frames.as_slice())
    };
    let variable = matches!(frames, Cow::Owned(_));
    let at = 4 + side;
    let (info_header, size) = fit_frame(&frames[..4], &header, at + 156, bitrate)
        .ok_or("MP3: no bitrate fits the Xing/Info header")?;
    let mut info = vec![0; size];
    info[..4].copy_from_slice(&info_header);
    let count = u32::try_from(encoder.frames())?;
    let audio_bytes = u32::try_from(info.len() + frames.len())?;
    // craft-audio reports the total analysis, synthesis and overlap delay.
    let delay = encoder
        .delay()
        .checked_sub(DECODER_DELAY)
        .filter(|&n| n <= 0xfff)
        .ok_or("MP3: encoder delay does not fit the gapless tag")?;
    let padding = (u64::from(count) * encoder.frame_samples() as u64)
        .checked_sub(pcm[0].len() as u64)
        .and_then(|n| n.checked_sub(u64::from(delay)))
        .filter(|&n| (u64::from(DECODER_DELAY)..=0xfff).contains(&n))
        .ok_or("MP3: encoder padding does not fit the gapless tag")? as u32;
    info[at..at + 4].copy_from_slice(if variable { b"Xing" } else { b"Info" });
    info[at + 4..at + 8].copy_from_slice(&15_u32.to_be_bytes());
    // As in LAME, the frame count excludes this tag frame and the byte count includes it.
    info[at + 8..at + 12].copy_from_slice(&count.to_be_bytes());
    info[at + 12..at + 16].copy_from_slice(&audio_bytes.to_be_bytes());
    let mut offset = size;
    let mut frame_index = 0;
    for (percent, entry) in info[at + 16..at + 116].iter_mut().enumerate().skip(1) {
        let target = u64::from(count) * percent as u64 / 100;
        while frame_index < target {
            let (_, packet) = frame(&frames[offset - size..])?;
            offset += packet.len();
            frame_index += 1;
        }
        *entry = (offset as u64 * 256 / u64::from(audio_bytes)).min(255) as u8;
    }
    let quality = if variable {
        u32::from(vbr.unwrap_or_default()) * 10
    } else {
        0
    };
    info[at + 116..at + 120].copy_from_slice(&quality.to_be_bytes());
    // The LAME-style extension signals gapless trimming to external decoders.
    let extension = &mut info[at + 120..at + 156];
    extension[..9].copy_from_slice(b"LAME-av  ");
    extension[9] = if variable { 4 } else { 1 }; // rev 0, VBR or CBR
    extension[20] = bitrate.min(255) as u8;
    extension[21..24].copy_from_slice(&((delay << 12) | padding).to_be_bytes()[1..]);
    extension[28..32].copy_from_slice(&audio_bytes.to_be_bytes());
    extension[32..34].copy_from_slice(&lame_crc(&frames).to_be_bytes());
    let crc = lame_crc(&info[..at + 154]);
    info[at + 154..at + 156].copy_from_slice(&crc.to_be_bytes());
    let mut output = tags::write_id3(tags);
    output.extend(info);
    output.extend_from_slice(&frames);
    Ok(output)
}

fn lame_crc(bytes: &[u8]) -> u16 {
    let mut crc = 0;
    for &byte in bytes {
        crc ^= u16::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xa001 * (crc & 1));
        }
    }
    crc
}

// Try MPEG-1 bitrates while retaining the original padding and other low bits.
fn fit_frame(
    bytes: &[u8],
    h: &mpa::Header,
    min_size: usize,
    min_rate: u32,
) -> Option<([u8; 4], usize)> {
    let padding = usize::from((bytes[2] >> 1) & 1);
    let (index, size) = mp3::bitrates(h.sample_rate)
        .iter()
        .enumerate()
        .filter(|&(_, rate)| *rate >= min_rate)
        .map(|(index, rate)| (index, (144_000 * rate / h.sample_rate) as usize + padding))
        .find(|&(_, size)| size >= min_size)?;
    let mut header: [u8; 4] = bytes[..4].try_into().ok()?;
    header[2] = header[2] & 0x0f | ((index + 1) as u8) << 4;
    Some((header, size))
}

// Repack the native MPEG-1 encoder's long-block frames. Its bit reservoir
// places each frame's main data in a concatenation of slots, potentially
// beginning in an earlier frame. Recover that byte-aligned data and place it
// wholly in the new frame, with main_data_begin reset to zero.
fn reframe(original: &[u8], side: usize) -> Result<Cow<'_, [u8]>> {
    let mut bytes = original;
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
        let Some((header, size)) = fit_frame(packet, &h, slot + coded.len(), 0) else {
            // This frame still needs main data stored in previous frames. Keep
            // the original stream intact so those reservoir references survive.
            return Ok(Cow::Borrowed(original));
        };
        let offset = output.len();
        output.extend_from_slice(&header);
        output.extend_from_slice(&packet[4..slot]);
        output[offset + 4] = 0;
        output[offset + 5] &= 0x7f;
        output.extend_from_slice(coded);
        output.resize(offset + size, 0);
        // A later frame can refer to at most the last 511 bytes.
        let discard = reservoir.len().saturating_sub(511);
        reservoir.drain(..discard);
        bytes = &bytes[packet.len()..];
    }
    Ok(Cow::Owned(output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use craft_media::bitstream::BitWriter;

    #[test]
    fn bitrate_rewrite_preserves_the_44100_hz_padding_slot() {
        let original = [0xff, 0xfb, 0x92, 0xc4];
        let (rewritten, len) =
            fit_frame(&original, &mpa::parse_header(&original).unwrap(), 262, 0).unwrap();
        assert_eq!(rewritten, [0xff, 0xfb, 0x62, 0xc4]);
        assert_eq!(len, 262);
        assert_eq!(mpa::parse_header(&rewritten).unwrap().frame_bytes, len);
    }

    #[test]
    fn oversized_vbr_frame_keeps_its_original_reservoir() {
        // MPEG-1 mono at 48 kHz: 960-byte frames, 939-byte data slots.
        // The second frame needs 940 bytes, including data from the first.
        let mut bytes = Vec::new();
        for (back, bits) in [(0, 0), (16, 3760)] {
            let mut side = BitWriter::new();
            side.write_bits(back, 9);
            side.write_bits(0, 9);
            for _ in 0..2 {
                side.write_bits(bits, 12);
                side.write_bits(0, 31);
                side.write_bits(0, 16);
            }
            bytes.extend_from_slice(&[0xff, 0xfb, 0xe4, 0xc4]);
            bytes.extend(side.finish());
            bytes.resize(bytes.len() + 939, 0x55);
        }
        let output = reframe(&bytes, 17).unwrap();
        assert!(matches!(output, Cow::Borrowed(_)));
        assert_eq!(output.as_ref(), bytes);
    }

    #[test]
    fn mono_cbr_and_vbr_keep_gapless_samples() {
        let pcm: Vec<_> = (0..1153).map(|i| (i as f32 * 0.05).sin() * 0.1).collect();
        for (quality, kind) in [(None, b"Info"), (Some(4), b"Xing")] {
            let bytes = encode(48_000, &[&pcm], 32, quality, &Tags::new()).unwrap();
            assert_eq!(&bytes[21..25], kind);
            let gapless = u32::from_be_bytes([0, bytes[162], bytes[163], bytes[164]]);
            assert_eq!(gapless >> 12, 528); // craft's 1057-sample lag minus decoder delay
            assert_eq!(gapless & 0xfff, 623);
            let (info, stream) = Stream::open(&bytes, Tags::new()).unwrap();
            assert_eq!(info.channels, 1);
            assert_eq!(info.frames, Some(1153));
            let mut decoded = 0;
            stream
                .decode(|block| {
                    decoded += block.frames();
                    Ok(())
                })
                .unwrap();
            assert_eq!(decoded, pcm.len());
        }
    }
}
