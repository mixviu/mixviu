// SPDX-License-Identifier: MIT OR Apache-2.0
//! Shared native window controls. The compositor retains movement, resize,
//! focus and presentation authority; this sends the usual viewport commands.
use egui::{Rect, Ui, ViewportCommand as Command, pos2, vec2};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Root close runs through the app's Mix policy, with the native drive reply.
/// Named viewports keep the drive layer's ownership and argument validation.
pub(crate) fn root_close_reply(
    ctx: &egui::Context,
    app: &str,
    command: &str,
    args: &Value,
) -> Option<Value> {
    if command != format!("{app}.window")
        || args["action"] != "close"
        || args.get("viewport").is_some()
    {
        return None;
    }
    let mut body = toolkit::drive::window_state(ctx);
    body["requested"] = json!("close");
    Some(body)
}

/// Viewport commands request another repaint, even when their value is unchanged.
pub(crate) fn set_title(ctx: &egui::Context, title: &str) {
    let key = egui::Id::unique((ctx.viewport_id(), "viu-native-title"));
    let changed = ctx.data_mut(|data| {
        let previous = data.get_temp_mut_or_default::<Option<String>>(key);
        if previous.as_deref() == Some(title) {
            false
        } else {
            *previous = Some(title.to_owned());
            true
        }
    });
    if changed {
        ctx.send_viewport_cmd(Command::Title(title.to_owned()));
    }
}

