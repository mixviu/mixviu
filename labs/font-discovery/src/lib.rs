// SPDX-License-Identifier: MIT OR Apache-2.0
//! Disposable font discovery specimen. Never merge this branch.
//! All filesystem work is performed by the catalogue worker. Consumers swap
//! whole generations; no bytes, fontdb queries or file reads cross the Bus.
use egui::epaint::text::{FallbackRequest, FontProvider};
use egui::{FontData, FontFamily, FontInsert};
use fontdb::{Database, Family, Query, Source, Weight};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};
use unicode_script::{Script, UnicodeScript};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Ui,
    Mono,
    Title,
}

/// One immutable policy instance per UI language/role. Rebuild on changes.
#[derive(Clone)]
pub struct Policy {
    pub role: Role,
    pub language: String,
    pub primary: String,
    pub mono: String,
    pub eager: bool,
}
impl Policy {
    pub fn families(&self, script: Script) -> &'static [&'static str] {
        match script {
            Script::Han
            | Script::Hiragana
            | Script::Katakana
            | Script::Hangul
            | Script::Bopomofo => {
                let lang = self.language.replace('_', "-").to_ascii_lowercase();
                if lang == "ja" || lang.starts_with("ja-") {
                    &["Noto Sans CJK JP"]
                } else if lang == "ko" || lang.starts_with("ko-") {
                    &["Noto Sans CJK KR"]
                } else if lang.split('-').any(|s| s == "hant") {
                    &["Noto Sans CJK TC"]
                } else if lang.split('-').any(|s| s == "hans") {
                    &["Noto Sans CJK SC"]
                } else if lang == "zh-hk" || lang == "zh-mo" {
                    &["Noto Sans CJK HK", "Noto Sans CJK TC"]
                } else if lang == "zh-tw" {
                    &["Noto Sans CJK TC"]
                } else {
                    &["Noto Sans CJK SC"]
                }
            }
            Script::Devanagari => &["Noto Sans Devanagari"],
            Script::Thai => &["Noto Sans Thai"],
            Script::Arabic => &["Noto Sans Arabic"],
            _ if self.role == Role::Mono => &["Noto Sans Mono", "Noto Color Emoji"],
            _ => &["Noto Sans", "Noto Color Emoji"],
        }
    }
}
impl cosmic_text::Fallback for Policy {
    fn common_fallback(&self) -> &[&'static str] {
        self.families(Script::Common)
    }
    fn forbidden_fallback(&self) -> &[&'static str] {
        &[]
    }
    fn script_fallback(&self, script: Script, _locale: &str) -> &[&'static str] {
        self.families(script)
    }
}

