// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared Lucide rendering. Asset identity is renderer independent; size is in
//! logical points, colours follow egui visuals unless explicitly supplied.
use egui::{Color32, Image, ImageSource, Response, Vec2};
pub use icons::Icon;
pub use icons::{REFERENCE_SIZE, logical_size};
use std::borrow::Cow;

pub fn install(ctx: &egui::Context) {
    egui_extras::install_image_loaders(ctx);
}

pub fn source(icon: Icon) -> String {
    icons::render(icon, 2.0, icons::Paint::Mask)
}

/// White-mask Lucide source at the session's resolved stroke width.
pub fn source_at(icon: Icon, stroke: f32) -> String {
    icons::render(icon, stroke, icons::Paint::Mask)
}

/// White mask with size-independent line thickness, in logical points.
pub fn source_sized(icon: Icon, stroke: f32, size: f32) -> String {
    let size = icons::logical_size(size);
    icons::render_sized(icon, stroke, size, icons::Paint::Mask)
}

/// Cache identity includes logical size because it changes the SVG stroke.
/// DPI is handled by the loader; tint is applied by the GPU.
pub fn image(icon: Icon, size: f32, colour: Color32) -> Image<'static> {
    let draw_size = icons::draw_size(size);
    let size = icons::logical_size(size);
    Image::new(ImageSource::Bytes {
        uri: Cow::Owned(format!("bytes://viu-lucide/{}@{size}.svg", icon.name())),
        bytes: source_sized(icon, 2.0, size).into_bytes().into(),
    })
    .fit_to_exact_size(Vec2::splat(draw_size))
    .tint(colour)
}

pub fn install_style(ctx: &egui::Context, stroke: f32, mask: [u8; 4]) {
    let old = ctx.data(|d| d.get_temp::<(f32, [u8; 4])>(egui::Id::unique("viu-icon-style")));
    if old != Some((stroke, mask)) {
        toolkit::icons::forget_uris(ctx, "viu.icon-uris");
    }
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("viu-icon-style"), (stroke, mask)));
}
/// Theme-aware native icon adapter. Contexts without an installed design keep
/// the existing catalogue's two-unit Lucide stroke and opaque white mask.
pub fn image_of(ctx: &egui::Context, icon: Icon, size: f32, colour: Color32) -> Image<'static> {
    PreparedIcon::new(icon, size, style(ctx)).image(ctx, colour)
}

pub(crate) type Style = Option<(f32, [u8; 4])>;

pub(crate) fn style(ctx: &egui::Context) -> Style {
    ctx.data(|d| d.get_temp(egui::Id::unique("viu-icon-style")))
}

pub(crate) struct PreparedIcon {
    source: ImageSource<'static>,
    size: f32,
    mask: Option<[u8; 4]>,
}

impl PreparedIcon {
    pub(crate) fn new(icon: Icon, size: f32, style: Style) -> Self {
        let draw_size = icons::draw_size(size);
        let size = icons::logical_size(size);
        let uri = if let Some((stroke, [r, g, b, a])) = style {
            format!(
                "bytes://viu-lucide/{}@{stroke}@{size}@{r:02x}{g:02x}{b:02x}{a:02x}.svg",
                icon.name()
            )
        } else {
            format!("bytes://viu-lucide/{}@{size}.svg", icon.name())
        };
        let bytes = source_sized(icon, style.map_or(2.0, |s| s.0), size);
        Self {
            source: ImageSource::Bytes {
                uri: Cow::Owned(uri),
                bytes: bytes.into_bytes().into(),
            },
            size: draw_size,
            mask: style.map(|s| s.1),
        }
    }

    pub(crate) fn image(&self, ctx: &egui::Context, colour: Color32) -> Image<'static> {
        self.image_sized(ctx, colour, Vec2::splat(self.size))
    }

    pub(crate) fn image_sized(
        &self,
        ctx: &egui::Context,
        colour: Color32,
        size: Vec2,
    ) -> Image<'static> {
        let image = Image::new(self.source.clone());
        let tint = if let Some(mask) = self.mask {
            if let Some(uri) = image.uri() {
                toolkit::icons::track_uri(ctx, "viu.icon-uris", uri);
            }
            let [r, g, b, a] = icons::tint(colour.to_array(), mask);
            Color32::from_rgba_premultiplied(r, g, b, a)
        } else {
            colour
        };
        crate::picture::image(image, size, Some(tint))
    }
}

pub fn button(
    ui: &mut egui::Ui,
    icon: Icon,
    text: &str,
    size: f32,
    colour: Option<Color32>,
    enabled: bool,
    selected: bool,
) -> Response {
    ui.add_enabled_ui(enabled, |ui| {
        ui.add(face(ui, icon, text, size, colour, enabled).selected(selected))
    })
    .inner
}

/// The same button for a row that wraps. It is added to the row itself: a
/// button inside a scope of its own takes the rest of the line and is cut off.
pub(crate) fn button_in_wrapped_row(
    ui: &mut egui::Ui,
    icon: Icon,
    text: &str,
    size: f32,
    enabled: bool,
    selected: bool,
) -> Response {
    let button = face(ui, icon, text, size, None, enabled)
        .min_size(egui::vec2(
            0.0,
            toolkit::chrome::Chrome::of(ui.ctx()).style.control as f32,
        ))
        .selected(selected)
        .wrap_mode(egui::TextWrapMode::Extend);
    ui.add_enabled(enabled, button)
}

