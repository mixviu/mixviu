//! Shared text-pane defaults and physical-pixel row geometry.
use serde::Deserialize;
use std::sync::OnceLock;

#[derive(Debug, Deserialize)]
pub struct Profile {
    pub family: String,
    pub weight: u16,
    pub size: f64,
    pub size_key: String,
    pub inset: f32,
    pub frame_top: f32,
    pub frame_bottom: f32,
}

pub fn profile() -> &'static Profile {
    static PROFILE: OnceLock<Profile> = OnceLock::new();
    PROFILE.get_or_init(|| {
        strict::from_str(include_str!("text-pane.json")).expect("text-pane profile")
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grid {
    pub pitch_px: u32,
    pub baseline_px: i32,
}

/// Inputs are unrounded physical font metrics. Round only the final grid.
pub fn grid(ascent: f32, descent: f32, leading: f32) -> Grid {
    let pitch_px = (ascent + descent.abs() + leading).ceil().max(1.0) as u32;
    Grid {
        pitch_px,
        baseline_px: (ascent + (pitch_px as f32 - ascent - descent.abs()) / 2.0).round() as i32,
    }
}

pub fn snap(value: f32, scale: f32) -> f32 {
    (value * scale).round() / scale
}

/// Read the selected face's horizontal metrics without a renderer dependency.
/// Table offsets in an OpenType collection remain relative to the file.
pub fn font_grid(data: &[u8], index: u32, size: f32, scale: f32) -> Option<Grid> {
    fn u16_at(data: &[u8], at: usize) -> Option<u16> {
        Some(u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?))
    }
    fn u32_at(data: &[u8], at: usize) -> Option<u32> {
        Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
    }
    let offset = if data.get(..4)? == b"ttcf" {
        if index >= u32_at(data, 8)? {
            return None;
        }
        u32_at(data, 12 + index as usize * 4)? as usize
    } else if index == 0 {
        0
    } else {
        return None;
    };
    let table = |tag: &[u8]| -> Option<usize> {
        for i in 0..usize::from(u16_at(data, offset + 4)?) {
            let at = offset + 12 + i * 16;
            if data.get(at..at + 4)? == tag {
                return Some(u32_at(data, at + 8)? as usize);
            }
        }
        None
    };
    let em = f32::from(u16_at(data, table(b"head")? + 18)?);
    if em == 0.0 {
        return None;
    }
    let hhea = table(b"hhea")?;
    let metric = |at| Some(f32::from(u16_at(data, hhea + at)? as i16) * size * scale / em);
    Some(grid(metric(4)?, metric(6)?, metric(8)?))
}
