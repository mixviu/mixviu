// SPDX-License-Identifier: MIT OR Apache-2.0
//! Opt-in Linux catalogue. All directory traversal, parsing and byte admission
//! happens on one worker. Poll between frames; never wait for discovery.
//!
//! No files are mapped, including system fonts, until package replacement has
//! been proved safe on the staging desk. Explicit reads also avoid fontdb feature
//! unification enabling mmap behind this module's back.
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
};

pub use fontdb::{Stretch, Style, Weight};

/// A role's actual CSS attributes; callers retain their role ordering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Role {
    pub family: Option<String>,
    pub weight: Weight,
    pub style: Style,
    pub stretch: Stretch,
    pub monospace: bool,
}

#[derive(Clone, Debug)]
pub struct InstalledFace {
    pub path: PathBuf,
    pub collection_index: u32,
    pub bytes: Arc<Vec<u8>>,
}

#[derive(Clone, Debug)]
pub enum Primary {
    Embedded(crate::FaceRef<'static>),
    Installed(InstalledFace),
}

/// An immutable generation, ready to apply as one operation between frames.
/// Each primary precedes the consumer's unchanged gold embedded fallback chain.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub generation: u64,
    pub families: Vec<String>,
    pub primaries: Vec<Primary>,
}

struct Request {
    generation: u64,
    roles: Vec<Role>,
    refresh: bool,
}

/// One instance per process. Constructing or setting only embedded roles does
/// not start a worker, scan directories or read files.
#[derive(Default)]
pub struct Discovery {
    roles: Vec<Role>,
    generation: u64,
    snapshot: Arc<Snapshot>,
    worker: Option<(mpsc::Sender<Request>, mpsc::Receiver<Snapshot>)>,
}

impl Discovery {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_roles(&mut self, roles: Vec<Role>) {
        if self.roles == roles {
            return;
        }
        self.roles = roles;
        self.request(false, false);
    }

    /// prefs requests the same cached catalogue used by the resolver.
    pub fn request_families(&mut self) {
        if self.worker.is_none() {
            self.request(true, false);
        }
    }

    /// Explicit refresh after package changes. No file watcher or disk index.
    pub fn refresh(&mut self) {
        self.request(self.worker.is_some(), true);
    }

    fn request(&mut self, list: bool, refresh: bool) {
        self.generation += 1;
        self.snapshot = Arc::new(Snapshot {
            generation: self.snapshot.generation + 1,
            families: self.snapshot.families.clone(),
            primaries: self.roles.iter().map(embedded).collect(),
        });
        let installed = self
            .roles
            .iter()
            .any(|r| r.family.as_deref().is_some_and(|f| !is_embedded(f)));
        if !list && !installed {
            return;
        }
        if self.worker.is_none() {
            let (tx, rx) = mpsc::channel::<Request>();
            let (done, ready) = mpsc::channel();
            // Detached: dropping Discovery closes the request channel, never joins.
            match std::thread::Builder::new()
                .name("font-catalogue".into())
                .spawn(move || {
                    let mut db = None;
                    while let Ok(mut request) = rx.recv() {
                        // Coalesce family changes without losing a requested refresh.
                        while let Ok(next) = rx.try_recv() {
                            let refresh = request.refresh || next.refresh;
                            request = next;
                            request.refresh = refresh;
                        }
                        if db.is_none() || request.refresh {
                            db = Some(scan(&directories()));
                        }
                        let result = resolve(db.as_ref().unwrap(), &request, |message| {
                            log::warn!("{message}");
                        });
                        if done.send(result).is_err() {
                            break;
                        }
                    }
                }) {
                Ok(_) => self.worker = Some((tx, ready)),
                Err(error) => {
                    log::error!("font catalogue worker: {error}");
                    return;
                }
            }
        }
        let _ = self.worker.as_ref().unwrap().0.send(Request {
            generation: self.generation,
            roles: self.roles.clone(),
            refresh,
        });
    }

    /// Non-blocking; stale results can never overwrite newer family settings.
    pub fn poll(&mut self) -> Arc<Snapshot> {
        if let Some((_, ready)) = &self.worker {
            while let Ok(mut snapshot) = ready.try_recv() {
                if snapshot.generation == self.generation {
                    snapshot.generation = self.snapshot.generation + 1;
                    self.snapshot = Arc::new(snapshot);
                }
            }
        }
        self.snapshot.clone()
    }
}

fn is_embedded(family: &str) -> bool {
    crate::catalogue().any(|f| f.family.eq_ignore_ascii_case(family))
}