fn face<'a>(
    ui: &egui::Ui,
    icon: Icon,
    text: &'a str,
    size: f32,
    colour: Option<Color32>,
    enabled: bool,
) -> egui::Button<'a> {
    let tint = if !enabled {
        ui.visuals().weak_text_color()
    } else {
        colour.unwrap_or_else(|| ui.visuals().text_color())
    };
    egui::Button::image_and_text(image_of(ui.ctx(), icon, size, tint), text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_icon_clones_share_svg_storage() {
        for style in [None, Some((1.5, [255; 4]))] {
            let icon = PreparedIcon::new(Icon::Bell, 24.0, style);
            let ImageSource::Bytes { bytes, .. } = &icon.source else {
                panic!("expected SVG bytes");
            };
            let copy = icon.source.clone();
            let ImageSource::Bytes { bytes: cloned, .. } = copy else {
                panic!("expected SVG bytes");
            };
            assert!(std::ptr::eq(bytes.as_ref(), cloned.as_ref()));
        }
    }

    #[test]
    fn bad_sizes_load_and_animated_sizes_have_bounded_identities() {
        let ctx = egui::Context::default();
        install(&ctx);
        install_style(&ctx, 1.5, [255; 4]);
        let mut themed = std::collections::BTreeSet::new();
        let mut explicit = std::collections::BTreeSet::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for size in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN, 0.0, -1.0] {
                let expected = icons::logical_size(size);
                for glyph in [
                    image(Icon::Bell, size, Color32::WHITE),
                    image_of(ui.ctx(), Icon::Bell, size, Color32::WHITE),
                ] {
                    assert!(glyph.load_for_size(ui.ctx(), Vec2::splat(expected)).is_ok());
                }
            }
            for step in 0..10_000 {
                let size = step as f32 / 100.0;
                explicit.insert(
                    image(Icon::Bell, size, Color32::WHITE)
                        .uri()
                        .unwrap()
                        .to_owned(),
                );
                themed.insert(
                    image_of(ui.ctx(), Icon::Bell, size, Color32::WHITE)
                        .uri()
                        .unwrap()
                        .to_owned(),
                );
            }
        });
        output.textures_delta.clear();
        assert_eq!(explicit.len(), 113);
        assert_eq!(themed.len(), 113);
    }
    #[test]
    fn logical_sizes_keep_separate_loader_textures() {
        let ctx = egui::Context::default();
        install(&ctx);
        install_style(&ctx, 1.5, [255; 4]);
        let mut identities = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for size in [16.0, 24.0, 16.0] {
                let glyph = image_of(ui.ctx(), Icon::Bell, size, Color32::WHITE);
                assert!(glyph.load_for_size(ui.ctx(), Vec2::splat(size)).is_ok());
                identities.push((
                    glyph.uri().unwrap().to_owned(),
                    ctx.tex_manager().read().num_allocated(),
                ));
            }
        });
        output.textures_delta.clear();
        assert_ne!(identities[0].0, identities[1].0);
        assert_eq!(identities[0].0, identities[2].0);
        assert_eq!(identities[1].1, identities[2].1);
        assert_ne!(
            image(Icon::Bell, 16.0, Color32::WHITE).uri(),
            image(Icon::Bell, 24.0, Color32::WHITE).uri()
        );
    }

    #[test]
    fn golden_consumer_sources_share_stroke_and_default_bytes() {
        for icon in [Icon::Bell, Icon::Volume2, Icon::Globe, Icon::X] {
            for stroke in [1.5, 2.5] {
                let expected = icons::render(icon, stroke, icons::Paint::Mask);
                assert_eq!(source_at(icon, stroke), expected);
                assert_eq!(toolkit::icons::source(icon, stroke), expected);
                assert!(expected.contains(&format!("stroke-width=\"{stroke}\"")));
            }
            let old = icon
                .svg()
                .replace("stroke=\"currentColor\"", "stroke=\"#ffffffff\"")
                .replace("stroke-width=\"2\"", "stroke-width=\"1.5\"");
            assert_eq!(source_at(icon, 1.5), old);
        }
    }
    #[test]
    fn ten_stroke_changes_release_loader_textures() {
        let ctx = egui::Context::default();
        install(&ctx);
        let mut counts = Vec::new();
        for step in 0..10 {
            install_style(&ctx, 1.0 + step as f32 * 0.2, [255; 4]);
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let image = image_of(ui.ctx(), Icon::Bell, 20.0, Color32::WHITE);
                assert!(image.load_for_size(ui.ctx(), Vec2::splat(20.0)).is_ok());
            });
            output.textures_delta.clear();
            counts.push(ctx.tex_manager().read().num_allocated());
        }
        assert!(counts.iter().all(|count| *count == counts[0]), "{counts:?}");
    }

    #[test]
    fn themed_icon_uri_is_accepted_by_the_real_image_loader() {
        let ctx = egui::Context::default();
        install(&ctx);
        install_style(&ctx, 1.5, [255, 255, 255, 255]);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let image = image_of(
                ui.ctx(),
                Icon::from_name("folder").unwrap(),
                16.0,
                Color32::WHITE,
            );
            assert!(image.load_for_size(ui.ctx(), Vec2::splat(16.0)).is_ok());
        });
        output.textures_delta.clear();
        drop(output);
    }
    #[test]
    fn every_imported_svg_rasterises_at_two_scales() {
        for icon in Icon::ALL {
            for scale in [1.0, 2.5] {
                let image = egui_extras::image::load_svg_bytes_with_size(
                    source(*icon).as_bytes(),
                    egui::SizeHint::Width((24.0 * scale) as u32),
                    &Default::default(),
                )
                .unwrap_or_else(|e| panic!("{}: {e}", icon.name()));
                assert!(image.pixels.iter().any(|p| p.a() > 0), "{}", icon.name());
            }
        }
    }
}