/// Experimental admission limits, not measured production budgets.
#[derive(Clone, Copy)]
pub struct Caps {
    pub faces: usize,
    pub file_bytes: usize,
}
impl Default for Caps {
    fn default() -> Self {
        Self {
            faces: 12,
            file_bytes: 128 * 1024 * 1024,
        }
    }
}
pub struct LoadedFace {
    pub family: String,
    pub data: FontData,
}
pub struct Catalogue {
    pub generation: u64,
    pub scan: Duration,
    pub prepare: Duration,
    pub names: Vec<String>,
    pub faces: Vec<LoadedFace>,
    pub file_bytes: usize,
    pub refused: Vec<String>,
    pub policy: Policy,
}
/// Highest precedence first: explicit user dir, XDG user, legacy user,
/// XDG data dirs, local system, system. Within a dir the path sorts first.
pub fn directories(user: Option<PathBuf>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = user.into_iter().collect();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")))
    {
        dirs.push(xdg.join("fonts"));
    }
    if let Some(home) = home {
        dirs.push(home.join(".fonts"));
    }
    for dir in std::env::split_paths(
        &std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into()),
    ) {
        dirs.push(dir.join("fonts"));
    }
    dirs.extend([
        PathBuf::from("/usr/local/share/fonts"),
        PathBuf::from("/usr/share/fonts"),
    ]);
    let mut seen = BTreeSet::new();
    dirs.retain(|d| seen.insert(d.clone()));
    dirs
}
fn files(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        // Do not follow directory symlinks (cycles/escaping the declared tree).
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            ["ttf", "otf", "ttc", "otc"]
                .iter()
                .any(|x| e.eq_ignore_ascii_case(x))
        }) {
            out.push(p);
        }
    }
}
/// Returns immediately. Poll try_recv between frames; never join on render.
pub fn discover(
    generation: u64,
    dirs: Vec<PathBuf>,
    mut policy: Policy,
    caps: Caps,
) -> mpsc::Receiver<Catalogue> {
    policy.language = policy.language.replace('_', "-").to_ascii_lowercase();
    let parts: Vec<_> = policy.language.split('-').collect();
    if !policy.language.is_empty()
        && !(parts[0].len() >= 2
            && parts[0].len() <= 8
            && parts[0].bytes().all(|c| c.is_ascii_alphabetic())
            && parts.iter().skip(1).all(|p| {
                !p.is_empty() && p.len() <= 8 && p.bytes().all(|c| c.is_ascii_alphanumeric())
            }))
    {
        eprintln!(
            "font lab: invalid text language {:?}; using SC fallback",
            policy.language
        );
        policy.language.clear();
    }
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .name("font-catalogue".into())
        .spawn(move || {
            let start = Instant::now();
            let mut db = Database::new();
            let mut seen_paths = BTreeSet::new();
            for dir in dirs {
                let mut paths = Vec::new();
                files(&dir, &mut paths);
                paths.sort();
                for path in paths {
                    if seen_paths.insert(path.clone()) {
                        let _ = db.load_font_file(path);
                    }
                }
            }
            let scan = start.elapsed();
            let mut names = BTreeSet::new();
            // fontdb insertion order is directory/path precedence. Keep every
            // collection index; duplicate family/style/weight keeps first face.
            let mut chosen = BTreeMap::new();
            for face in db.faces() {
                for (name, _) in &face.families {
                    names.insert(name.clone());
                    chosen
                        .entry((
                            name.clone(),
                            face.weight.0,
                            format!("{:?}", face.style),
                            face.stretch.to_number(),
                        ))
                        .or_insert(face.id);
                }
            }
            let mut desired = vec![policy.primary.clone(), policy.mono.clone()];
            for script in [
                Script::Han,
                Script::Devanagari,
                Script::Thai,
                Script::Arabic,
                Script::Common,
            ] {
                desired.extend(policy.families(script).iter().map(|s| s.to_string()));
            }
            let mut faces = Vec::new();
            let mut blobs: BTreeMap<PathBuf, Arc<memmap2::Mmap>> = BTreeMap::new();
            let mut used = BTreeSet::new();
            let mut refused = Vec::new();
            let mut file_bytes = 0;
            for family in desired {
                let mut subset = Database::new();
                for ((name, _, _, _), id) in &chosen {
                    if *name == family {
                        subset.push_face_info(db.face(*id).unwrap().clone());
                    }
                }
                let Some(id) = subset.query(&Query {
                    families: &[Family::Name(&family)],
                    weight: Weight(400),
                    ..Default::default()
                }) else {
                    refused.push(family);
                    continue;
                };
                let info = subset.face(id).unwrap();
                let Source::File(path) = &info.source else {
                    refused.push(family);
                    continue;
                };
                if !used.insert((path.clone(), info.index)) {
                    continue;
                }
                if faces.len() >= caps.faces {
                    refused.push(family);
                    continue;
                }
                let blob = if let Some(blob) = blobs.get(path) {
                    blob.clone()
                } else {
                    let len = std::fs::metadata(path)
                        .map(|m| m.len() as usize)
                        .unwrap_or(usize::MAX);
                    if len > caps.file_bytes.saturating_sub(file_bytes) {
                        refused.push(family);
                        continue;
                    }
                    let Ok(file) = std::fs::File::open(path) else {
                        refused.push(family);
                        continue;
                    };
                    // Lab fixtures must remain unchanged while this generation lives.
                    // Read-only file mappings are shared between processes.
                    let Ok(bytes) = (unsafe { memmap2::MmapOptions::new().map(&file) }) else {
                        refused.push(family);
                        continue;
                    };
                    if bytes.len() > caps.file_bytes.saturating_sub(file_bytes) {
                        refused.push(family);
                        continue;
                    }
                    file_bytes += bytes.len();
                    let blob = Arc::new(bytes);
                    blobs.insert(path.clone(), blob.clone());
                    blob
                };
                faces.push(LoadedFace {
                    family,
                    data: FontData::from_blob(blob, info.index),
                });
            }
            let _ = tx.send(Catalogue {
                generation,
                scan,
                prepare: start.elapsed(),
                names: names.into_iter().collect(),
                faces,
                file_bytes,
                refused,
                policy,
            });
        })
        .expect("font worker");
    rx
}

