// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Prepare small scene icons before drawing. Rasters are decoded here, before
//! the pass that draws them, so the first frame already has pixels and
//! dimensions; SVGs keep their bytes and are rasterised at the size they are
//! drawn (`crate::view` uploads both as egui textures on its own context).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;
const BRAND: &[u8] = include_bytes!("../../../share/brand/logos/alien-cyclops.svg");

/// A unique id per decoded asset, so a texture cache can tell a re-decoded
/// file from the same one.
fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Decoded RGBA pixels (unmultiplied), shared.
#[derive(Clone, Debug)]
pub(crate) struct Raster {
    pub id: u64,
    pub size: [usize; 2],
    pub rgba: Arc<[u8]>,
}

impl Raster {
    pub fn from_rgba(width: usize, height: usize, rgba: Vec<u8>) -> Self {
        Self {
            id: next_id(),
            size: [width, height],
            rgba: rgba.into(),
        }
    }
}

/// An SVG document, rasterised at draw size. `symbolic` icons take the
/// scene ink; full-colour artwork keeps its colours.
#[derive(Clone, Debug)]
pub(crate) struct Svg {
    pub id: u64,
    pub bytes: Arc<[u8]>,
    pub symbolic: bool,
    /// Only our catalogue takes size-normalised strokes; foreign artwork does not.
    pub catalogue: Option<(viu::icons::Icon, f32)>,
}

impl Svg {
    pub(crate) fn is_brand(&self) -> bool {
        self.bytes.as_ref() == BRAND
    }

    /// The same ring and red eye, with the ring and its edge reversed for
    /// a selected tile whose paired ink is dark.
    pub(crate) fn dark_brand(&self) -> Self {
        static DARK: std::sync::LazyLock<Arc<[u8]>> = std::sync::LazyLock::new(|| {
            std::str::from_utf8(BRAND)
                .expect("embedded brand is UTF-8")
                .replace("#000000", "white")
                .replace("#FFFFFF", "black")
                .into_bytes()
                .into()
        });
        Self {
            bytes: DARK.clone(),
            ..self.clone()
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum Asset {
    Svg(Svg),
    Raster(Raster),
}

/// Rasterise `svg` to `width` x `height` pixels (premultiplied in egui's
/// form). A symbolic icon comes out white with its alpha, to be tinted.
#[cfg(test)]
pub(crate) fn rasterise(svg: &Svg, width: u32, height: u32) -> Option<egui::ColorImage> {
    rasterise_at(svg, width, height, 16.0)
}

/// Use the final layout size, before output scaling, for catalogue strokes.
pub(crate) fn rasterise_at(
    svg: &Svg,
    width: u32,
    height: u32,
    logical_size: f32,
) -> Option<egui::ColorImage> {
    let sized = svg
        .catalogue
        .map(|(icon, stroke)| viu::icons::source_sized(icon, stroke, logical_size));
    let bytes = sized.as_ref().map_or(svg.bytes.as_ref(), |s| s.as_bytes());
    let tree = resvg::usvg::Tree::from_data(bytes, &resvg::usvg::Options::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width.max(1), height.max(1))?;
    let size = tree.size();
    let transform = resvg::tiny_skia::Transform::from_scale(
        width.max(1) as f32 / size.width(),
        height.max(1) as f32 / size.height(),
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let mut rgba = pixmap.take();
    if svg.symbolic {
        for pixel in rgba.as_chunks_mut::<4>().0 {
            // Premultiplied white at the glyph's coverage.
            let a = pixel[3];
            pixel[0] = a;
            pixel[1] = a;
            pixel[2] = a;
        }
    }
    Some(egui::ColorImage::from_rgba_premultiplied(
        [width.max(1) as usize, height.max(1) as usize],
        &rgba,
    ))
}

pub(crate) type ImageKey = (String, String, String);
pub(crate) type Prepared = BTreeMap<ImageKey, Asset>;
type FileStamp = (Option<SystemTime>, u64);
#[derive(PartialEq)]
pub(crate) enum RowStamp {
    File(String, Option<FileStamp>),
    Theme(String, u64),
}

pub(crate) fn row_stamp(source: &str, failed: bool) -> Option<RowStamp> {
    let source = crate::freedesktop::normalise(source);
    let path = Path::new(source);
    let stamp = if path.is_absolute() {
        file_stamp(path)
    } else if source.starts_with("mix:") {
        paths::resolve(source).ok().and_then(|p| file_stamp(&p))
    } else {
        return failed.then(|| {
            let generation = crate::icons::with_resolver(|_, g| g);
            RowStamp::Theme(source.into(), generation)
        });
    };
    // A missing file can still have a successful theme fallback.
    (failed || stamp.is_none()).then(|| RowStamp::File(source.into(), stamp))
}

type AssetCache = crate::cache::Cache<
    (String, u32, Option<String>, Option<u32>),
    (Asset, Option<(PathBuf, FileStamp)>),
>;

#[cfg(test)]
thread_local! {
    static TEST_EMBEDDED: std::cell::RefCell<Option<Mutex<AssetCache>>> = const {
        std::cell::RefCell::new(None)
    };
}

/// Isolate embedded-asset identity assertions from other test threads. The
/// production cache and resolver remain in use unless a test opts in.
#[cfg(test)]
pub(crate) fn with_isolated_embedded_cache(test: impl FnOnce()) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            TEST_EMBEDDED.with(|cache| *cache.borrow_mut() = None);
        }
    }
    TEST_EMBEDDED.with(|cache| {
        let mut cache = cache.borrow_mut();
        assert!(cache.is_none(), "embedded cache isolation cannot be nested");
        *cache = Some(Mutex::default());
    });
    let _reset = Reset;
    test();
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    // Accepted limitation: coarse mtimes can hide same-size in-place writes.
    let meta = path.metadata().ok()?;
    Some((meta.modified().ok(), meta.len()))
}

pub(crate) fn key(id: &str, row: Option<&crate::view::Route>) -> (String, String, String) {
    (
        row.map_or("", |r| r.node.as_str()).into(),
        row.and_then(|r| r.item.as_ref())
            .and_then(|item| item["id"].as_str())
            .unwrap_or_default()
            .into(),
        id.into(),
    )
}

// Legacy visible panel images with an empty source use the shared catalogue.
// Hidden images remain hidden, including in older scene documents.
pub(crate) fn panel_fallback(id: &str) -> Option<&'static str> {
    match id {
        "st_notes_i" => Some("icon:bell"),
        "st_vol_i" => Some("icon:volume-2"),
        "st_net_i" => Some("icon:ethernet-port"),
        "launcher_icon" => Some("brand:cyclops"),
        _ => None,
    }
}

