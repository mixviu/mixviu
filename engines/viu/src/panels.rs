// SPDX-License-Identifier: MIT OR Apache-2.0
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelCommand {
    Show,
    Hide,
    Toggle,
    Pin,
    Unpin,
    Dock,
}

/// Reserve one logical pixel outside the scene's content, facing the work area.
pub(crate) fn inner_edge(edge: &str, rect: egui::Rect) -> (egui::Rect, egui::Rect) {
    let mut content = rect;
    let mut border = rect;
    match edge {
        "top" => {
            content.max.y -= 1.0;
            border.min.y = content.max.y;
        }
        "bottom" => {
            content.min.y += 1.0;
            border.max.y = content.min.y;
        }
        "left" => {
            content.max.x -= 1.0;
            border.min.x = content.max.x;
        }
        "right" => {
            content.min.x += 1.0;
            border.max.x = content.min.x;
        }
        _ => unreachable!("panel edge"),
    }
    (content, border)
}

#[cfg(test)]
mod tests {
    #[test]
    fn inner_border_contrast_in_all_twelve_scheme_modes() {
        for scheme in [
            design::Scheme::Ocean,
            design::Scheme::Crimson,
            design::Scheme::Stone,
            design::Scheme::Forest,
            design::Scheme::Sunset,
            design::Scheme::Mono,
        ] {
            for mode in [design::Mode::Dark, design::Mode::Light] {
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                });
                let border = design::roles::window_border(theme.dictionary(), mode);
                let panel = crate::appearance::page(&theme, false).base.surface;
                let panel = design::roles::from_bytes(crate::view::colour(panel).to_array());
                let backdrop = design::surface::shared(&theme.dictionary().colours, mode).1;
                let on_panel = design::roles::ratio(border, panel);
                let on_backdrop = design::roles::ratio(border, backdrop);
                println!(
                    "PANEL_EDGE {scheme:?} {mode:?} border={:?} panel={on_panel:.6} backdrop={on_backdrop:.6}",
                    border.to_srgba8()
                );
                assert!((2.50..=2.52).contains(&on_panel));
                assert!((2.50..=2.52).contains(&on_backdrop));
            }
        }
    }

    #[test]
    fn inner_edges_reserve_exactly_one_logical_pixel_without_content_overlap() {
        let rect = egui::Rect::from_min_size(egui::pos2(7.0, 11.0), egui::vec2(400.0, 80.0));
        for edge in ["top", "bottom", "left", "right"] {
            let (content, border) = super::inner_edge(edge, rect);
            assert_eq!(content.union(border), rect);
            assert_eq!(content.area() + border.area(), rect.area());
            if edge == "top" || edge == "bottom" {
                assert_eq!(border.height(), 1.0);
                assert_eq!(border.width(), rect.width());
            } else {
                assert_eq!(border.width(), 1.0);
                assert_eq!(border.height(), rect.height());
            }
            match edge {
                "top" => assert_eq!(border.bottom(), rect.bottom()),
                "bottom" => assert_eq!(border.top(), rect.top()),
                "left" => assert_eq!(border.right(), rect.right()),
                "right" => assert_eq!(border.left(), rect.left()),
                _ => unreachable!(),
            }
        }
    }
}