/// Coverage is only an admission probe; it is NOT a shaping correctness test.
fn covers(data: &FontData, cluster: &str) -> bool {
    let Ok(face) = ttf_parser::Face::parse(data.bytes(), data.index) else {
        return false;
    };
    cluster
        .chars()
        .next()
        .is_some_and(|c| face.glyph_index(c).is_some())
}
pub struct Provider(pub Arc<Catalogue>);
impl FontProvider for Provider {
    fn fonts_for_family(&self, family: &FontFamily) -> Vec<FontInsert> {
        let primary = if *family == FontFamily::Monospace {
            &self.0.policy.mono
        } else {
            &self.0.policy.primary
        };
        let mut chain = vec![primary.as_str()];
        if self.0.policy.eager {
            if let Some(han) = self.0.han() {
                chain.push(&han.family);
            }
        }
        chain
            .into_iter()
            .filter_map(|name| self.0.faces.iter().find(|f| f.family == name))
            .map(|f| {
                FontInsert::new(
                    &format!("lab:{}:{}", self.0.generation, f.family),
                    f.data.clone(),
                    vec![],
                )
            })
            .collect()
    }
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let mut script = request
            .cluster
            .chars()
            .map(|c| c.script())
            .find(|s| !matches!(s, Script::Common | Script::Inherited))
            .unwrap_or(Script::Common);
        if request.cluster.chars().next().is_some_and(
            |c| matches!(c as u32, 0x3000..=0x303f | 0xff01..=0xff60 | 0xffe0..=0xffe6),
        ) {
            script = Script::Han;
        }
        for family in self.0.policy.families(script) {
            if let Some(face) = self
                .0
                .faces
                .iter()
                .find(|f| f.family == *family && covers(&f.data, request.cluster))
            {
                // A single locale Han face per generation: HK may fall back to TC,
                // but never admit both, even if a later request misses HK.
                if covers(&face.data, "一") && self.0.han().is_some_and(|h| h.family != face.family)
                {
                    continue;
                }
                return Some(FontInsert::new(
                    &format!("lab:{}:{}", self.0.generation, face.family),
                    face.data.clone(),
                    vec![],
                ));
            }
        }
        None
    }
}
impl Catalogue {
    pub fn han(&self) -> Option<&LoadedFace> {
        self.policy
            .families(Script::Han)
            .iter()
            .find_map(|name| self.faces.iter().find(|f| f.family == *name))
    }
    /// Restricted DB prevents cosmic's catch-all fallback escaping the face cap.
    /// Construct off the render thread. No call to load_system_fonts().
    pub fn cosmic(&self) -> cosmic_text::FontSystem {
        let mut db = Database::new();
        for face in &self.faces {
            let ids = db.load_font_source(Source::Binary(face.data.font.clone()));
            for id in ids {
                if db.face(id).unwrap().index != face.data.index {
                    db.remove_face(id);
                }
            }
        }
        db.set_sans_serif_family(&self.policy.primary);
        db.set_monospace_family(&self.policy.mono);
        cosmic_text::FontSystem::new_with_locale_and_db_and_fallback(
            self.policy.language.clone(),
            db,
            self.policy.clone(),
        )
    }
}

/// Disposable native wiring, opt-in on the staging desk only. These variables
/// are lab controls, not settings keys or the future policy contract.
pub fn native_catalogue(primary: Option<&str>, mono: Option<&str>) -> Option<Arc<Catalogue>> {
    if std::env::var("FONT_LAB_NATIVE").as_deref() != Ok("1") {
        return None;
    }
    let policy = Policy {
        role: Role::Ui,
        language: std::env::var("FONT_LAB_LANGUAGE").unwrap_or("ja".into()),
        primary: primary
            .map(str::to_owned)
            .or_else(|| std::env::var("FONT_LAB_PRIMARY").ok())
            .unwrap_or("Noto Sans".into()),
        mono: mono
            .map(str::to_owned)
            .or_else(|| std::env::var("FONT_LAB_MONO").ok())
            .unwrap_or("Noto Sans Mono".into()),
        eager: std::env::var("FONT_LAB_CHAIN").as_deref() != Ok("lazy"),
    };
    Some(Arc::new(
        discover(1, directories(None), policy, Caps::default())
            .recv()
            .expect("lab native catalogue worker"),
    ))
}
pub fn native_install(ctx: &egui::Context, primary: Option<&str>, mono: Option<&str>) -> bool {
    if std::env::var("FONT_LAB_NATIVE").as_deref() != Ok("1") {
        return false;
    }
    let key = egui::Id::new("font-lab-native-choice");
    let stats_key = egui::Id::new("font-lab-native-stats");
    if !ctx.data(|d| d.get_temp::<bool>(stats_key)).unwrap_or(false) {
        ctx.on_end_pass("font-lab-native-stats", Arc::new(move |ui| {
            let ctx = ui.ctx();
            let size = ctx.fonts(|f| f.font_image_size());
            let textures = ctx.tex_manager().read().allocated().len();
            let memory: Vec<_> = ["/proc/self/status", "/proc/self/smaps_rollup"].iter().flat_map(|path| {
                std::fs::read_to_string(path).unwrap_or_default().lines().filter(|l| ["VmRSS:", "VmHWM:", "Pss:"].iter().any(|p| l.starts_with(p))).map(str::to_owned).collect::<Vec<_>>()
            }).collect();
            eprintln!("FONT_LAB_FRAME choice={:?} textures={textures} atlas_bytes={} memory={memory:?}", ctx.data(|d| d.get_temp::<(String,String)>(key)), size[0]*size[1]*4);
        }));
        ctx.data_mut(|d| d.insert_temp(stats_key, true));
    }
    let choice = (
        primary.unwrap_or("").to_owned(),
        mono.unwrap_or("").to_owned(),
    );
    if ctx.data(|d| d.get_temp::<(String, String)>(key)) == Some(choice.clone()) {
        return true;
    }
    let cat = native_catalogue(primary, mono).unwrap();
    let mut definitions = egui::FontDefinitions::empty();
    for name in ["medium", "heading", "viu-medium", "viu-heading"] {
        definitions
            .families
            .insert(FontFamily::Name(name.into()), vec![]);
    }
    ctx.set_fonts(definitions);
    ctx.set_font_providers(vec![Arc::new(Provider(cat))]);
    ctx.data_mut(|d| d.insert_temp(key, choice));
    true
}
