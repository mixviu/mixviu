// SPDX-License-Identifier: MIT OR Apache-2.0

use super::shaping;
use resvg::usvg::{self, roxmltree};
use std::{
    collections::{BTreeSet, HashSet},
    fs::File,
    io::{self, Read, Seek},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::OpenOptionsExt,
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub const MAX_FONT_FILES: usize = 8;
const MAX_FONT_BYTES: u64 = 32 * 1024 * 1024;
const MAX_GLYPHS: usize = 4096;
// MAX_GLYPHS caps the document totals: input characters across all text
// (check before shaping) and shaped glyphs across all text elements (after).
// The memory bound below is pessimistic: it budgets every node at the full
// input cap. av does not set max_len; rustybuzz derives it per run from the
// input length (64 × input, floor 16,384). Seven nodes × max(64 × 4,096,
// 16,384) gives 1,835,008 glyph slots. At 20 bytes each for info and position,
// that's 70 MiB of transient native buffer contents (10 MiB per full run),
// before Vec spare capacity and usvg's separate layout allocations.
//
// rustybuzz 0.20.1 sets max_len in src/hb/buffer.rs:380–381,1297–1304.
// ensure checks both vectors before resizing (1199–1211). It covers
// replace_glyphs, output_glyph, output_info and copy_glyph via make_room_for
// (706–820,1215–1229), plus input addition (539–553), shifting (1232–1249)
// and move_to (1145–1191). Arabic stch checks before copying
// (src/hb/ot_shaper_arabic.rs:449–470,585–595), and both morx insertion
// branches use checked buffer methods (src/hb/aat_layout_morx_table.rs:659–735).
// max_ops = max(1,024 × input, 16,384) limits nested lookups. The OpenType
// top-level loop does not charge it (src/hb/ot_layout.rs:240–327).
// The public GlyphBuffer API does not signal a length refusal. Partial output
// is accepted within the final glyph budget. The optional wasm-shaper skips
// max_len (src/hb/shape_wasm.rs:477–513) and is disabled by the foreign gate.
const MAX_TEXT_NODES: usize = 7;
const MAX_FONT_FACES: u32 = 256;
#[derive(Clone)]
pub struct Fonts {
    db: Arc<fontdb::Database>,
    // fontdb reopens font sources as it shapes and outlines text.
    _files: Arc<Vec<File>>,
}

impl Fonts {
    pub fn load(paths: &[PathBuf]) -> Result<Self, String> {
        Self::load_with(paths, |path| {
            File::options()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)
                .map_err(|e| e.to_string())
        })
    }

    /// Use a caller's file opener when font paths need additional confinement.
    pub fn load_with(
        paths: &[PathBuf],
        mut open: impl FnMut(&Path) -> Result<File, String>,
    ) -> Result<Self, String> {
        if paths.is_empty() || paths.len() > MAX_FONT_FILES {
            return Err(format!("SVG expects 1 to {MAX_FONT_FILES} font files"));
        }
        let mut db = fontdb::Database::new();
        let mut files = Vec::new();
        for path in paths {
            let name = path.to_string_lossy();
            let error = |reason: &str| format!("SVG font {}: {reason}", path.display());
            if name.split_once(':').is_some_and(|(scheme, rest)| {
                scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                    && scheme
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
                    && (rest.starts_with("//")
                        || ["data", "http", "https", "file"]
                            .iter()
                            .any(|known| scheme.eq_ignore_ascii_case(known)))
            }) {
                return Err(error("expected a local file path"));
            }
            let file = open(path).map_err(|e| error(&e))?;
            let meta = file.metadata().map_err(|e| error(&e.to_string()))?;
            if !meta.is_file() {
                return Err(error("expected a regular file"));
            }
            if meta.len() > MAX_FONT_BYTES {
                return Err(error("file exceeds 32 MiB limit"));
            }
            // Keep fontdb's later reads on the same bounded, immutable bytes.
            let (mut file, size) = snapshot_font(file).map_err(|e| error(&e.to_string()))?;
            if size > MAX_FONT_BYTES {
                return Err(error("file exceeds 32 MiB limit"));
            }
            let mut header = [0; 12];
            file.read_exact(&mut header)
                .map_err(|_| error("could not parse font"))?;
            let faces = if header.starts_with(b"ttcf") {
                u32::from_be_bytes(header[8..12].try_into().expect("four bytes"))
            } else {
                1
            };
            if !(1..=MAX_FONT_FACES).contains(&faces) {
                return Err(error("font collection face limit exceeded"));
            }
            let previous = db.len();
            db.load_font_file(format!("/proc/self/fd/{}", file.as_raw_fd()))
                .map_err(|e| error(&e.to_string()))?;
            // fontdb enumerates the declared collection indices and inserts one
            // FaceInfo per accepted face, without enumerating fvar instances.
            let loaded = db.len() - previous;
            if loaded != faces as usize {
                return Err(error(&format!(
                    "could not parse font: expected {faces} face(s), fontdb loaded {loaded}"
                )));
            }
            for face in db.faces().skip(previous) {
                if face.families.is_empty() {
                    return Err(error("font face has no family records"));
                }
                db.with_face_data(face.id, shaping::check_face)
                    .ok_or_else(|| error("could not read font face"))?
                    .map_err(|cause| error(&cause))?;
            }
            files.push(file);
        }
        Ok(Self {
            db: Arc::new(db),
            _files: Arc::new(files),
        })
    }

    pub(crate) fn configure<'a>(
        &self,
        mut options: usvg::Options<'a>,
        error: &'a Mutex<Option<String>>,
    ) -> Result<usvg::Options<'a>, String> {
        let families: BTreeSet<_> = self
            .db
            .faces()
            .flat_map(|face| face.families.iter().map(|(name, _)| name.clone()))
            .collect();
        options.font_family = self
            .db
            .faces()
            .next()
            .and_then(|face| face.families.first())
            .ok_or("SVG font face has no family records")?
            .0
            .clone();
        options.fontdb = self.db.clone();
        options.font_resolver.select_font = Box::new(move |font, db| {
            use fontdb::Family;
            use usvg::{FontFamily, FontStyle};
            let mut unknown = Vec::new();
            let mut requested = Vec::new();
            for family in font.families() {
                requested.push(match family {
                    FontFamily::Named(name) => {
                        // The pinned fontdb compares names exactly at query time.
                        let Some(canonical) = families.get(name).or_else(|| {
                            families
                                .iter()
                                .find(|loaded| loaded.eq_ignore_ascii_case(name))
                        }) else {
                            unknown.push(name.as_str());
                            continue;
                        };
                        Family::Name(canonical)
                    }
                    FontFamily::Serif => Family::Serif,
                    FontFamily::SansSerif => Family::SansSerif,
                    FontFamily::Cursive => Family::Cursive,
                    FontFamily::Fantasy => Family::Fantasy,
                    FontFamily::Monospace => Family::Monospace,
                });
            }
            let id = if unknown.is_empty() {
                requested.push(Family::Serif);
                db.query(&fontdb::Query {
                    families: &requested,
                    weight: fontdb::Weight(font.weight()),
                    stretch: font.stretch().into(),
                    style: match font.style() {
                        FontStyle::Normal => fontdb::Style::Normal,
                        FontStyle::Italic => fontdb::Style::Italic,
                        FontStyle::Oblique => fontdb::Style::Oblique,
                    },
                })
            } else {
                None
            };
            if id.is_none() {
                let suggestion = unknown.iter().find_map(|name| {
                    families.iter().find(|loaded| {
                        loaded
                            .get(..name.len())
                            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(name))
                    })
                });
                let names = if unknown.is_empty() {
                    font.families()
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    unknown.join(", ")
                };
                let loaded = families
                    .iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                if let Ok(mut slot) = error.lock() {
                    slot.get_or_insert_with(|| {
                        let mut message = format!(
                            "SVG font family {names} is unavailable. Loaded families: {loaded}"
                        );
                        if let Some(family) = suggestion {
                            message.push_str(&format!(". Use font-family: {family:?}."));
                        }
                        message
                    });
                }
            }
            id
        });
        Ok(options)
    }

    pub(crate) fn validate(&self, doc: &roxmltree::Document<'_>) -> Result<(), String> {
        validate(doc)
    }
}

