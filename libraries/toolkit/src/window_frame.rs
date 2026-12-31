// SPDX-License-Identifier: MIT OR Apache-2.0
//! One shared frame request per native viewport, consumed after egui paints.
use egui::{Context, Id, Plugin, Ui, ViewportCommand};

#[cfg(target_os = "linux")]
mod owner;

/// Compositor decisions applied together to one native viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowFrameState {
    pub clipped: bool,
    pub square: bool,
    pub bar_hidden: bool,
}

impl WindowFrameState {
    /// Storage key for this viewport's compositor decisions.
    pub fn key(viewport: egui::ViewportId) -> Id {
        Id::unique(("toolkit.viud-frame", viewport))
    }

    pub(crate) fn of(ctx: &Context) -> Self {
        // Resolve the viewport before holding Context's data read lock. A
        // pending Bus repaint writer makes a nested Context read deadlock.
        let key = Self::key(ctx.viewport_id());
        ctx.data(|d| d.get_temp::<Self>(key)).unwrap_or_default()
    }

    fn rounded(self, ctx: &Context) -> bool {
        // egui has no tiled-edge state. A viud clip can itself be rounded.
        !self.square
            && crate::chrome::Chrome::of(ctx).decorations == design::Decorations::Client
            && ctx.input(|i| {
                !i.viewport().maximized.unwrap_or(false)
                    && !i.viewport().fullscreen.unwrap_or(false)
            })
    }
}

pub(crate) fn install(ctx: &Context) {
    #[cfg(target_os = "linux")]
    owner::install_hook(ctx);
    ctx.add_plugin(WindowFrame);
}

/// Tells the follower about input on a viewport it believes hidden.
pub(crate) fn hidden_input(ctx: &Context) {
    #[cfg(target_os = "linux")]
    owner::hidden_input(ctx);
    #[cfg(not(target_os = "linux"))]
    let _ = ctx;
}

/// The straight part of the frame's side, where content can reach its edge.
pub(crate) fn straight_side(ctx: &Context) -> egui::Rangef {
    let rect = ctx.content_rect();
    let corners = WindowFrameState::of(ctx);
    let rounded = !corners.square
        && ctx.input(|i| {
            !i.viewport().maximized.unwrap_or(false) && !i.viewport().fullscreen.unwrap_or(false)
        });
    let radius = if rounded {
        crate::chrome::Chrome::of(ctx)
            .frame
            .radius
            .min(rect.height() / 2.0)
    } else {
        0.0
    };
    egui::Rangef::new(rect.top() + radius, rect.bottom() - radius)
}

// Its only caller is the shadow module, compiled with the `shadow` feature.
#[cfg(any(test, all(target_os = "linux", feature = "shadow")))]
pub(crate) fn radius(ctx: &Context, frame: design::frame::Frame) -> f32 {
    let key = Id::unique(("egui-wgpu.transparent", ctx.viewport_id()));
    if WindowFrameState::of(ctx).rounded(ctx) && ctx.data(|d| d.get_temp::<bool>(key)) == Some(true)
    {
        frame.radius
    } else {
        0.0
    }
}