fn embedded(role: &Role) -> Primary {
    let family = role.family.as_deref().filter(|f| is_embedded(f));
    if family.is_none() {
        // Preserve gold's midpoint rounding for default and unknown families.
        let (name, _) = if role.monospace {
            crate::mono_face(role.weight.0)
        } else {
            crate::inter_face(role.weight.0)
        };
        return Primary::Embedded(crate::catalogue().find(|f| f.name == name).unwrap());
    }
    let candidates: Vec<_> = crate::catalogue()
        .filter(|f| {
            family.map_or_else(
                || {
                    f.family
                        == if role.monospace {
                            "JetBrains Mono"
                        } else {
                            "Inter"
                        }
                },
                |family| f.family.eq_ignore_ascii_case(family),
            )
        })
        .collect();
    let weight = crate::match_weight(
        f32::from(role.weight.0),
        candidates.iter().map(|f| f.weight),
    )
    .unwrap();
    Primary::Embedded(*candidates.iter().find(|f| f.weight == weight).unwrap())
}

/// Fixed precedence: user XDG fonts, legacy user fonts, local system, system.
/// Within each root files are ordered lexically, then by collection index.
/// Exact duplicate family/style/weight/stretch entries keep the first.
fn directories() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(data) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home.as_ref().map(|p| p.join(".local/share")))
    {
        roots.push(data.join("fonts"));
    }
    if let Some(home) = home {
        roots.push(home.join(".fonts"));
    }
    roots.extend([
        PathBuf::from("/usr/local/share/fonts"),
        PathBuf::from("/usr/share/fonts"),
    ]);
    roots
}

/// Largest font file the scan or admission will read. Real fonts, even large
/// CJK collections, sit well under this; anything bigger is skipped.
const MAX_FONT_BYTES: u64 = 256 << 20;

/// Reads a font only if `path` (after symlinks) is a regular file within
/// `MAX_FONT_BYTES`, so a link to a FIFO or device never blocks the worker
/// and a huge file is never read whole. The read is capped as well, in case
/// the file grows between the check and the read.
fn read_font(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FONT_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path)
        .ok()?
        .take(MAX_FONT_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_FONT_BYTES).then_some(bytes)
}

fn files(root: &Path, result: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        // Do not follow directory symlinks (cycles or escapes).
        if kind.is_dir() {
            files(&entry.path(), result);
        } else if kind.is_file() || kind.is_symlink() {
            let path = entry.path();
            // A symlink counts only when its target is a regular file.
            if kind.is_symlink() && !std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
                continue;
            }
            if path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                ["ttf", "otf", "ttc", "otc"]
                    .iter()
                    .any(|x| e.eq_ignore_ascii_case(x))
            }) {
                result.push(path);
            }
        }
    }
}

fn scan(roots: &[PathBuf]) -> fontdb::Database {
    #[cfg(test)]
    if roots == directories() {
        assert_eq!(
            std::thread::current().name(),
            Some("font-catalogue"),
            "system discovery must never run on the calling thread"
        );
    }
    let mut db = fontdb::Database::new();
    let mut seen = BTreeSet::new();
    for root in roots {
        let mut paths = Vec::new();
        files(root, &mut paths);
        paths.sort();
        for path in paths {
            let Some(bytes) = read_font(&path) else {
                continue;
            };
            let mut parsed = fontdb::Database::new();
            parsed.load_font_data(bytes);
            for face in parsed.faces() {
                let mut face = face.clone();
                face.families.retain(|(family, _)| {
                    seen.insert((
                        family.to_lowercase(),
                        face.weight.0,
                        face.style as u8,
                        face.stretch as u16,
                    ))
                });
                if !face.families.is_empty() {
                    face.source = fontdb::Source::File(path.clone());
                    db.push_face_info(face);
                }
            }
        }
    }
    db
}