pub(crate) fn fallback_image(id: &str) -> Option<&'static str> {
    match id {
        "st_notes_f" => Some("st_notes_i"),
        "st_vol_f" => Some("st_vol_i"),
        "st_net_f" => Some("st_net_i"),
        "launcher_text" => Some("launcher_icon"),
        _ => None,
    }
}

/// Only visible document nodes participate in panel fallback substitution.
pub(crate) fn picture(
    tree: &scene::ResolvedScene,
    images: &Prepared,
    id: &str,
) -> viu::flex::Picture {
    use viu::flex::Picture;
    if tree.name == "panel"
        && let Some(target) = fallback_image(id)
        && images.contains_key(&key(target, None))
    {
        if fallback_reference(tree, id).is_some() {
            return Picture::Replace(target);
        }
        return Picture::Omit;
    }
    Picture::Draw
}

/// Legacy panel fallbacks are image references as well as child edges.
/// Return only references not already placed by the ordinary children path.
pub(crate) fn fallback_reference(tree: &scene::ResolvedScene, id: &str) -> Option<&'static str> {
    if tree.name != "panel" {
        return None;
    }
    let target = fallback_image(id)?;
    let image = tree.nodes.get(target)?;
    if image.family != "image" || crate::view::flag(image, "hidden") {
        return None;
    }
    let mut pending = vec!["root"];
    let mut seen = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(node) = tree.nodes.get(id) else {
            continue;
        };
        if crate::view::flag(node, "hidden") {
            continue;
        }
        if id == target {
            return None;
        }
        pending.extend(crate::templates::children(node));
    }
    Some(target)
}

#[cfg(test)]
thread_local! {
    pub(crate) static REQUESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) struct RowImage<'a> {
    pub key: &'a ImageKey,
    pub node: &'a scene::Node,
    pub app: &'a str,
}

