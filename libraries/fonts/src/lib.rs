// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared embedded faces and opt-in asynchronous installed-family discovery.

#[cfg(feature = "discovery")]
pub mod installed;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Normal,
    Italic,
    Oblique,
}

/// A catalogue face; collection indices and generations also identify future
/// discovered faces. Bytes are shared, never re-embedded by a consumer.
#[derive(Clone, Copy, Debug)]
pub struct FaceRef<'a> {
    pub name: &'a str,
    pub family: &'a str,
    pub weight: u16,
    pub style: Style,
    /// CSS percentage, 100 is normal width.
    pub stretch: u16,
    pub monospace: bool,
    pub collection_index: u32,
    pub generation: u64,
    pub bytes: &'a [u8],
}

macro_rules! face {
    ($name:literal, $family:literal, $weight:literal, $mono:literal) => {
        FaceRef {
            name: $name,
            family: $family,
            weight: $weight,
            style: Style::Normal,
            stretch: 100,
            monospace: $mono,
            collection_index: 0,
            generation: 0,
            bytes: include_bytes!(concat!("../../toolkit/assets/fonts/", $name, ".ttf")),
        }
    };
}

pub const INTER_WEIGHTS: &[u16] = &[300, 400, 500, 600, 700];
pub static EMBEDDED: &[FaceRef<'static>] = &[
    face!("Inter-Light", "Inter", 300, false),
    face!("Inter-Regular", "Inter", 400, false),
    face!("Inter-Medium", "Inter", 500, false),
    face!("Inter-SemiBold", "Inter", 600, false),
    face!("Inter-Bold", "Inter", 700, false),
    face!("JetBrainsMono-Light", "JetBrains Mono", 300, true),
    face!("JetBrainsMono-Regular", "JetBrains Mono", 400, true),
    face!("JetBrainsMono-Medium", "JetBrains Mono", 500, true),
];

/// Upstream fallback bytes are reused from the same crate epaint uses.
pub fn catalogue() -> impl Iterator<Item = FaceRef<'static>> {
    use epaint_default_fonts as f;
    EMBEDDED.iter().copied().chain(
        [
            ("Hack", "Hack", 400, true, f::HACK_REGULAR),
            ("Ubuntu", "Ubuntu", 300, false, f::UBUNTU_LIGHT),
            ("NotoEmoji", "Noto Emoji", 400, false, f::NOTO_EMOJI_REGULAR),
            ("EmojiIcon", "Emoji Icon Font", 400, false, f::EMOJI_ICON),
            ("egui-icons", "egui-icons", 400, false, f::EGUI_ICONS),
        ]
        .into_iter()
        .map(|(name, family, weight, monospace, bytes)| FaceRef {
            name,
            family,
            weight,
            monospace,
            bytes,
            style: Style::Normal,
            stretch: 100,
            collection_index: 0,
            generation: 0,
        }),
    )
}

/// Preserve the shipped midpoint selection (ties take the heavier face).
pub fn inter_face(weight: u16) -> (&'static str, &'static [u8]) {
    let i = match weight {
        0..=349 => 0,
        350..=449 => 1,
        450..=549 => 2,
        550..=649 => 3,
        _ => 4,
    };
    (EMBEDDED[i].name, EMBEDDED[i].bytes)
}
pub fn mono_face(weight: u16) -> (&'static str, &'static [u8]) {
    let i = match weight {
        0..=349 => 5,
        350..=449 => 6,
        _ => 7,
    };
    (EMBEDDED[i].name, EMBEDDED[i].bytes)
}

#[cfg(feature = "cosmic-text")]
pub mod cosmic {
    use cosmic_text::{FontSystem, fontdb};
    /// Build only from the supplied bytes. Annotation passes its saved face;
    /// decoration passes the desktop faces. Neither discovers host fonts.
    pub fn database<'a>(faces: impl IntoIterator<Item = &'a [u8]>) -> fontdb::Database {
        let mut db = fontdb::Database::new();
        for bytes in faces {
            db.load_font_data(bytes.to_vec());
        }
        db
    }
    pub fn build(db: fontdb::Database) -> FontSystem {
        FontSystem::new_with_locale_and_db("en-US".into(), db)
    }
    pub fn desktop() -> FontSystem {
        let mut db = database(
            EMBEDDED
                .iter()
                .take(5)
                .map(|f| f.bytes)
                .chain(std::iter::once(super::mono_face(400).1)),
        );
        db.set_sans_serif_family("Inter");
        db.set_monospace_family("JetBrains Mono");
        build(db)
    }
    use super::EMBEDDED;
}

pub const FILES: &[&str] = &[
    "LiberationSans-Regular.ttf",
    "LiberationSans-Bold.ttf",
    "NotoSansMono-Regular.ttf",
    "NotoSans-Regular.ttf",
    "NotoSansMono-Medium.ttf",
    "NotoSansMono-Bold.ttf",
];

/// The single optional-family catalogue: family, CSS weight, bundled file.
pub const FACES: &[(&str, u16, &str)] = &[
    ("Liberation Sans", 400, FILES[0]),
    ("Liberation Sans", 700, FILES[1]),
    ("Noto Sans Mono", 400, FILES[2]),
    ("Noto Sans Mono", 500, FILES[4]),
    ("Noto Sans Mono", 700, FILES[5]),
    ("Noto Sans", 400, FILES[3]),
];

/// CSS Fonts 4 §5.2 static weight search, including fractional requests.
/// https://www.w3.org/TR/css-fonts-4/#font-style-matching
pub fn match_weight(request: f32, weights: impl Iterator<Item = u16>) -> Option<u16> {
    let priority = |weight: u16| {
        let w = f32::from(weight);
        if (400.0..=500.0).contains(&request) {
            if w >= request && w <= 500.0 {
                (0, w)
            } else if w < request {
                (1, -w)
            } else {
                (2, w)
            }
        } else if request < 400.0 {
            if w <= request { (0, -w) } else { (1, w) }
        } else if w >= request {
            (0, w)
        } else {
            (1, -w)
        }
    };
    weights.min_by(|a, b| {
        let a = priority(*a);
        let b = priority(*b);
        a.0.cmp(&b.0).then_with(|| a.1.total_cmp(&b.1))
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_embedded_file_has_one_catalogue_entry_and_byte_source() {
        let faces: Vec<_> = super::catalogue().collect();
        let mut names = std::collections::BTreeSet::new();
        let mut sources = std::collections::BTreeSet::new();
        for f in faces {
            assert!(names.insert(f.name));
            assert!(sources.insert((f.bytes.as_ptr() as usize, f.bytes.len())));
        }
        assert!(std::ptr::eq(
            super::inter_face(400).1,
            super::EMBEDDED[1].bytes
        ));
    }
}