fn resolve(db: &fontdb::Database, request: &Request, mut log: impl FnMut(String)) -> Snapshot {
    let families = db
        .faces()
        .flat_map(|f| f.families.iter().map(|(n, _)| n.clone()))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut bytes = BTreeMap::<PathBuf, Arc<Vec<u8>>>::new();
    let mut missing = false;
    let primaries = request
        .roles
        .iter()
        .map(|role| {
            let Some(_) = role.family.as_deref().filter(|f| !is_embedded(f)) else {
                return embedded(role);
            };
            if let Some(face) = matching_face(db, role)
                && let fontdb::Source::File(path) = &face.source
            {
                let data = bytes.get(path).cloned().or_else(|| {
                    let data = Arc::new(read_font(path)?);
                    bytes.insert(path.clone(), data.clone());
                    Some(data)
                });
                if let Some(data) = data {
                    // Reparse admission: a package may have replaced the file
                    // since discovery. Never return an index into different bytes.
                    let mut current = fontdb::Database::new();
                    current.load_font_source(fontdb::Source::Binary(data.clone()));
                    if let Some(admitted) = matching_face(&current, role) {
                        return Primary::Installed(InstalledFace {
                            path: path.clone(),
                            collection_index: admitted.index,
                            bytes: data,
                        });
                    }
                }
            }
            missing = true;
            embedded(role)
        })
        .collect();
    if missing {
        log(format!(
            "font generation {}: installed family unavailable; using embedded design face",
            request.generation
        ));
    }
    Snapshot {
        generation: request.generation,
        families,
        primaries,
    }
}

