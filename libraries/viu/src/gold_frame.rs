// SPDX-License-Identifier: MIT OR Apache-2.0
//! Independent frame/content scene mounting; application identities stay intact.
pub const SOURCE: &str = include_str!("../mix/gold-frame.scene.mix");
pub fn mount(source: &str, model: serde_json::Value) -> Result<crate::view::SceneView, String> {
    crate::view::SceneView::with_frame(source, model, SOURCE)
}

fn standard_room(ctx: &egui::Context) -> f32 {
    let style = toolkit::chrome::Chrome::of(ctx).style;
    icons::TAIL.len() as f32 * (style.control + style.space_snug) as f32
}

/// Budget the fixed groups before the band solver shrinks the title and
/// actions. The standard action tail can give up more room once the captions
/// are down to icon-button width.
pub(crate) fn fit_band(
    ctx: &egui::Context,
    width: f32,
    groups: &mut [(&str, design::title_band::Group)],
    prefer_standard_room: bool,
    compact_menu: impl FnOnce() -> f32,
) {
    let captions = groups.iter().position(|(id, _)| *id == "gold-captions");
    let caption_width = captions.map_or(0.0, |index| groups[index].1.preferred);
    let caption_floor = caption_width
        .min(3.0 * toolkit::button::icon_button_of(ctx))
        .min(width);
    let menu_room = width - caption_floor;
    let mut menu_width = 0.0;
    if let Some((_, menu)) = groups.iter_mut().find(|(id, _)| *id == "gold-menu") {
        menu_width = menu.preferred.max(menu.minimum);
        if menu_width > menu_room {
            menu_width = compact_menu().min(menu_room);
            menu.preferred = menu_width;
            menu.minimum = menu_width;
        }
    }
    let mut caption_room = width - menu_width;
    if let Some((_, actions)) = groups.iter_mut().find(|(id, _)| *id == "gold-toolbar") {
        if prefer_standard_room {
            // Keep the established wide-window spacing even for sparse rows.
            actions.preferred = actions.preferred.max(standard_room(ctx));
        }
        actions.minimum = actions.minimum.min((caption_room - caption_floor).max(0.0));
        caption_room -= actions.minimum;
    }
    if let Some(index) = captions {
        let captions = &mut groups[index].1;
        let width = caption_width.min(caption_room.max(0.0));
        captions.preferred = width;
        captions.minimum = width;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_standard_room_follows_the_embedded_design() {
        let ctx = egui::Context::default();
        crate::appearance::install_theme(&ctx, &toolkit::Theme::embedded()).unwrap();
        let style = toolkit::Theme::embedded().style();
        let each = (style.control + style.space_snug) as f32;
        assert_eq!(super::standard_room(&ctx), icons::TAIL.len() as f32 * each);
    }
}
