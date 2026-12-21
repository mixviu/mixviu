// SPDX-License-Identifier: MIT OR Apache-2.0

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
const MAX_TEXT_NODES: usize = 256;
const MAX_GLYPHS: usize = 4096;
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
            if name.split_once(':').is_some_and(|(scheme, _)| {
                scheme.starts_with(|c: char| c.is_ascii_alphabetic())
                    && scheme
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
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
            if db.len() - previous != faces as usize {
                return Err(error("could not parse font"));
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
    ) -> usvg::Options<'a> {
        let families: BTreeSet<_> = self
            .db
            .faces()
            .flat_map(|face| face.families.iter().map(|(name, _)| name.clone()))
            .collect();
        let first_face = self.db.faces().next().expect("loaded font face");
        options.font_family = first_face.families[0].0.clone();
        options.fontdb = self.db.clone();
        let select = usvg::FontResolver::default_font_selector();
        options.font_resolver.select_font = Box::new(move |font, db| {
            let unknown: Vec<_> = font
                .families()
                .iter()
                .filter_map(|family| match family {
                    usvg::FontFamily::Named(name) if !families.contains(name) => {
                        Some(name.as_str())
                    }
                    _ => None,
                })
                .collect();
            let id = if unknown.is_empty() {
                select(font, db)
            } else {
                None
            };
            if id.is_none() {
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
                        format!("SVG font family {names} is unavailable. Loaded families: {loaded}")
                    });
                }
            }
            id
        });
        options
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

pub(crate) fn validate(doc: &roxmltree::Document<'_>) -> Result<(), String> {
    let mut nodes = 0;
    let mut chars = 0;
    for node in doc.descendants() {
        if node.is_element() {
            match node.tag_name().name() {
                "text" | "tspan" | "textPath" => nodes += 1,
                "font" | "font-face" | "font-face-src" | "font-face-uri" => {
                    return Err("SVG embedded fonts are refused. Supply --font files.".into());
                }
                _ => {}
            }
        } else if let Some(source) = node.text() {
            if node.is_text()
                && node.parent().is_some_and(|p| p.has_tag_name("style"))
                && source.to_ascii_lowercase().contains("@font-face")
            {
                return Err("SVG @font-face is refused. Supply --font files.".into());
            }
            if node.is_text() && node.ancestors().any(|n| n.has_tag_name("text")) {
                chars += source.chars().count();
            }
        }
        if nodes > MAX_TEXT_NODES {
            return Err("SVG text node limit exceeded".into());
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