#[cfg(test)]
mod title_tests {
    #[test]
    fn scene_captions_use_the_toolkit_painter_and_keep_owner_close_policy() {
        use toolkit::titlebar::{Caption, caption_button};
        for mode in design::Mode::ALL {
            for maximized in [false, true] {
                let theme = toolkit::Theme::for_context(design::DesignContext {
                    scheme: design::Scheme::Crimson,
                    mode,
                    ..Default::default()
                });
                let render = |shared: bool| {
                    let ctx = egui::Context::default();
                    toolkit::install(&ctx, &theme);
                    ctx.set_pixels_per_point(2.5);
                    let chrome = toolkit::chrome::Chrome::of(&ctx);
                    let mut frames = Vec::new();
                    for state in 0..4 {
                        let mut input = egui::RawInput::default();
                        input
                            .viewports
                            .get_mut(&egui::ViewportId::ROOT)
                            .unwrap()
                            .maximized = Some(maximized);
                        let pos = egui::pos2(150.0, 20.0);
                        if state > 0 {
                            input.events.push(egui::Event::PointerMoved(pos));
                        }
                        if state > 1 {
                            input.events.push(egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed: state == 2,
                                modifiers: Default::default(),
                            });
                        }
                        let mut closed = false;
                        let mut output = ctx.run_ui(input, |ui| {
                            let area = egui::Rect::from_min_size(
                                egui::Pos2::ZERO,
                                egui::vec2(180.0, 40.0),
                            );
                            if shared {
                                for (i, caption) in
                                    [Caption::Minimize, Caption::Maximize, Caption::Close]
                                        .into_iter()
                                        .enumerate()
                                {
                                    closed |= caption_button(
                                        ui,
                                        egui::Rect::from_min_size(
                                            egui::pos2(i as f32 * 60.0, 0.0),
                                            egui::vec2(60.0, 40.0),
                                        ),
                                        caption,
                                        &chrome,
                                    );
                                }
                            } else {
                                closed = super::caption_controls(ui, area, false, "test").0;
                            }
                        });
                        assert_eq!(closed, state == 3);
                        assert!(
                            !output
                                .viewport_output
                                .values()
                                .any(|v| v.commands.contains(&egui::ViewportCommand::Close))
                        );
                        frames.push(output.shapes.clone());
                        output.textures_delta.clear();
                    }
                    frames
                };
                assert_eq!(render(false), render(true), "{mode:?}/{maximized}");
            }
        }
    }

    #[test]
    fn frame_report_uses_the_window_resolution_for_each_session() {
        use design::{ActionsPlace, RequestedDecorations, decorations::*};
        for (wayland, desktop, protocol, actions) in [
            (true, "Mix", Some(true), ActionsPlace::Row),
            (true, "KDE", Some(true), ActionsPlace::Row),
            (true, "KDE", Some(false), ActionsPlace::Row),
            (false, "KDE", None, ActionsPlace::Row),
            (true, "KDE", Some(true), ActionsPlace::Titlebar),
        ] {
            let resolver = std::sync::Arc::new(Resolver::new(
                move || SessionFacts {
                    wayland,
                    desktops: desktop.into(),
                    decoration_global: protocol,
                },
                || None,
                |_| {},
            ));
            with_resolver(resolver.clone(), || {
                let expected =
                    resolver.resolve_with_actions(None, RequestedDecorations::Auto, actions);
                let ctx = egui::Context::default();
                let mut frame = super::WindowFrame::default();
                ctx.run_ui(Default::default(), |ui| {
                    frame.show_scene_frame(
                        ui,
                        "prefs",
                        &serde_json::json!({
                            "window.decorations":"auto", "window.actions_place":actions.name()
                        }),
                    );
                })
                .drop_without_applying_deltas();
                let report = frame.changed_outcome().unwrap();
                assert_eq!(report["decorations"], expected.mode.name());
                assert_eq!(report["decorations_reason"], expected.reason);
                assert_eq!(report["backend"], if wayland { "wayland" } else { "x11" });
                assert_eq!(report["desktop"], desktop);
                assert_eq!(report["decoration_protocol"], serde_json::json!(protocol));
                assert_eq!(report["actions_place"], actions.name());
                assert!(frame.changed_outcome().is_none());
                frame.rearm_outcome();
                assert_eq!(frame.changed_outcome(), Some(report));
                assert!(frame.changed_outcome().is_none());
            });
        }
    }
    #[test]
    fn root_close_keeps_native_readback_and_named_viewports_keep_drive_ownership() {
        let ctx = egui::Context::default();
        let output = ctx.run_ui(Default::default(), |ui| {
            let mut expected = toolkit::drive::window_state(ui.ctx());
            expected["requested"] = serde_json::json!("close");
            assert_eq!(
                super::root_close_reply(
                    ui.ctx(),
                    "term",
                    "term.window",
                    &serde_json::json!({"action":"close"}),
                ),
                Some(expected),
            );
            for (command, args) in [
                (
                    "term.window",
                    serde_json::json!({"action":"close","viewport":"macro-editor"}),
                ),
                (
                    "term.window",
                    serde_json::json!({"action":"close","viewport":null}),
                ),
                (
                    "term.window",
                    serde_json::json!({"action":"close","viewport":7}),
                ),
                ("term.window", serde_json::json!({"action":"minimize"})),
                ("other.window", serde_json::json!({"action":"close"})),
            ] {
                assert!(super::root_close_reply(ui.ctx(), "term", command, &args).is_none());
            }
        });
        output.drop_without_applying_deltas();
    }

    #[test]
    fn stable_native_title_does_not_rearm_idle_frames_and_changes_are_delivered() {
        let ctx = egui::Context::default();
        for (title, expected) in [
            ("Terminal", true),
            ("Terminal", false),
            ("Renamed", true),
            ("Renamed", false),
            ("Terminal", true),
        ] {
            let output = ctx.run_ui(Default::default(), |ui| super::set_title(ui.ctx(), title));
            let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
            assert_eq!(
                commands
                    .iter()
                    .filter(|cmd| matches!(cmd, egui::ViewportCommand::Title(_)))
                    .count(),
                usize::from(expected)
            );
            if expected {
                assert!(commands.iter().any(
                    |cmd| matches!(cmd, egui::ViewportCommand::Title(value) if value == title)
                ));
            }
            output.drop_without_applying_deltas();
        }
    }
}

pub fn is_client(settings: &Value) -> bool {
    design::decorations::resolve_with_actions(
        settings["window.decorations"]
            .as_str()
            .and_then(design::RequestedDecorations::from_name),
        design::RequestedDecorations::default(),
        design::ActionsPlace::resolve(settings["window.actions_place"].as_str().unwrap_or("row")),
    )
    .mode
        == design::Decorations::Client
}
pub fn client_of(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<bool>(egui::Id::unique("viu-window-client")))
        .unwrap_or(true)
}
pub fn request_menu(ctx: &egui::Context, position: Option<egui::Pos2>) {
    if !client_of(ctx) {
        eprintln!("INFO window menu refused: window uses server decorations");
        return;
    }
    toolkit::titlebar::request_window_menu(ctx, position);
}