pub(crate) fn prepare(
    tree: &scene::ResolvedScene,
    row: Option<RowImage<'_>>,
    stroke: f32,
) -> Prepared {
    #[cfg(test)]
    REQUESTS.set(REQUESTS.get() + 1);
    // Embedded catalogue sources do not depend on XDG or the filesystem.
    // Keep the shell's fixed glyphs off the search-path validation path too.
    let embedded = |id: &str, node: &scene::Node, row: bool| {
        if node.family != "image" || crate::view::flag(node, "hidden") {
            return true;
        }
        let source = crate::freedesktop::normalise(crate::templates::text(node, "src"));
        source.starts_with("icon:")
            || source == "brand:cyclops"
            || (!row
                && source.is_empty()
                && (tree.name != "panel"
                    || panel_fallback(id).is_none_or(|source| {
                        source.starts_with("icon:") || source == "brand:cyclops"
                    })))
    };
    let builtin = if let Some(image) = &row {
        embedded(&image.key.2, image.node, true)
    } else {
        let templates = crate::templates::template_ids(tree);
        tree.nodes
            .iter()
            .all(|(id, node)| templates.contains(id) || embedded(id, node, false))
    };
    if builtin {
        #[cfg(test)]
        if let Some(prepared) = TEST_EMBEDDED.with(|cache| {
            cache
                .borrow()
                .as_ref()
                .map(|cache| resolve_images(tree, row.as_ref(), cache, stroke, |_, _, _| None))
        }) {
            return prepared;
        }
        static EMBEDDED: OnceLock<Mutex<AssetCache>> = OnceLock::new();
        return resolve_images(
            tree,
            row.as_ref(),
            EMBEDDED.get_or_init(Mutex::default),
            stroke,
            |_, _, _| None,
        );
    }
    // Only the fixed production resolver shares this cache. Injected resolvers
    // must use their own cache so they cannot consume or replace its assets.
    static CACHE: OnceLock<Mutex<(u64, AssetCache)>> = OnceLock::new();
    crate::icons::with_resolver(|resolver, generation| {
        // During preparation mem::take leaves an empty map here. If a decode
        // unwinds, the temporary assets drop and the next prepare rebuilds.
        let mut cache = CACHE
            .get_or_init(Mutex::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if cache.0 != generation {
            cache.0 = generation;
            cache.1.clear();
        }
        let assets = Mutex::new(std::mem::take(&mut cache.1));
        let prepared = resolve_images(tree, row.as_ref(), &assets, stroke, |source, size, app| {
            if source.starts_with("mix:") {
                return paths::resolve(source).ok().filter(|path| path.is_file());
            }
            resolver.resolve_in_generation(source, size, 1, app)
        });
        cache.1 = assets.into_inner().unwrap();
        prepared
    })
}

// The installed manifest is the ownership boundary, including its context.
// Third-party same-named icons and the four caption originals stay untouched.
fn owned_icon(path: &Path) -> Option<viu::icons::Icon> {
    let context = path.parent()?;
    if context.parent()?.file_name()? != "scalable"
        || context.parent()?.parent()?.file_name()? != "mix"
        || context.parent()?.parent()?.parent()?.file_name()? != "icons"
    {
        return None;
    }
    static ALIASES: OnceLock<serde_json::Value> = OnceLock::new();
    let manifest = ALIASES.get_or_init(|| {
        let source = include_str!("../../../share/icons/manifest.conf.mix")
            .lines()
            .filter(|line| !line.trim_start().starts_with("--"))
            .collect::<Vec<_>>()
            .join("\n");
        serde_json::from_str(&source).expect("icon manifest")
    });
    let name = path.file_stem()?.to_str()?;
    manifest["icons"].as_array()?.iter().find_map(|alias| {
        (alias["name"].as_str() == Some(name)
            && alias["context"].as_str() == context.file_name()?.to_str())
        .then(|| {
            alias["source"]
                .as_str()
                .and_then(viu::icons::Icon::from_name)
        })
        .flatten()
    })
}

fn resolve_images(
    tree: &scene::ResolvedScene,
    row: Option<&RowImage<'_>>,
    cache: &Mutex<AssetCache>,
    stroke: f32,
    resolve: impl Fn(&str, u32, Option<&str>) -> Option<PathBuf>,
) -> Prepared {
    let mut prepared = Prepared::new();
    // Stroke is part of the bounded cache key. Sweep old weights once
    // during document preparation, never once per visible picture.
    if row.is_none() {
        cache
            .lock()
            .unwrap()
            .retain(|key, _| key.3.is_none_or(|old| old == stroke.to_bits()));
    }
    let mut insert = |key, id: &str, node: &scene::Node, app: Option<&str>| {
        if node.family != "image" || crate::view::flag(node, "hidden") {
            return;
        }
        let source = crate::freedesktop::normalise(crate::templates::text(node, "src"));
        let source = if source.is_empty() && tree.name == "panel" {
            panel_fallback(id).unwrap_or(source)
        } else {
            source
        };
        // Launcher services can leave src empty or return an obsolete path.
        // Keep the desktop ID available so local theme lookup can recover it.
        if source.is_empty() && app.is_none() {
            return;
        }
        let size = ["w", "h"].map(|p| {
            node.ports
                .get(p)
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(16.0)
        });
        let size = size[0].max(size[1]).ceil() as u32;
        // Resolve theme precedence before recognising one of our installed aliases.
        let path = (!source.starts_with("icon:") && source != "brand:cyclops")
            .then(|| resolve(source, size, app))
            .flatten();
        let owned = path.as_deref().and_then(owned_icon);
        let cache_key = (
            source.to_owned(),
            size,
            app.map(str::to_owned),
            (source.starts_with("icon:")
                || owned.is_some()
                || path.as_deref().is_some_and(crate::icons::is_svg))
            .then(|| stroke.to_bits()),
        );
        if (source.starts_with("icon:") || source == "brand:cyclops" || owned.is_some())
            && let Some(asset) = cache.lock().ok().and_then(|mut cache| {
                cache
                    .get(&cache_key)
                    .filter(|(_, file)| {
                        file.as_ref()
                            .is_none_or(|(path, stamp)| file_stamp(path) == Some(*stamp))
                    })
                    .map(|(asset, _)| asset.clone())
            })
        {
            prepared.insert(key, asset);
            return;
        }
        let embedded: Option<(Arc<[u8]>, Option<viu::icons::Icon>)> = if source == "brand:cyclops" {
            Some((BRAND.into(), None))
        } else {
            owned
                .or_else(|| {
                    source
                        .strip_prefix("icon:")
                        .and_then(viu::icons::Icon::from_name)
                })
                .map(|icon| {
                    (
                        viu::icons::source_at(icon, stroke).into_bytes().into(),
                        Some(icon),
                    )
                })
        };
        if let Some((bytes, icon)) = embedded {
            let asset = Asset::Svg(Svg {
                id: next_id(),
                bytes,
                symbolic: icon.is_some(),
                catalogue: icon.map(|icon| (icon, stroke)),
            });
            let mut cache = cache.lock().unwrap();
            cache.insert(cache_key, (asset.clone(), None));
            prepared.insert(key, asset);
        } else if let Some(path) = path {
            // File sources, including names, resolve each preparation: a new
            // theme's file must replace a cached fallback. Reuse unchanged decoded
            // bytes once the resolver has confirmed which path now wins.
            if let Some(asset) = cache.lock().ok().and_then(|mut cache| {
                cache
                    .get(&cache_key)
                    .filter(|(_, file)| {
                        file.as_ref().is_some_and(|(cached, old)| {
                            cached == &path && file_stamp(cached) == Some(*old)
                        })
                    })
                    .map(|(asset, _)| asset.clone())
            }) {
                prepared.insert(key, asset);
                return;
            }
            let stamp = file_stamp(&path);
            let asset = if crate::icons::is_svg(&path) {
                // Keep bytes and identity alive through layout/page switches.
                std::fs::read(&path).ok().map(|bytes| {
                    // Raw catalogue files (including renamed copies) bypass the
                    // installed alias path. Identify exact shipped artwork,
                    // then use the same renderer as icon: sources. Never infer
                    // ownership from a foreign SVG's name or stroke attributes.
                    let icon = viu::icons::Icon::ALL
                        .iter()
                        .copied()
                        .find(|icon| icon.svg().as_bytes() == bytes);
                    Asset::Svg(Svg {
                        id: next_id(),
                        bytes: icon.map_or_else(
                            || bytes.into(),
                            |icon| viu::icons::source_at(icon, stroke).into_bytes().into(),
                        ),
                        symbolic: icon.is_some() || theme_glyph(&path),
                        catalogue: icon.map(|icon| (icon, stroke)),
                    })
                })
            } else {
                raster(&path).map(Asset::Raster)
            };
            if let Some(asset) = asset {
                if let Ok(mut cache) = cache.lock() {
                    cache.insert(
                        cache_key,
                        (asset.clone(), stamp.map(|stamp| (path.clone(), stamp))),
                    );
                }
                prepared.insert(key, asset);
            }
        }
    };
    if let Some(image) = row {
        insert(image.key.clone(), &image.key.2, image.node, Some(image.app));
        return prepared;
    }
    let mut drawn = BTreeSet::new();
    visible(&|id| tree.nodes.get(id), "root", &mut drawn, Some(tree));
    let templates = crate::templates::template_ids(tree);
    for (id, node) in &tree.nodes {
        if drawn.contains(id) && !templates.contains(id) {
            insert(key(id, None), id, node, None);
        }
    }
    prepared
}

fn visible<'a>(
    get: &impl Fn(&str) -> Option<&'a scene::Node>,
    id: &str,
    out: &mut BTreeSet<String>,
    tree: Option<&scene::ResolvedScene>,
) {
    let Some(node) = get(id) else {
        return;
    };
    if crate::view::flag(node, "hidden") || !out.insert(id.into()) {
        return;
    }
    for child in crate::templates::children(node) {
        visible(get, child, out, tree);
    }
    if let Some(target) = tree.and_then(|tree| fallback_reference(tree, id)) {
        visible(get, target, out, tree);
    }
}