fn snapshot_font(file: File) -> io::Result<(File, u64)> {
    // SAFETY: the name is a NUL-terminated static C string.
    let fd = unsafe {
        libc::memfd_create(
            c"svg-font".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: memfd_create returned a new owned descriptor.
    let mut snapshot = unsafe { File::from_raw_fd(fd) };
    let size = io::copy(&mut file.take(MAX_FONT_BYTES + 1), &mut snapshot)?;
    let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
    // SAFETY: fd is the live memfd and F_ADD_SEALS takes an integer mask.
    if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 {
        return Err(io::Error::last_os_error());
    }
    snapshot.rewind()?;
    Ok((snapshot, size))
}

fn validate(doc: &roxmltree::Document<'_>) -> Result<(), String> {
    let mut nodes = 0;
    let mut chars = 0;
    for node in doc.descendants() {
        if node.is_element() {
            match node.tag_name().name() {
                "text" | "tspan" | "textPath" => nodes += 1,
                "font" | "font-face" | "font-face-src" | "font-face-uri" | "font-face-format"
                | "font-face-name" => {
                    return Err(
                        "SVG embedded fonts are refused. Supply explicit font files.".into(),
                    );
                }
                _ => {}
            }
        } else if let Some(source) = node.text() {
            if node.is_text()
                && node.parent().is_some_and(|p| p.has_tag_name("style"))
                && source.to_ascii_lowercase().contains("@font-face")
            {
                return Err("SVG @font-face is refused. Supply explicit font files.".into());
            }
            if node.is_text() && node.ancestors().any(|n| n.has_tag_name("text")) {
                chars += source.chars().count();
            }
        }
        if nodes > MAX_TEXT_NODES {
            return Err(format!(
                "SVG text node limit exceeded (maximum {MAX_TEXT_NODES})"
            ));
        }
        // Bound input to the shaper before checking its actual glyph output.
        if chars > MAX_GLYPHS {
            return Err("SVG glyph limit exceeded (text input)".into());
        }
    }
    Ok(())
}

pub(crate) fn check_glyphs(root: &usvg::Group) -> Result<(), String> {
    fn count(
        group: &usvg::Group,
        seen: &mut HashSet<*const usvg::Group>,
        glyphs: &mut usize,
    ) -> Result<(), String> {
        if !seen.insert(std::ptr::from_ref(group)) {
            return Ok(());
        }
        for node in group.children() {
            if let usvg::Node::Group(child) = node {
                count(child, seen, glyphs)?;
            }
            if let usvg::Node::Text(text) = node {
                *glyphs += text
                    .layouted()
                    .iter()
                    .map(|span| span.positioned_glyphs.len())
                    .sum::<usize>();
                if *glyphs > MAX_GLYPHS {
                    return Err("SVG glyph limit exceeded (shaped text)".into());
                }
            }
            let mut result = Ok(());
            node.subroots(|child| {
                if result.is_ok() {
                    result = count(child, seen, glyphs);
                }
            });
            result?;
        }
        Ok(())
    }
    count(root, &mut HashSet::new(), &mut 0)
}