#[cfg(test)]
mod menu_tests {
    use std::{
        sync::{Arc, mpsc},
        thread,
        time::Duration,
    };

    fn menu_frame(operation: impl FnOnce(&egui::Context) + Send + 'static) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        thread::spawn(move || {
            let resolver = design::decorations::Resolver::new(
                || design::decorations::SessionFacts {
                    wayland: true,
                    desktops: "example".into(),
                    decoration_global: None,
                },
                || None,
                |_| {},
            );
            design::decorations::with_resolver(Arc::new(resolver), || {
                let ctx = egui::Context::default();
                let mut operation = Some(operation);
                let output = ctx.run_ui(Default::default(), |ui| {
                    if let Some(operation) = operation.take() {
                        ui.ctx().data_mut(|d| {
                            d.insert_temp(egui::Id::unique("viu-window-client"), true)
                        });
                        assert!(super::client_of(ui.ctx()));
                        assert!(design::decorations::is_wayland());
                        started_tx.send(()).unwrap();
                        operation(ui.ctx());
                    }
                });
                output.drop_without_applying_deltas();
            });
            let _ = tx.send(());
        });
        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("menu frame did not start");
        rx
    }

    #[test]
    fn request_menu_returns_and_stores_position_in_current_viewport() {
        let rx = menu_frame(|ctx| {
            let position = egui::pos2(37.0, 53.0);
            super::request_menu(ctx, Some(position));
            let id = egui::Id::unique(("eframe.window-menu", ctx.viewport_id()));
            assert_eq!(ctx.data(|d| d.get_temp::<egui::Pos2>(id)), Some(position));
        });
        rx.recv_timeout(Duration::from_secs(2))
            .expect("request_menu did not return successfully");
    }

    #[test]
    fn nested_viewport_read_negative_control_times_out() {
        let rx = menu_frame(|ctx| {
            // Deliberately restore the old read-in-write: the watchdog must
            // reject it before egui's ten-second debug detector fires.
            // This deliberately detached control retains its Context until
            // epaint's detector panics (about ten seconds in debug builds).
            // A later detector message in this binary's log is expected.
            ctx.data_mut(|d| {
                d.insert_temp(
                    egui::Id::unique(("eframe.window-menu", ctx.viewport_id())),
                    egui::pos2(37.0, 53.0),
                )
            });
        });
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
    }
}

#[derive(Clone, Copy)]
pub struct Metrics {
    pub height: f32,
    pub caption_width: f32,
    pub caption_glyph: f32,
    pub title_size: f32,
    pub resize_edge: f32,
    pub resize_corner: f32,
}
impl Metrics {
    pub fn of(ctx: &egui::Context) -> Self {
        ctx.data(|d| d.get_temp::<Self>(egui::Id::unique("viu-window-metrics")))
            .unwrap_or(Self {
                height: toolkit::chrome::Chrome::of(ctx).style.title_bar_height as f32,
                caption_width: 36.0,
                caption_glyph: 14.0,
                title_size: 14.0,
                resize_edge: 4.0,
                resize_corner: 12.0,
            })
    }
}