// Resolver fixtures have no viewport. Supply all their unhidden pictures.
#[cfg(test)]
fn prepare_with(
    tree: &scene::ResolvedScene,
    lists: &crate::templates::PreparedLists,
    cache: &Mutex<AssetCache>,
    stroke: f32,
    resolve: impl Fn(&str, u32, Option<&str>) -> Option<PathBuf>,
) -> Prepared {
    let mut prepared = resolve_images(tree, None, cache, stroke, &resolve);
    let mut drawn = BTreeSet::new();
    visible(&|id| tree.nodes.get(id), "root", &mut drawn, Some(tree));
    for (list, data) in lists {
        if !drawn.contains(data.parent.as_ref().map_or(list, |p| &p.list)) {
            continue;
        }
        let Some(owner) = data.owner(tree, lists) else {
            continue;
        };
        for (item, nodes) in &data.instances {
            let mut drawn = BTreeSet::new();
            visible(
                &|id| nodes.get(id),
                crate::templates::text(owner, "row"),
                &mut drawn,
                None,
            );
            let app = data
                .item(owner, item)
                .and_then(|row| row["app_id"].as_str());
            for (id, node) in nodes {
                if drawn.contains(id) && node.family == "image" {
                    let image = RowImage {
                        key: &(list.clone(), item.clone(), id.clone()),
                        node,
                        app: app.unwrap_or(item),
                    };
                    prepared.extend(resolve_images(tree, Some(&image), cache, stroke, &resolve));
                }
            }
        }
    }
    prepared
}

type RasterCache = BTreeMap<PathBuf, (Option<SystemTime>, u64, Raster)>;

pub(crate) fn raster(path: &Path) -> Option<Raster> {
    static CACHE: OnceLock<Mutex<RasterCache>> = OnceLock::new();
    raster_with_cache(path, CACHE.get_or_init(Mutex::default))
}

fn raster_with_cache(path: &Path, cache: &Mutex<RasterCache>) -> Option<Raster> {
    let metadata = path.metadata().ok()?;
    let stamp = (metadata.modified().ok(), metadata.len());
    // Keep lookup, decoding and insertion atomic: concurrent misses must not
    // create different IDs for the same unchanged file.
    // Decoding precedes any cache mutation, so earlier handles remain valid.
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, handle)) = cache
        .get(path)
        .filter(|(modified, len, _)| (*modified, *len) == stamp)
    {
        return Some(handle.clone());
    }
    let pixels = viu::raster_decode::open_raster(path, viu::raster_decode::MAX_PIXELS).ok()?;
    let handle = Raster::from_rgba(
        pixels.width() as usize,
        pixels.height() as usize,
        pixels.into_raw(),
    );
    if cache.len() >= crate::cache::CAPACITY {
        // A live handle shares its pixel buffer with the cache. Only discard
        // unused entries, allowing the limit to grow while scenes hold icons.
        cache.retain(|_, (_, _, handle)| Arc::strong_count(&handle.rgba) > 1);
    }
    cache.insert(path.into(), (stamp.0, stamp.1, handle.clone()));
    Some(handle)
}