struct WindowFrame;
impl Plugin for WindowFrame {
    fn debug_name(&self) -> &'static str {
        "Native window frame"
    }
    fn on_end_pass(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx();
        let viewport = ctx.viewport_id();
        let chrome = crate::chrome::Chrome::of(ctx);
        let frame = chrome.frame;
        let [r, g, b, _] = chrome.palette.chrome.to_srgba_unmultiplied();
        let fill = egui::Color32::from_rgb(r, g, b).to_normalized_gamma_f32();
        let focused = ctx.input(|i| i.viewport().focused.unwrap_or(i.focused));
        let scale = ctx.input(|i| i.viewport().native_pixels_per_point.unwrap_or(1.0));
        let corners = WindowFrameState::of(ctx);
        let active = corners.rounded(ctx);
        // Winit applies viewport commands after the native frame plugins.
        // A second transparency hint would erase the root's precise region.
        let wayland = ctx.data(|d| d.get_temp::<bool>(Id::unique("toolkit.wayland"))) == Some(true);
        if !wayland || viewport != egui::ViewportId::ROOT {
            let transparent = !wayland || active;
            let init = Id::unique(("toolkit.transparent", viewport));
            if ctx.data(|d| d.get_temp::<bool>(init)) != Some(transparent) {
                ctx.send_viewport_cmd(ViewportCommand::Transparent(transparent));
                ctx.data_mut(|d| d.insert_temp(init, transparent));
            }
        }
        let self_mask = !corners.clipped && !corners.square;
        ctx.data_mut(|d| d.insert_temp(Id::unique(("egui-wgpu.window-mask", viewport)), self_mask));
        let client = chrome.decorations == design::Decorations::Client
            && !ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let key = Id::unique(("egui-wgpu.window-frame", viewport));
        let request = if client {
            (
                if active { frame.radius * scale } else { 0.0 },
                if frame.border_width > 0.0 {
                    (frame.border_width * scale).round().max(1.0)
                } else {
                    0.0
                },
                if focused {
                    frame.border_focused
                } else {
                    frame.border_unfocused
                },
                fill,
            )
        } else {
            (0.0_f32, 0.0_f32, [0.0_f32; 4], fill)
        };
        ctx.data_mut(|d| d.insert_temp(key, request));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_region_survives_the_first_viewport_commands() {
        let ctx = Context::default();
        crate::install(&ctx, &crate::Theme::embedded());
        install(&ctx);
        ctx.data_mut(|d| d.insert_temp(Id::unique("toolkit.wayland"), true));
        let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
        output.textures_delta.clear();
        for command in &output.viewport_output[&egui::ViewportId::ROOT].commands {
            assert!(!matches!(command, ViewportCommand::Transparent(_)));
        }
    }

    #[test]
    fn native_outline_request_uses_panel_border_and_quarter_step_after_focus_changes() {
        for scheme in design::Scheme::REVISION_ONE {
            for mode in design::Mode::ALL {
                let theme = crate::Theme::for_context(design::DesignContext {
                    scheme,
                    mode,
                    ..Default::default()
                })
                .framed(design::Decorations::Client, design::CaptionSide::Auto);
                let ctx = Context::default();
                crate::install(&ctx, &theme);
                install(&ctx);
                let roles = crate::style::roles(&theme);
                let border = roles.panel("border").unwrap();
                for focused in [true, false, true] {
                    let mut input = egui::RawInput::default();
                    input
                        .viewports
                        .get_mut(&egui::ViewportId::ROOT)
                        .unwrap()
                        .focused = Some(focused);
                    let output = ctx.run_ui(input, |_| {});
                    output.drop_without_applying_deltas();
                    let key = Id::unique(("egui-wgpu.window-frame", egui::ViewportId::ROOT));
                    let request = ctx
                        .data(|d| d.get_temp::<(f32, f32, [f32; 4], [f32; 4])>(key))
                        .unwrap();
                    let expected = if focused {
                        border
                    } else {
                        design::roles::gamma(roles.colour("surface").unwrap(), border, 0.25)
                    };
                    assert_eq!(
                        request.2.map(|v| (v * 255.0).round() as u8),
                        expected.to_srgba8()
                    );
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn independent_viewports_keep_independent_corner_owners() {
        let ctx = Context::default();
        crate::install(
            &ctx,
            &crate::Theme::embedded()
                .framed(design::Decorations::Client, design::CaptionSide::Auto),
        );
        install(&ctx);
        let child = egui::ViewportId::from_hash_of("corner-child");
        for (viewport, clipped) in [(egui::ViewportId::ROOT, true), (child, false)] {
            let corners = WindowFrameState {
                clipped,
                square: clipped,
                ..Default::default()
            };
            ctx.data_mut(|d| d.insert_temp(WindowFrameState::key(viewport), corners));
        }
        for (viewport, mask) in [(egui::ViewportId::ROOT, false), (child, true)] {
            let mut input = egui::RawInput {
                viewport_id: viewport,
                ..Default::default()
            };
            input.viewports.insert(child, egui::ViewportInfo::default());
            let mut output = ctx.run_ui(input, |_| {});
            output.textures_delta.clear();
            let key = Id::unique(("egui-wgpu.window-frame", viewport));
            let request = ctx
                .data(|d| d.get_temp::<(f32, f32, [f32; 4], [f32; 4])>(key))
                .unwrap();
            assert_eq!(request.0 > 0.0, mask);
            assert_eq!(
                ctx.data(|d| d.get_temp::<bool>(Id::unique(("egui-wgpu.window-mask", viewport)))),
                Some(mask)
            );
        }
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn applied_viud_owner_skips_mask_and_release_restores_it() {
        let ctx = Context::default();
        let theme = crate::Theme::embedded()
            .framed(design::Decorations::Client, design::CaptionSide::Auto)
            .with_band(design::title_band::Settings {
                style: design::WindowStyle::Win11,
                ..Default::default()
            });
        crate::install(&ctx, &theme);
        install(&ctx);
        let root = egui::ViewportId::ROOT;
        let frame = crate::chrome::Chrome::of(&ctx).frame;
        assert!(frame.radius > 0.0);
        assert!(WindowFrameState::of(&ctx).rounded(&ctx)); // No viud row.
        ctx.data_mut(|d| d.insert_temp(Id::unique(("egui-wgpu.transparent", root)), true));
        for (clipped, square) in [(true, false), (true, true), (true, false), (false, false)] {
            ctx.data_mut(|d| {
                d.insert_temp(
                    WindowFrameState::key(root),
                    WindowFrameState {
                        clipped,
                        square,
                        ..Default::default()
                    },
                )
            });
            ctx.run_ui(egui::RawInput::default(), |_| {})
                .drop_without_applying_deltas();
            let expected = if square { 0.0 } else { frame.radius };
            assert_eq!(radius(&ctx, frame), expected, "shadow");
            // The native pass uses one physical radius for fill and border.
            let key = Id::unique(("egui-wgpu.window-frame", root));
            let request = ctx
                .data(|d| d.get_temp::<(f32, f32, [f32; 4], [f32; 4])>(key))
                .unwrap();
            assert_eq!(request.0, expected, "frame and border");
            assert!(request.1 > 0.0, "the border remains");
            assert_eq!(
                ctx.data(|d| d.get_temp::<bool>(Id::unique(("egui-wgpu.window-mask", root)))),
                Some(!clipped)
            );
        }
    }
    #[test]
    fn frame_requests_follow_state_and_alpha_support_without_a_compositor() {
        let ctx = Context::default();
        crate::install(
            &ctx,
            &crate::Theme::embedded()
                .framed(design::Decorations::Client, design::CaptionSide::Auto),
        );
        install(&ctx);
        let alpha = Id::unique(("egui-wgpu.transparent", egui::ViewportId::ROOT));
        let request = Id::unique(("egui-wgpu.window-frame", egui::ViewportId::ROOT));
        let frame = crate::chrome::Chrome::of(&ctx).frame;
        assert_eq!(radius(&ctx, frame), 0.0);
        ctx.data_mut(|d| d.insert_temp(alpha, true));
        for (maximized, fullscreen, expected) in [
            (false, false, true),
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let mut input = egui::RawInput::default();
            let root = input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap();
            root.maximized = Some(maximized);
            root.fullscreen = Some(fullscreen);
            let mut output = ctx.run_ui(input, |_| {});
            output.textures_delta.clear();
            let value = ctx
                .data_mut(|d| d.remove_temp::<(f32, f32, [f32; 4], [f32; 4])>(request))
                .unwrap();
            assert_eq!(value.0 > 0.0, expected);
            assert_eq!(radius(&ctx, frame) > 0.0, expected);
            let [r, g, b, _] = crate::chrome::Chrome::of(&ctx)
                .palette
                .chrome
                .to_srgba_unmultiplied();
            assert_eq!(
                value.3,
                egui::Color32::from_rgb(r, g, b).to_normalized_gamma_f32()
            );
            assert_eq!(value.3[3], 1.0);
        }
    }
}