#[derive(Default)]
pub struct WindowFrame {
    outcome: Value,
    reported: Value,
    caption_alignment: design::title_band::Alignment,
    server: Option<bool>,
    client: bool,
    pub geometry: BTreeMap<String, Rect>,
    /// The owner persists/cancels work and acknowledges automation before
    /// closing its native viewport.
    pub close_requested: bool,
}
impl WindowFrame {
    /// Return each actual frame outcome once, without resolving it again.
    pub fn changed_outcome(&mut self) -> Option<Value> {
        if self.outcome == self.reported {
            return None;
        }
        self.reported = self.outcome.clone();
        Some(self.outcome.clone())
    }
    /// A refused runtime delivery must be retried even when the frame is stable.
    pub fn rearm_outcome(&mut self) {
        self.reported = Value::Null;
    }
    /// A scene-authored header reserves and draws its own caption group. Keep
    /// the full band available so its title centres on the window, and avoid
    /// inheriting the parent Ui's inter-widget gap before application content.
    pub fn show_scene_frame(&mut self, ui: &mut Ui, title: &str, settings: &Value) {
        let gap = ui.spacing().item_spacing.y;
        ui.spacing_mut().item_spacing.y = 0.0;
        self.show_with_chrome(ui, title, settings, true, true);
        ui.spacing_mut().item_spacing.y = gap;
    }
    /// Match a viewport created with decorations disabled, without issuing a
    /// redundant native decoration transition on its first frame.
    pub fn undecorated() -> Self {
        Self {
            server: Some(false),
            ..Default::default()
        }
    }
    /// Describe the controls actually drawn by this adapter. Requested hosted
    /// actions remain in the application row until native hosting is wired.
    pub fn form(&self, settings: &Value, service: Option<&str>) -> Value {
        json!({
            "place":settings["window.actions_place"].as_str().unwrap_or("row"),
            "effective":"row","hosted":false,"service":service,
            "title_align":design::TitleAlign::resolve(settings["window.title_align"].as_str().unwrap_or("auto")).alignment(design::WindowStyle::resolve(settings["window.style"].as_str().unwrap_or("mac")).title_alignment()).name(),
            "actions_align":design::ActionsAlign::resolve(settings["window.actions_align"].as_str().unwrap_or("right")).name(),
            "menu_side":design::MenuSide::resolve(settings["window.menu_side"].as_str().unwrap_or("left")).name(),
            "caption_side":settings["window.caption_side"].as_str().filter(|v|["left","center","right"].contains(v)).unwrap_or("right"),
            "requested":{"title_align":settings["window.title_align"].as_str().unwrap_or("auto"),"caption_side":settings["window.caption_side"].as_str().unwrap_or("auto")},
            "decorations":if self.client {"csd"}else{"ssd"},
            "bar":{"revision":0,"items":[]}
        })
    }
    pub fn show(&mut self, ui: &mut Ui, title: &str, settings: &Value) {
        self.show_with_header(ui, title, settings, false);
    }
    pub fn show_with_header(&mut self, ui: &mut Ui, title: &str, settings: &Value, header: bool) {
        self.show_with_chrome(ui, title, settings, header, false);
    }
    pub fn show_with_chrome(
        &mut self,
        ui: &mut Ui,
        title: &str,
        settings: &Value,
        header: bool,
        scene_captions: bool,
    ) {
        self.geometry.clear();
        self.close_requested = false;
        let caption_align = design::CaptionSide::resolve(
            settings["window.caption_side"].as_str().unwrap_or("auto"),
        )
        .alignment(design::title_band::Alignment::Right);
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::unique("viu-caption-alignment"), caption_align));
        let requested = settings["window.decorations"]
            .as_str()
            .and_then(design::RequestedDecorations::from_name);
        let actions = design::ActionsPlace::resolve(
            settings["window.actions_place"].as_str().unwrap_or("row"),
        );
        let resolved = design::decorations::resolve_with_actions(
            requested,
            design::RequestedDecorations::default(),
            actions,
        );
        self.client = resolved.mode == design::Decorations::Client;
        let facts = design::decorations::session_facts();
        self.outcome = json!({
            "decorations": resolved.mode.name(), "decorations_reason": resolved.reason,
            "backend": facts.as_ref().map(|f| if f.wayland {"wayland"} else {"x11"}),
            "desktop": facts.as_ref().map(|f| &f.desktops),
            "decoration_protocol": facts.as_ref().and_then(|f| f.decoration_global),
            "actions_place": actions.name()
        });
        let server = !self.client;
        if self.server != Some(server) {
            ui.ctx().send_viewport_cmd(Command::Decorations(server));
            self.server = Some(server);
        }
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::unique("viu-window-client"), self.client));
        if toolkit::titlebar::hidden(ui.ctx()) || (!self.client && !header) {
            toolkit::titlebar::hosting::band(ui.ctx(), 0.0);
            return;
        }
        if !self.client
            && header
            && toolkit::menu::form(ui.ctx())["hosted"] == true
            && toolkit::titlebar::hosting::hosted(ui.ctx())
        {
            toolkit::titlebar::hosting::band(ui.ctx(), 0.0);
            return;
        }
        let metrics = Metrics::of(ui.ctx());
        use egui::emath::GuiRounding;

        let height = metrics.height.round_ui();
        toolkit::titlebar::hosting::band(ui.ctx(), if self.client { height } else { 0.0 });
        let gap = ui.spacing().item_spacing.y;
        ui.spacing_mut().item_spacing.y = 0.0;
        let (band, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), height), egui::Sense::hover());
        ui.spacing_mut().item_spacing.y = gap;
        ui.painter().rect_filled(
            band,
            0.0,
            crate::appearance::colour(ui.ctx(), "chrome").unwrap_or(ui.visuals().panel_fill),
        );
        let border = if settings["window.header_seamless"] == true {
            0.0
        } else {
            ui.visuals().widgets.noninteractive.bg_stroke.width
        };
        if border > 0.0 {
            ui.painter().hline(
                band.x_range(),
                band.bottom() - 0.5,
                ui.visuals().widgets.noninteractive.bg_stroke,
            );
        }
        if !self.client {
            self.geometry.insert("window.header".into(), band);
            let mut content = band;
            content.max.y -= border;
            self.geometry
                .insert("window.header.content".into(), content);
            return;
        }
        let alignment = design::CaptionSide::resolve(
            settings["window.caption_side"].as_str().unwrap_or("auto"),
        )
        .alignment(
            toolkit::chrome::Chrome::of(ui.ctx())
                .captions
                .alignment(design::title_band::Alignment::Right),
        );
        self.caption_alignment = alignment;
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::unique("viu-caption-alignment"), alignment));
        let left = alignment == design::title_band::Alignment::Left;
        let caption_width = metrics.caption_width;
        let controls = Rect::from_min_size(
            pos2(
                match alignment {
                    design::title_band::Alignment::Left => band.left(),
                    design::title_band::Alignment::Center => band.center().x - 1.5 * caption_width,
                    design::title_band::Alignment::Right => band.right() - 3.0 * caption_width,
                },
                band.top(),
            ),
            vec2(3.0 * caption_width, (height - border).max(0.0)),
        );
        self.geometry.insert("window.captions".into(), controls);
        let drag = if scene_captions {
            band
        } else {
            Rect::from_min_max(
                pos2(
                    if left { controls.right() } else { band.left() },
                    band.top(),
                ),
                pos2(
                    if left { band.right() } else { controls.left() },
                    band.bottom(),
                ),
            )
        };
        self.geometry.insert("window.title".into(), drag);
        if header {
            self.geometry.insert("window.header".into(), drag);
            let mut content = drag;
            content.max.y -= border;
            self.geometry
                .insert("window.header.content".into(), content);
        }
        let response = ui.interact(
            drag,
            ui.scope_id().with("viu-window-drag"),
            // For the pointer only: no key works it, so Tab must not stop here.
            egui::Sense::CLICK | egui::Sense::DRAG,
        );
        let maximized = ui.input(|i| i.viewport().maximized.unwrap_or(false));
        if response.secondary_clicked() {
            request_menu(ui.ctx(), response.interact_pointer_pos());
        } else if response.double_clicked_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(Command::Maximized(!maximized));
        } else if response.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(Command::StartDrag);
        }
        let font = crate::fonts::emphasis(
            ui.ctx(),
            egui::FontId::new(metrics.title_size, egui::FontFamily::Proportional),
        );
        let title = crate::elide::fit(ui, title, &font, (drag.width() - 24.0).max(0.0));
        if !header {
            ui.painter_at(drag).text(
                drag.center(),
                egui::Align2::CENTER_CENTER,
                title,
                font,
                ui.visuals().text_color(),
            );
        }
        if !scene_captions {
            let (close, geometry) = caption_controls(ui, controls, left, "window");
            self.close_requested = close;
            self.geometry.extend(geometry);
        }
    }
    /// Paint captions after a scene-authored header, preserving the full band
    /// for the shared layout solver while keeping native controls on top.
    pub fn finish_captions(&mut self, ui: &mut Ui, reserved: Option<Rect>) {
        if let Some(mut area) = self.geometry.get("window.captions").copied() {
            if let Some(rect) = reserved {
                area.min.x = rect.min.x;
                area.max.x = rect.max.x;
            }
            self.geometry.insert("window.captions".into(), area);
            let (close, geometry) = caption_controls(
                ui,
                area,
                self.caption_alignment == design::title_band::Alignment::Left,
                "window",
            );
            self.close_requested |= close;
            self.geometry.extend(geometry);
        }
    }
    fn resizable(&self, ui: &Ui) -> bool {
        self.client
            && !ui.input(|i| {
                i.viewport().maximized.unwrap_or(false) || i.viewport().fullscreen.unwrap_or(false)
            })
    }

    /// Register these before the body so a scrollbar takes a direct hit over a resize zone.
    pub fn content_edges(&mut self, ui: &mut Ui) {
        self.edge_zones(ui, true);
    }

    pub fn edges(&mut self, ui: &mut Ui) {
        self.edge_zones(ui, false);
    }

    fn edge_zones(&mut self, ui: &mut Ui, content: bool) {
        // Resize hit zones only. toolkit's native frame hook paints the whole
        // outline using design::roles::Roles::window_outline, as viud does.
        if !self.resizable(ui) {
            return;
        }
        let metrics = Metrics::of(ui.ctx());
        let r = ui.ctx().content_rect();
        let e = metrics.resize_edge;
        let c = metrics.resize_corner;
        use egui::ResizeDirection as D;
        for (name, direction, rect) in [
            ("nw", D::NorthWest, Rect::from_min_size(r.min, vec2(c, c))),
            (
                "ne",
                D::NorthEast,
                Rect::from_min_size(pos2(r.right() - e, r.top()), vec2(e, c)),
            ),
            (
                "sw",
                D::SouthWest,
                Rect::from_min_size(pos2(r.left(), r.bottom() - e), vec2(c, e)),
            ),
            (
                "se",
                D::SouthEast,
                Rect::from_min_size(r.max - vec2(e, c), vec2(e, c)),
            ),
            (
                "se-bottom",
                D::SouthEast,
                Rect::from_min_size(r.max - vec2(c, e), vec2(c - e, e)),
            ),
            (
                "n",
                D::North,
                Rect::from_min_max(
                    pos2(r.left() + c, r.top()),
                    pos2(r.right() - e, r.top() + e),
                ),
            ),
            (
                "s",
                D::South,
                Rect::from_min_max(
                    pos2(r.left() + c, r.bottom() - e),
                    pos2(r.right() - c, r.bottom()),
                ),
            ),
            (
                "w",
                D::West,
                Rect::from_min_max(
                    pos2(r.left(), r.top() + c),
                    pos2(r.left() + e, r.bottom() - e),
                ),
            ),
            (
                "e",
                D::East,
                Rect::from_min_max(
                    pos2(r.right() - e, r.top() + c),
                    pos2(r.right(), r.bottom() - c),
                ),
            ),
        ] {
            let beside_content = !matches!(direction, D::NorthWest | D::North | D::West);
            if content != beside_content {
                continue;
            }
            self.geometry.insert(format!("window.resize.{name}"), rect);
            let response = ui.interact(
                rect,
                ui.scope_id().with(("viu-resize", name)),
                // Not `Sense::drag()`, which also takes the keyboard focus.
                egui::Sense::DRAG,
            );
            // Same cursors as toolkit's resize zones, so an edge is findable.
            let cursor = match direction {
                D::NorthWest => egui::CursorIcon::ResizeNorthWest,
                D::NorthEast => egui::CursorIcon::ResizeNorthEast,
                D::SouthWest => egui::CursorIcon::ResizeSouthWest,
                D::SouthEast => egui::CursorIcon::ResizeSouthEast,
                D::North => egui::CursorIcon::ResizeNorth,
                D::South => egui::CursorIcon::ResizeSouth,
                D::West => egui::CursorIcon::ResizeWest,
                D::East => egui::CursorIcon::ResizeEast,
            };
            let response = response.on_hover_cursor(cursor);
            if response.drag_started_by(egui::PointerButton::Primary) {
                ui.ctx().send_viewport_cmd(Command::BeginResize(direction));
            }
        }
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;
    use egui::{CursorIcon, Event, PointerButton, RawInput, ResizeDirection, ScrollArea};

    /// The resize zones and the title band have no name, no ring and no keys.
    /// A focus on one of them is a focus the person cannot see or use.
    #[test]
    fn tab_and_shift_tab_stay_on_the_controls_of_a_resizable_window() {
        let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(480.0, 240.0));
        for (modifiers, presses) in [(egui::Modifiers::SHIFT, 5), (egui::Modifiers::NONE, 5)] {
            let ctx = egui::Context::default();
            let settings = json!({"window.decorations": "client"});
            let mut frame = WindowFrame::undecorated();
            let mut names = [egui::Id::NULL; 3];
            let mut draw = |events: Vec<Event>, first: bool| {
                ctx.run_ui(
                    RawInput {
                        screen_rect: Some(rect),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        frame.show(ui, "Preferences", &settings);
                        frame.content_edges(ui);
                        for (name, label) in names.iter_mut().zip(["Search", "Size", "Reset"]) {
                            *name = ui.button(label).id;
                        }
                        if first {
                            ui.memory_mut(|memory| memory.request_focus(names[0]));
                        }
                        frame.edges(ui);
                    },
                )
                .drop_without_applying_deltas();
                (ctx.memory(|memory| memory.focused()), names)
            };
            draw(vec![], true);
            for press in 1..=presses {
                draw(
                    vec![Event::Key {
                        key: egui::Key::Tab,
                        physical_key: None,
                        pressed: true,
                        repeat: false,
                        modifiers,
                    }],
                    false,
                );
                // Going back past the first control settles one frame later.
                let (focused, names) = draw(vec![], false);
                let at = if modifiers.shift {
                    (3 * presses - press) % 3
                } else {
                    press % 3
                };
                assert_eq!(focused, Some(names[at]), "{modifiers:?}, press {press}");
            }
            assert!(
                frame.geometry.contains_key("window.resize.ne"),
                "the window must have its resize zones in this test"
            );
        }
    }

    #[test]
    fn scrollbar_in_east_zone_drags_and_clear_edge_resizes_at_full_content_size() {
        let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(240.0, 180.0));
        for scrollable in [true, false] {
            let ctx = egui::Context::default();
            ctx.global_style_mut(|style| {
                style.spacing.scroll = egui::style::ScrollStyle::solid();
                style.spacing.scroll.bar_width = 12.0;
                style.spacing.scroll.bar_inner_margin = 0.0;
                style.spacing.scroll.bar_outer_margin = 0.0;
            });
            let mut frame = WindowFrame {
                client: true,
                ..Default::default()
            };
            let mut offset = 0.0;
            let mut draw = |events| {
                ctx.run_ui(
                    RawInput {
                        screen_rect: Some(rect),
                        events,
                        ..Default::default()
                    },
                    |ui| {
                        frame.content_edges(ui);
                        assert_eq!(ui.available_rect_before_wrap(), rect);
                        assert_eq!(ui.clip_rect(), rect);
                        if scrollable {
                            let scroll = ScrollArea::vertical()
                                .scroll_bar_visibility(
                                    egui::scroll_area::ScrollBarVisibility::AlwaysVisible,
                                )
                                .auto_shrink(false)
                                .show(ui, |ui| ui.set_min_height(900.0));
                            offset = scroll.state.clamped_offset().y;
                        }
                        frame.edges(ui);
                    },
                )
            };
            let press = pos2(rect.right() - 2.0, if scrollable { 26.0 } else { 80.0 });
            let moved = press + vec2(0.0, 36.0);
            let mut resized = false;
            for (index, events) in [
                vec![],
                vec![Event::PointerMoved(press)],
                vec![Event::PointerButton {
                    pos: press,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                }],
                vec![Event::PointerMoved(moved)],
                vec![Event::PointerButton {
                    pos: moved,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                }],
            ]
            .into_iter()
            .enumerate()
            {
                let out = draw(events);
                if !scrollable && index == 1 {
                    assert_eq!(out.platform_output.cursor_icon, CursorIcon::ResizeEast);
                }
                resized |= out.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .iter()
                    .any(|cmd| matches!(cmd, Command::BeginResize(ResizeDirection::East)));
                out.drop_without_applying_deltas();
            }
            assert!(frame.geometry["window.resize.e"].contains(press));
            assert_eq!(resized, !scrollable);
            if scrollable {
                assert!(
                    offset > 0.0,
                    "the scrollbar must drag from inside the resize zone"
                );
            }
        }
    }
}

