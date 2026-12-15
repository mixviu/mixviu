use std::num::NonZeroU64;

use super::{MAX_BYTES, Picture, Result, check_size, from_web_pixels, rgba};

pub struct Frame {
    pub rgba: Vec<u8>,
    pub delay_ms: u32,
}

pub struct Animation {
    pub width: u32,
    pub height: u32,
    pub frames: Vec<Frame>,
    pub icc: Option<Vec<u8>>,
}

fn read_frames(bytes: &[u8], info: &craft_gif::Info, max_frames: usize) -> Result<Animation> {
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    check_size(width, height)?;
    let size = width as usize * height as usize * 4;
    if !craft_gif::plausible(info.bytes_to_back(4, 1 << 28), bytes.len(), 1 << 14) {
        return Err(format!(
            "a {} byte file cannot hold a {width}x{height} picture",
            bytes.len()
        )
        .into());
    }
    let mut options = gif::DecodeOptions::new();
    // Keep the decoder indexed. The block scan already interpreted Graphic Control
    // Extensions, including those consumed by Plain Text blocks.
    options.set_memory_limit(gif::MemoryLimit::Bytes(
        NonZeroU64::new((MAX_BYTES - size) as u64).unwrap(),
    ));
    let mut decoder = options.read_info(bytes)?;
    let icc = decoder.icc_profile().map(<[u8]>::to_vec);
    let global = decoder.global_palette().map(<[u8]>::to_vec);
    let mut canvas = vec![0; size];
    let mut frames = Vec::new();
    for descriptor in info.frames.iter().take(max_frames) {
        if (frames.len() + 1) * size > MAX_BYTES {
            return Err("GIF animation could not be decoded completely: ByteLimit".into());
        }
        let frame = decoder
            .read_next_frame()?
            .ok_or("GIF has no complete frame")?;
        let palette = frame
            .palette
            .as_deref()
            .or(global.as_deref())
            .ok_or("GIF has no colour table")?;
        let (fw, fh) = (usize::from(frame.width), usize::from(frame.height));
        let (left, top) = (usize::from(frame.left), usize::from(frame.top));
        let visible_width = fw.min((width as usize).saturating_sub(left));
        let visible_height = fh.min((height as usize).saturating_sub(top));
        let mut rgba = canvas.clone();
        for y in 0..visible_height {
            for x in 0..visible_width {
                let index = frame.buffer[y * fw + x];
                if Some(index) == descriptor.transparent {
                    continue;
                }
                let colour = usize::from(index) * 3;
                if let Some(rgb) = palette.get(colour..colour + 3) {
                    let dest = ((top + y) * width as usize + left + x) * 4;
                    rgba[dest..dest + 4].copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                }
            }
        }
        match descriptor.disposal {
            2 => {
                for y in top..top + visible_height {
                    let start = (y * width as usize + left) * 4;
                    if visible_width > 0 {
                        canvas[start..start + visible_width * 4].fill(0);
                    }
                }
            }
            3 => {}
            _ => canvas.copy_from_slice(&rgba),
        }
        frames.push(Frame {
            rgba,
            delay_ms: u32::from(descriptor.delay_cs) * 10,
        });
    }
    if frames.is_empty() {
        return Err("GIF has no complete frame".into());
    }
    Ok(Animation {
        width,
        height,
        frames,
        icc,
    })
}

pub fn animation(bytes: &[u8], max_frames: usize) -> Result<Animation> {
    let info = craft_gif::scan(bytes, max_frames + 1).ok_or("invalid GIF header")?;
    if info.frames.len() > max_frames {
        return Err("GIF animation could not be decoded completely: FrameLimit".into());
    }
    if !info.complete {
        return Err("GIF animation could not be decoded completely: damaged GIF".into());
    }
    read_frames(bytes, &info, max_frames)
}

pub fn decode(bytes: &[u8]) -> Result<Picture> {
    let info = craft_gif::scan(bytes, 100_001).ok_or("invalid GIF header")?;
    if !info.complete {
        return Err("GIF is truncated or has too many frames".into());
    }
    let animation = read_frames(bytes, &info, 1)?;
    let first = animation
        .frames
        .into_iter()
        .next()
        .ok_or("GIF has no complete frame")?;
    let (width, height) = (animation.width, animation.height);
    let alpha = info.frames.iter().any(|frame| frame.transparent.is_some());
    let mut image = if alpha {
        rgba(width, height, first.rgba)?
    } else {
        let pixels = first
            .rgba
            .chunks_exact(4)
            .flat_map(|p| [p[0], p[1], p[2]])
            .collect();
        from_web_pixels(width, height, pixels, false)?
    };
    image.icc = animation.icc;
    let depth = if bytes[10] & 0x80 != 0 {
        (bytes[10] & 7) + 1
    } else {
        (bytes[info.frames[0].offset + 9] & 7) + 1
    };
    Ok(Picture {
        image,
        depth,
        frames: info.frames.len().try_into()?,
    })
}