/// Symbolic icons and KDE's monochrome theme glyphs need the scene ink. Apps
/// retain their artwork; a light-theme network glyph must not disappear on
/// the dark launcher just because apps.icon supplied its absolute path.
pub(crate) fn theme_glyph(path: &Path) -> bool {
    if path
        .file_stem()
        .is_some_and(|name| name.to_string_lossy().ends_with("-symbolic"))
    {
        return true;
    }
    if path.components().any(|part| part.as_os_str() == "apps") {
        return false;
    }
    std::fs::read_to_string(path).is_ok_and(|source| source.contains("ColorScheme-Text"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_switch_same_stroke_resolves_new_file_in_shared_cache() {
        let root = tempfile::tempdir().unwrap();
        for (theme, colour) in [("First", "red"), ("Second", "blue")] {
            let path = root
                .path()
                .join(format!("icons/{theme}/scalable/apps/example.svg"));
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><rect width="20" height="20" fill="{colour}"/></svg>"#)).unwrap();
        }
        let tree = scene::resolve(&scene::parse("---\nscene: 1\nname: theme\ncitizen: test\n---\n```mix\nroot: {widget: \"image\", src: \"example\", w: 20, h: 20}\n```\n").unwrap()).unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let cache = Mutex::new(AssetCache::default());
        let mut ids = Vec::new();
        for theme in ["First", "Second", "Second"] {
            let resolver = crate::freedesktop::Resolver::new(
                crate::freedesktop::Lookup::in_data_dirs(theme, [root.path().into()]),
            );
            let images = prepare_with(&tree, &lists, &cache, 1.5, |source, size, app| {
                resolver.resolve(source, size, app)
            });
            let Asset::Svg(svg) = &images[&key("root", None)] else {
                panic!("SVG")
            };
            assert!(
                String::from_utf8_lossy(&svg.bytes).contains(if theme == "First" {
                    "red"
                } else {
                    "blue"
                })
            );
            ids.push(svg.id);
        }
        assert_ne!(ids[0], ids[1]);
        assert_eq!(ids[1], ids[2]);
    }

    #[test]
    fn golden_embedded_sources_match_other_consumers() {
        for name in ["bell", "volume-2", "globe", "x"] {
            let icon = viu::icons::Icon::from_name(name).unwrap();
            let document = format!(
                "---\nscene: 1\nname: golden\ncitizen: test\n---\n```mix\nroot: {{widget: \"image\", src: \"icon:{name}\", w: 24, h: 24}}\n```\n"
            );
            let tree = scene::resolve(&scene::parse(&document).unwrap()).unwrap();
            let lists = crate::templates::validate_templates(&tree).unwrap();
            for stroke in [1.5, 2.5] {
                let images = prepare_with(
                    &tree,
                    &lists,
                    &Mutex::new(AssetCache::new()),
                    stroke,
                    |_, _, _| panic!("embedded"),
                );
                let Some(Asset::Svg(svg)) = images.get(&key("root", None)) else {
                    panic!("SVG")
                };
                assert_eq!(
                    svg.bytes.as_ref(),
                    toolkit::icons::source(icon, stroke).as_bytes()
                );
                assert_eq!(
                    svg.bytes.as_ref(),
                    viu::icons::source_at(icon, stroke).as_bytes()
                );
            }
        }
    }

    #[test]
    fn embedded_icons_use_session_stroke_and_cache_each_weight() {
        let tree = scene::resolve(&scene::parse(
            "---\nscene: 1\nname: panel\ncitizen: test\n---\n```mix\nroot: {widget: \"image\", src: \"icon:bell\", w: 20, h: 20}\n```\n",
        ).unwrap()).unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let cache = Mutex::new(AssetCache::new());
        let prepare = |stroke| {
            let images = prepare_with(&tree, &lists, &cache, stroke, |_, _, _| {
                panic!("embedded icons never search the filesystem")
            });
            let Some(Asset::Svg(svg)) = images.get(&key("root", None)) else {
                panic!("embedded SVG");
            };
            assert!(
                std::str::from_utf8(&svg.bytes)
                    .unwrap()
                    .contains(&format!("stroke-width=\"{stroke}\""))
            );
            svg.id
        };
        let light = prepare(1.5);
        assert_ne!(light, prepare(2.0));
        assert_ne!(light, prepare(1.5));
        assert_eq!(cache.lock().unwrap().len(), 1);
    }

    #[test]
    fn panel_status_and_tray_sources_share_stroke_without_changing_foreign_artwork() {
        let root = tempfile::tempdir().unwrap();
        let raw = root.path().join("renamed.svg");
        let foreign = root.path().join("bell.svg");
        let alias = root
            .path()
            .join("icons/mixos/scalable/status/notifications-symbolic.svg");
        let pixmap = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/icon.png");
        let bell = viu::icons::Icon::Bell;
        std::fs::create_dir_all(alias.parent().unwrap()).unwrap();
        std::fs::write(&alias, bell.svg()).unwrap();
        std::fs::write(&raw, bell.svg()).unwrap();
        let foreign_bytes = bell.svg().replace("<svg", "<!-- foreign artwork -->\n<svg");
        std::fs::write(&foreign, &foreign_bytes).unwrap();

        let mut document =
            scene::parse(include_str!("../../../share/scenes/panel/scene.mix")).unwrap();
        let model = document.model.as_mut().unwrap();
        model["notes"]["icon"] = serde_json::json!(raw);
        model["network"]["icon"] = serde_json::json!(alias);
        model["volume"]["icon"] = serde_json::json!("icon:bell");
        model["tray_empty"] = false.into();
        model["tray"] = serde_json::json!([
            {"id": "raw", "cells": [], "has_icon": true, "icon": raw},
            {"id": "uri", "cells": [], "has_icon": true, "icon": format!("file://{}", raw.display())},
            {"id": "alias", "cells": [], "has_icon": true, "icon": alias},
            {"id": "token", "cells": [], "has_icon": true, "icon": "icon:bell"},
            {"id": "foreign", "cells": [], "has_icon": true, "icon": foreign},
            {"id": "pixmap", "cells": [], "has_icon": true, "icon": pixmap}
        ]);
        let tree = scene::resolve(&document).unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let cache = Mutex::new(AssetCache::new());
        let mut previous = None;
        let mut pixmap_id = None;
        // Include repeated and restored weights to exercise the file cache.
        for stroke in [
            toolkit::icons::stroke_width(&toolkit::Theme::embedded()),
            1.5,
            2.5,
            1.5,
        ] {
            let images = prepare_with(&tree, &lists, &cache, stroke, |source, _, _| {
                Some(PathBuf::from(source))
            });
            let mut keys = ["st_notes_i", "st_net_i", "st_vol_i"]
                .map(|id| key(id, None))
                .to_vec();
            keys.extend(
                ["raw", "uri", "alias", "token"]
                    .map(|id| ("tray".into(), id.into(), "tray_icon".into())),
            );
            for key in keys {
                let asset = images.get(&key).unwrap_or_else(|| {
                    panic!(
                        "missing {key:?}; prepared: {:?}",
                        images.keys().collect::<Vec<_>>()
                    )
                });
                let Asset::Svg(svg) = asset else {
                    panic!("SVG: {key:?}")
                };
                assert!(svg.symbolic, "{key:?}");
                assert_eq!(
                    svg.bytes.as_ref(),
                    viu::icons::source_at(bell, stroke).as_bytes(),
                    "{key:?}"
                );
                assert!(rasterise(svg, 24, 24).is_some());
            }
            let Asset::Svg(svg) = &images[&key("st_notes_i", None)] else {
                unreachable!()
            };
            if let Some((old_stroke, old_id)) = previous {
                assert_eq!(svg.id == old_id, stroke == old_stroke);
            }
            previous = Some((stroke, svg.id));
            let Asset::Svg(svg) = &images[&("tray".into(), "foreign".into(), "tray_icon".into())]
            else {
                panic!("foreign SVG")
            };
            assert_eq!(svg.bytes.as_ref(), foreign_bytes.as_bytes());
            assert!(!svg.symbolic);
            let Asset::Raster(raster) =
                &images[&("tray".into(), "pixmap".into(), "tray_icon".into())]
            else {
                panic!("tray pixmap")
            };
            let expected = image::open(&pixmap).unwrap().into_rgba8();
            assert_eq!(raster.rgba.as_ref(), expected.as_raw());
            assert_eq!(*pixmap_id.get_or_insert(raster.id), raster.id);
        }
    }

    #[test]
    fn only_owned_manifest_aliases_take_stroke() {
        assert_eq!(
            owned_icon(Path::new(
                "/usr/share/icons/mix/scalable/status/notifications-symbolic.svg"
            )),
            Some(viu::icons::Icon::Bell)
        );
        assert_eq!(
            owned_icon(Path::new(
                "/usr/share/icons/breeze/scalable/status/notifications-symbolic.svg"
            )),
            None
        );
        assert_eq!(
            owned_icon(Path::new(
                "/usr/share/icons/mix/scalable/actions/window-close-symbolic.svg"
            )),
            None
        );
    }

    #[test]
    fn launcher_app_aliases_use_the_session_stroke() {
        use viu::icons::Icon;

        let apps = Path::new("/opt/mix/share/icons/mix/scalable/apps");
        for (alias, icon) in [
            ("mix.ced-symbolic.svg", Icon::NotebookPen),
            ("mix.calc-symbolic.svg", Icon::Calculator),
            ("mix.bustap-symbolic.svg", Icon::Activity),
        ] {
            assert_eq!(owned_icon(&apps.join(alias)), Some(icon), "{alias}");
        }
    }

    #[test]
    fn panel_catalogue_names_all_exist() {
        use sha2::{Digest, Sha256};
        let mut names = BTreeSet::new();
        for source in [
            include_str!("../../../share/scenes/panel/behaviour.mix"),
            include_str!("../../../share/scenes/panel/scene.mix"),
        ] {
            for tail in source.split("\"icon:").skip(1) {
                let name = tail.split('"').next().unwrap();
                assert!(
                    viu::icons::Icon::from_name(name).is_some(),
                    "unknown panel catalogue icon: {name}"
                );
                names.insert(name);
            }
        }
        assert!(names.len() >= 10, "the check must cover the panel mapping");
        let provenance = include_str!("../../../provenance/panel-embedded-icons.md");
        let hash = |bytes: &[u8]| format!("{:x}", Sha256::digest(bytes));
        let brand_hash = provenance
            .split('`')
            .find(|token| token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()))
            .unwrap();
        assert_eq!(
            hash(BRAND),
            brand_hash,
            "canonical embedded brand provenance"
        );
        let mut copies = 0;
        for line in provenance.lines() {
            let fields: Vec<_> = line.split('|').map(str::trim).collect();
            if fields.len() != 4 || !fields[1].ends_with(".svg") {
                continue;
            }
            let icon = viu::icons::Icon::from_name(fields[1].trim_end_matches(".svg")).unwrap();
            assert_eq!(
                hash(icon.svg().as_bytes()),
                fields[2],
                "{} provenance hash",
                fields[1]
            );
            let original = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../share/icons/lucide")
                .join(fields[1]);
            assert_eq!(
                icon.svg().as_bytes(),
                std::fs::read(original).unwrap().as_slice(),
                "{} byte-identical copy",
                fields[1]
            );
            copies += 1;
        }
        assert_eq!(copies, 4);
    }

    #[test]
    fn file_uri_appearing_outside_search_roots_replaces_miss_or_placeholder_next_prepare() {
        for placeholder in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let data = root.path().join("search");
            let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
            if placeholder {
                let path = data.join("icons/Fixture/32x32/apps/application-x-executable.svg");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::copy(fixtures.join("embedded-icon.svg"), path).unwrap();
            }
            let resolver = crate::freedesktop::Resolver::new(
                crate::freedesktop::Lookup::in_data_dirs("Fixture", [data]),
            );
            let path = root.path().join("new.png");
            let uri = serde_json::to_string(&format!("file://{}", path.display())).unwrap();
            let source = format!(
                "---\nscene: 1\nname: explicit\ncitizen: test\n---\n```mix\nroot: {{widget: \"image\", src: {uri}, w: 20, h: 20}}\n```\n"
            );
            let tree = scene::resolve(&scene::parse(&source).unwrap()).unwrap();
            let lists = crate::templates::validate_templates(&tree).unwrap();
            let cache = Mutex::new(AssetCache::new());
            let prepare = || {
                prepare_with(&tree, &lists, &cache, 1.5, |source, size, app| {
                    resolver.resolve_in_generation(source, size, 1, app)
                })
            };
            let first = prepare();
            assert_eq!(first.contains_key(&key("root", None)), placeholder);
            let generation = resolver.generation();
            // An existing image wins lookup even if decoding then fails.
            std::fs::write(&path, b"incomplete").unwrap();
            assert!(prepare().is_empty());
            std::fs::copy(fixtures.join("icon.png"), &path).unwrap();
            assert_eq!(
                resolver.generation(),
                generation,
                "explicit file is outside tracked roots"
            );
            let second = prepare();
            let Some(Asset::Raster(image)) = second.get(&key("root", None)) else {
                panic!("new explicit file must replace the miss or placeholder");
            };
            assert!(image.rgba[3] > 0, "pixels ready for the next paint");
            let third = prepare();
            let Some(Asset::Raster(reused)) = third.get(&key("root", None)) else {
                panic!("cached raster");
            };
            assert_eq!(
                image.id, reused.id,
                "unchanged explicit file retains its decoded handle"
            );
        }
    }

    #[test]
    fn hidden_subtrees_and_rows_never_resolve_and_visible_assets_reuse_handles() {
        let tree = scene::resolve(
            &scene::parse(
                r#"---
scene: 1
name: hidden
citizen: test
---
```mix
root: {widget: "column", children: ["hidden", "rows", "shown"]}
hidden: {widget: "column", hidden: true, children: ["bad"]}
bad: {widget: "image", src: "hidden-parent"}
rows: {widget: "list", row: "row", row_height: 20, rows: [{id: "one", cells: []}]}
row: {widget: "column", hidden: true, children: ["row_icon"]}
row_icon: {widget: "image", src: "hidden-row"}
shown: {widget: "image", src: "visible", w: 20, h: 20}
```
"#,
            )
            .unwrap(),
        )
        .unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let cache = Mutex::new(AssetCache::new());
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/embedded-icon.svg");
        let first = prepare_with(&tree, &lists, &cache, 1.5, |source, _, _| {
            assert_eq!(source, "visible");
            Some(path.clone())
        });
        assert_eq!(first.len(), 1);
        let second = prepare_with(&tree, &lists, &cache, 1.5, |_, _, _| Some(path.clone()));
        let Some(Asset::Svg(a)) = first.get(&key("shown", None)) else {
            panic!("SVG");
        };
        let Some(Asset::Svg(b)) = second.get(&key("shown", None)) else {
            panic!("SVG");
        };
        assert_eq!(a.id, b.id);
    }

    #[test]
    fn empty_launcher_sources_reach_desktop_lookup_and_prepare_real_pixels() {
        let document = scene::parse(
            r#"---
scene: 1
name: launcher
citizen: test
---
```mix
root: {widget: "column", children: ["apps"]}
apps: {widget: "list", row: "app", row_height: 31, rows: [
  {id: "mix.media.desktop", cells: []},
  {id: "bssh.desktop", cells: []},
  {id: "bvnc.desktop", cells: []},
  {id: "avahi-discover.desktop", cells: []}
]}
app: {widget: "row", children: ["icon"]}
icon: {widget: "image", src: "", w: 31, h: 31}
```
"#,
        )
        .expect("empty-source launcher scene must parse");
        let tree = scene::resolve(&document).expect("empty-source launcher scene must resolve");
        let lists = crate::templates::validate_templates(&tree)
            .expect("empty-source launcher row templates must validate");
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/icon.png");
        let seen = std::cell::RefCell::new(Vec::new());
        let cache = Mutex::new(AssetCache::new());
        let images = prepare_with(&tree, &lists, &cache, 1.5, |source, _, app| {
            assert!(source.is_empty());
            seen.borrow_mut().push(
                app.expect("launcher image must retain its desktop ID")
                    .to_owned(),
            );
            Some(path.clone())
        });
        assert_eq!(
            seen.borrow().len(),
            4,
            "empty sources must not bypass recovery"
        );
        for id in [
            "mix.media.desktop",
            "bssh.desktop",
            "bvnc.desktop",
            "avahi-discover.desktop",
        ] {
            assert!(matches!(
                images.get(&("apps".into(), id.into(), "icon".into())),
                Some(Asset::Raster(_))
            ));
        }
    }

    #[test]
    fn empty_panel_launcher_uses_embedded_colour_brand() {
        let tree = scene::resolve(&scene::parse(
            "---\nscene: 1\nname: panel\ncitizen: test\n---\n```mix\nroot: {widget: \"row\", children: [\"launcher_icon\"]}\nlauncher_icon: {widget: \"image\", src: \"\", w: 28, h: 28}\n```\n",
        ).unwrap()).unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let images = prepare_with(
            &tree,
            &lists,
            &Mutex::new(AssetCache::new()),
            1.5,
            |_, _, _| panic!("catalogue icons never search the filesystem"),
        );
        assert!(
            matches!(
                images.get(&key("launcher_icon", None)),
                Some(Asset::Svg(Svg {
                    symbolic: false,
                    ..
                }))
            ),
            "the cyclops keeps its colours"
        );
        let Some(Asset::Svg(svg)) = images.get(&key("launcher_icon", None)) else {
            panic!("brand SVG");
        };
        let pixels = rasterise(svg, 64, 64).unwrap();
        assert!(pixels.pixels.iter().any(|p| p.r() > 100
            && p.r() > p.g().saturating_mul(2)
            && p.r() > p.b().saturating_mul(2)));
        let dark = rasterise(&svg.dark_brand(), 64, 64).unwrap();
        assert_eq!(dark.size, pixels.size);
        assert_eq!(
            pixels
                .pixels
                .iter()
                .filter(|pixel| **pixel == egui::Color32::WHITE)
                .count(),
            dark.pixels
                .iter()
                .filter(|pixel| **pixel == egui::Color32::BLACK)
                .count(),
        );
        assert!(dark.pixels.contains(&egui::Color32::RED));
        assert_eq!(fallback_image("launcher_text"), Some("launcher_icon"));
    }

    #[test]
    fn injected_resolvers_use_independent_asset_caches() {
        let tree = scene::resolve(&scene::parse(
            "---\nscene: 1\nname: icons\ncitizen: test\n---\n```mix\nroot: {widget: \"image\", src: \"same-source\", w: 31, h: 31}\n```\n",
        ).unwrap()).unwrap();
        let lists = crate::templates::validate_templates(&tree).unwrap();
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let raster_cache = Mutex::new(AssetCache::new());
        let svg_cache = Mutex::new(AssetCache::new());
        let root = key("root", None);
        let rasters = prepare_with(&tree, &lists, &raster_cache, 1.5, |_, _, _| {
            Some(fixtures.join("icon.png"))
        });
        let svgs = prepare_with(&tree, &lists, &svg_cache, 1.5, |_, _, _| {
            Some(fixtures.join("embedded-icon.svg"))
        });
        assert!(matches!(rasters.get(&root), Some(Asset::Raster(_))));
        assert!(matches!(svgs.get(&root), Some(Asset::Svg(_))));
        // Re-resolve precedence while reusing the unchanged decoded handle.
        let cached = prepare_with(&tree, &lists, &raster_cache, 1.5, |_, _, _| {
            Some(fixtures.join("icon.png"))
        });
        let (Some(Asset::Raster(first)), Some(Asset::Raster(second))) =
            (rasters.get(&root), cached.get(&root))
        else {
            panic!("expected cached raster handles")
        };
        assert_eq!(first.id, second.id);
    }

    #[test]
    fn decoder_panic_does_not_disable_the_raster_cache() {
        let cache = Arc::new(Mutex::new(RasterCache::new()));
        let held = cache.clone();
        let worker = std::thread::spawn(move || {
            let _guard = held.lock().unwrap();
            panic!("decode");
        });
        assert!(worker.join().is_err());
        assert!(cache.is_poisoned());
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/icon.png");
        let first = raster_with_cache(&path, &cache).unwrap();
        assert_eq!(first.size, [1, 1]);
        assert_eq!(raster_with_cache(&path, &cache).unwrap().id, first.id);
    }

    #[test]
    fn rasters_are_ready_in_the_first_frame_and_reuse_their_handle() {
        // A real PNG decoder path, independent of GPU upload timing.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/icon.png");
        let cache = Mutex::new(RasterCache::new());
        let first = raster_with_cache(&path, &cache).unwrap();
        let second = raster_with_cache(&path, &cache).unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!((first.size, first.rgba.len()), ([1, 1], 4));
        assert!(first.rgba[3] > 0);
        assert!(raster_with_cache(Path::new("/missing/scene-icon.png"), &cache).is_none());
    }

    #[test]
    fn raster_cache_pressure_preserves_live_handles_and_prunes_unused_entries() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/icon.png");
        // A distinct cache key for the same fixture; no temporary files needed.
        let other = path.parent().unwrap().join("../fixtures/icon.png");
        for keep_live in [false, true] {
            let cache = Mutex::new(RasterCache::new());
            let first = raster_with_cache(&path, &cache).unwrap();
            let mut live = Vec::new();
            {
                let mut entries = cache.lock().unwrap();
                for index in 0..crate::cache::CAPACITY - 1 {
                    let handle = Raster::from_rgba(1, 1, vec![0; 4]);
                    if keep_live {
                        live.push(handle.clone());
                    }
                    entries.insert(
                        PathBuf::from(format!("unused-{index}.png")),
                        (None, 0, handle),
                    );
                }
                assert_eq!(entries.len(), crate::cache::CAPACITY);
            }
            let _other = raster_with_cache(&other, &cache).unwrap();
            let second = raster_with_cache(&path, &cache).unwrap();
            assert_eq!(first.id, second.id, "keep_live={keep_live}");
            assert_eq!(
                cache.lock().unwrap().len(),
                if keep_live {
                    crate::cache::CAPACITY + 1
                } else {
                    2
                }
            );
            drop(live);
        }
    }

    #[test]
    fn concurrent_raster_lookups_share_one_handle() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/icon.png");
        let cache = Mutex::new(RasterCache::new());
        let start = std::sync::Barrier::new(8);
        let handles = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        start.wait();
                        raster_with_cache(&path, &cache).unwrap()
                    })
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| thread.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert!(handles.iter().all(|handle| handle.id == handles[0].id));
        assert_eq!(cache.lock().unwrap().len(), 1);
    }

    #[test]
    fn png_decode_produces_painted_rgba_pixels() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/icon.png");
        let raster = raster(&path).expect("PNG must be decoded before drawing");
        assert_eq!((raster.size, raster.rgba.len()), ([1, 1], 4));
        assert!(
            raster
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[0] > 0 && pixel[3] > 0),
            "blank decoded PNG"
        );
    }

    #[test]
    fn svg_embedded_png_rasterises_to_non_transparent_pixels() {
        // The draw-time rasteriser, raster images embedded in SVG included.
        let svg = Svg {
            id: next_id(),
            bytes: include_bytes!("../tests/fixtures/embedded-icon.svg")
                .as_slice()
                .into(),
            symbolic: false,
            catalogue: None,
        };
        let image = rasterise(&svg, 8, 8).expect("rasterised");
        assert_eq!(image.size, [8, 8]);
        assert!(
            image
                .pixels
                .iter()
                .any(|pixel| pixel.r() > 0 && pixel.a() > 0),
            "blank embedded PNG"
        );
        // A symbolic icon comes out white at its coverage, ready to tint.
        let symbolic = rasterise(
            &Svg {
                symbolic: true,
                ..svg
            },
            8,
            8,
        )
        .expect("rasterised");
        assert!(
            symbolic
                .pixels
                .iter()
                .all(|pixel| pixel.r() == pixel.a() && pixel.g() == pixel.a())
        );
    }
}