/// Shared native caption control. Closing is an owner intent; minimise and
/// maximise use the existing native viewport commands.
pub fn caption_controls(
    ui: &mut Ui,
    area: Rect,
    left: bool,
    id: &str,
) -> (bool, BTreeMap<String, Rect>) {
    use toolkit::titlebar::{Caption, caption_button};
    let chrome = toolkit::chrome::Chrome::of(ui.ctx());
    let mut close_requested = false;
    let mut geometry = BTreeMap::new();
    let captions = if left {
        [
            ("close", Caption::Close),
            ("minimize", Caption::Minimize),
            ("maximize", Caption::Maximize),
        ]
    } else {
        [
            ("minimize", Caption::Minimize),
            ("maximize", Caption::Maximize),
            ("close", Caption::Close),
        ]
    };
    ui.push_id(("viu-caption", id), |ui| {
        for (i, (name, caption)) in captions.into_iter().enumerate() {
            let width = area.width() / 3.0;
            let rect = Rect::from_min_size(
                pos2(area.left() + i as f32 * width, area.top()),
                vec2(width, area.height()),
            );
            geometry.insert(format!("{id}.caption.{name}"), rect);
            close_requested |= caption_button(ui, rect, caption, &chrome);
        }
    });
    (close_requested, geometry)
}