fn matching_face<'a>(db: &'a fontdb::Database, role: &Role) -> Option<&'a fontdb::FaceInfo> {
    // fontdb's attribute matcher uses exact family spelling. CSS family names
    // are caseless; recover the catalogue spelling before delegating attributes.
    let wanted = role.family.as_deref()?.to_lowercase();
    let name = db
        .faces()
        .flat_map(|f| &f.families)
        .find(|(name, _)| name.to_lowercase() == wanted)?
        .0
        .as_str();
    db.query(&fontdb::Query {
        families: &[fontdb::Family::Name(name)],
        weight: role.weight,
        style: role.style,
        stretch: role.stretch,
    })
    .and_then(|id| db.face(id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(family: Option<&str>) -> Role {
        Role {
            family: family.map(str::to_owned),
            weight: Weight(400),
            style: Style::Normal,
            stretch: Stretch::Normal,
            monospace: false,
        }
    }

    #[test]
    fn picker_scans_on_worker_and_publishes_a_new_generation() {
        let mut discovery = Discovery::new();
        let pending = discovery.poll().generation + 1;
        discovery.request_families();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while discovery.poll().generation == pending {
            assert!(
                std::time::Instant::now() < deadline,
                "worker did not publish"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        let ready = discovery.poll().generation;
        discovery.request_families();
        assert_eq!(discovery.poll().generation, ready);
    }

    #[test]
    fn unset_and_embedded_do_not_start_discovery() {
        let mut discovery = Discovery::new();
        discovery.set_roles(vec![
            role(None),
            Role {
                monospace: true,
                ..role(None)
            },
        ]);
        assert!(discovery.worker.is_none());
        assert!(discovery.poll().families.is_empty());
        discovery.set_roles(vec![role(Some("Inter"))]);
        assert!(discovery.worker.is_none());
        assert!(matches!(
            discovery.poll().primaries[0],
            Primary::Embedded(_)
        ));
    }

    #[test]
    fn family_change_bumps_generation_once_and_stale_results_are_ignored() {
        let mut discovery = Discovery::new();
        discovery.set_roles(vec![role(None)]);
        let before = discovery.poll().generation;
        discovery.set_roles(vec![role(Some("Inter"))]);
        assert_eq!(discovery.poll().generation, before + 1);
        discovery.set_roles(vec![role(Some("Inter"))]);
        assert_eq!(discovery.poll().generation, before + 1);
        let (tx, _) = mpsc::channel();
        let (done, rx) = mpsc::channel();
        discovery.worker = Some((tx, rx));
        done.send(Snapshot {
            generation: before,
            ..Snapshot::default()
        })
        .unwrap();
        assert_eq!(discovery.poll().generation, before + 1);
    }

    #[test]
    fn unknown_family_falls_back_with_one_line_per_generation() {
        let request = Request {
            generation: 7,
            roles: vec![
                role(Some("Missing family")),
                role(Some("Other missing family")),
            ],
            refresh: false,
        };
        let mut lines = Vec::new();
        let snapshot = resolve(&fontdb::Database::new(), &request, |line| lines.push(line));
        assert_eq!(lines.len(), 1);
        assert!(
            snapshot
                .primaries
                .iter()
                .all(|p| matches!(p, Primary::Embedded(_)))
        );
        assert!(matches!(snapshot.primaries[0], Primary::Embedded(f) if f.family == "Inter"));
        assert_eq!(request.roles[0].family.as_deref(), Some("Missing family"));
    }

    #[test]
    fn css_weight_style_stretch_and_nearest_weight() {
        let mut db = fontdb::Database::new();
        db.load_font_data(crate::EMBEDDED[1].bytes.to_vec());
        let template = db.faces().next().unwrap().clone();
        let original = template.id;
        db.remove_face(original);
        let mut ids = Vec::new();
        for (weight, style, stretch) in [
            (400, Style::Normal, Stretch::Normal),
            (700, Style::Normal, Stretch::Normal),
            (400, Style::Italic, Stretch::Normal),
            (400, Style::Normal, Stretch::Condensed),
        ] {
            let mut face = template.clone();
            face.weight = Weight(weight);
            face.style = style;
            face.stretch = stretch;
            ids.push(db.push_face_info(face));
        }
        for (weight, style, stretch, expected) in [
            (700, Style::Normal, Stretch::Normal, 1),
            (400, Style::Italic, Stretch::Normal, 2),
            (400, Style::Normal, Stretch::Condensed, 3),
            (600, Style::Normal, Stretch::Normal, 1),
            (300, Style::Normal, Stretch::Normal, 0),
        ] {
            assert_eq!(
                matching_face(
                    &db,
                    &Role {
                        family: Some("inter".into()),
                        weight: Weight(weight),
                        style,
                        stretch,
                        monospace: false,
                    }
                )
                .map(|f| f.id),
                Some(ids[expected])
            );
        }
    }

    #[test]
    fn user_font_admission_survives_removal_and_duplicate_precedence_is_fixed() {
        let root = std::env::temp_dir().join(format!("fonts-test-{}", std::process::id()));
        let user = root.join("user");
        let system = root.join("system");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&system).unwrap();
        for dir in [&user, &system] {
            std::fs::write(dir.join("test.ttf"), crate::EMBEDDED[1].bytes).unwrap();
        }
        let db = scan(&[user.clone(), system]);
        assert_eq!(db.len(), 1);
        assert!(matches!(&db.faces().next().unwrap().source,
            fontdb::Source::File(path) if path == &user.join("test.ttf")));
        let mut data = crate::EMBEDDED[1].bytes.to_vec();
        // Equal-length ASCII/UTF-16 substitutions preserve the name table.
        for (old, new) in [
            (b"Inter".as_slice(), b"TestX".as_slice()),
            (b"\0I\0n\0t\0e\0r".as_slice(), b"\0T\0e\0s\0t\0X".as_slice()),
        ] {
            for offset in 0..=data.len() - old.len() {
                if &data[offset..offset + old.len()] == old {
                    data[offset..offset + old.len()].copy_from_slice(new);
                }
            }
        }
        std::fs::write(user.join("test.ttf"), &data).unwrap();
        let db = scan(&[user]);
        let request = Request {
            generation: 1,
            roles: vec![role(Some("tEsTx"))],
            refresh: false,
        };
        let result = resolve(&db, &request, |_| panic!("unexpected fallback"));
        let Primary::Installed(admitted) = &result.primaries[0] else {
            panic!("not installed")
        };
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(admitted.bytes.as_slice(), data);
        assert_eq!(admitted.collection_index, 0);
        let mut lines = Vec::new();
        let result = resolve(&db, &request, |line| lines.push(line));
        assert!(matches!(result.primaries[0], Primary::Embedded(_)));
        assert_eq!(lines.len(), 1);
    }

    #[test]
    fn scan_keeps_only_symlinks_to_regular_files() {
        use std::os::unix::fs::symlink;
        let root = std::env::temp_dir().join(format!("fonts-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let fonts = root.join("fonts");
        std::fs::create_dir_all(&fonts).unwrap();
        let real = root.join("real.ttf");
        std::fs::write(&real, crate::EMBEDDED[1].bytes).unwrap();
        let socket = root.join("sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        symlink(&real, fonts.join("good.ttf")).unwrap();
        symlink(&socket, fonts.join("socket.ttf")).unwrap();
        symlink(&root, fonts.join("dir.ttf")).unwrap();
        symlink(root.join("missing"), fonts.join("dangling.ttf")).unwrap();
        let mut found = Vec::new();
        files(&fonts, &mut found);
        assert_eq!(found, vec![fonts.join("good.ttf")]);
        assert!(read_font(&socket).is_none());
        assert_eq!(scan(&[fonts]).len(), 1);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn embedded_defaults_do_not_cover_han() {
        for face in crate::catalogue() {
            let parsed = ttf_parser::Face::parse(face.bytes, face.collection_index).unwrap();
            assert!(parsed.glyph_index('\u{4e00}').is_none(), "{}", face.name);
        }
    }
}