/// Apply an admitted native window intent. The owner handles close after its
/// own persistence, cancellation and reply-delivery rules.
pub fn apply_control(ctx: &egui::Context, action: &str) -> Result<bool, String> {
    match action {
        "close" => return Ok(true),
        "minimize" => ctx.send_viewport_cmd(Command::Minimized(true)),
        "toggle-maximize" => ctx.send_viewport_cmd(Command::Maximized(
            !ctx.input(|i| i.viewport().maximized.unwrap_or(false)),
        )),
        _ => return Err("unknown native window control".into()),
    }
    Ok(false)
}

#[cfg(test)]
mod caption_stroke_tests {
    #[test]
    fn settings_repaint_caption_pixels_in_every_style() {
        use egui_kittest::Harness;
        for style in std::iter::once(None)
            .chain(design::Style::ALL.iter().map(|s| Some(s.name().to_owned())))
        {
            for maximized in [false, true] {
                let appearance = settings::model::Appearance {
                    scheme: "breeze".into(),
                    style: style.clone(),
                    ..Default::default()
                };
                let initial = toolkit::session_look::theme(&appearance).unwrap();
                let mut h = Harness::builder()
                    .with_context_setup(move |ctx| toolkit::install(ctx, &initial))
                    .with_size(egui::vec2(180.0, 40.0))
                    .with_pixels_per_point(2.5)
                    .wgpu()
                    .build_ui_state(
                        move |ui, appearance| {
                            let theme = toolkit::session_look::theme(appearance).unwrap();
                            if toolkit::icons::stroke_of(ui.ctx())
                                != toolkit::icons::stroke_width(&theme)
                            {
                                toolkit::install(ui.ctx(), &theme);
                            }
                            let chrome = toolkit::chrome::Chrome::of(ui.ctx());
                            if appearance.icon_stroke.is_none() {
                                assert_eq!(
                                    toolkit::icons::caption_stroke(
                                        ui.ctx(),
                                        chrome.style.hairline_width as f32
                                    ),
                                    chrome.style.hairline_width as f32
                                );
                            }
                            super::caption_controls(
                                ui,
                                egui::Rect::from_min_size(
                                    egui::Pos2::ZERO,
                                    egui::vec2(180.0, 40.0),
                                ),
                                false,
                                "test",
                            );
                        },
                        appearance,
                    );
                h.input_mut()
                    .viewports
                    .get_mut(&egui::ViewportId::ROOT)
                    .unwrap()
                    .maximized = Some(maximized);
                h.run();
                let baseline = h.render().unwrap();
                h.state_mut().icon_stroke = Some(1.5);
                h.run();
                assert_eq!(baseline, h.render().unwrap(), "{style:?}");
                h.state_mut().icon_stroke = Some(2.5);
                h.run();
                let heavy = h.render().unwrap();
                for i in 0..3 {
                    assert_ne!(
                        image::imageops::crop_imm(&baseline, i * 150, 0, 150, 100).to_image(),
                        image::imageops::crop_imm(&heavy, i * 150, 0, 150, 100).to_image(),
                        "{style:?} caption {i}"
                    );
                }
                h.state_mut().icon_stroke = None;
                h.run();
                assert_eq!(baseline, h.render().unwrap());
            }
        }
    }
}
