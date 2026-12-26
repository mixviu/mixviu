// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::{Arc, Weak, atomic::AtomicBool};

use decor::{ChromePart, ChromeStyle, ChromeTheme, ResizeEdge, title_bar};
use dispatcher::wayland::xdg::decoration::mode;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use model::environment::preference::base;
use smithay::backend::renderer::pixman::PixmanRenderer;
use smithay::desktop::Window;
use smithay::reexports::wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode;
use smithay::utils::{Rectangle, Size};
use smithay::xwayland::{X11Surface, xwm::Atoms};
use testkit::Harness;
use wayland_client::protocol::wl_surface::WlSurface;

fn window(h: &Harness, surface: &WlSurface) -> Window {
    world::comp::window_for_handle(
        h.comp(),
        h.wire.inner.all_world_spaces(),
        &h.handle_of(surface),
    )
    .unwrap()
}

fn configure(h: &mut Harness, surface: &WlSurface, window: &Window, requested: Mode) {
    mode::configure(window.toplevel().unwrap(), Some(requested));
    h.roundtrip();
    h.client.commit(surface);
    h.roundtrip();
}

fn check_frame(window: &Window) {
    use smithay::backend::renderer::element::Element;
    use smithay::utils::{Logical, Physical};

    let mut renderer = PixmanRenderer::new().unwrap();
    let size = Size::<i32, Logical>::from((300, 200));
    let mut painted = |scale, content: Rectangle<i32, Physical>, clip| {
        decor::render::elements(
            &mut renderer,
            window,
            false,
            content,
            size,
            scale,
            clip,
            decor::render::Pass::Presented,
            1.0,
        )
    };
    for stop in 4..=12 {
        let scale = f64::from(stop) / 4.0;
        let pixels = |n| (f64::from(n) * scale).round() as i32;
        let content = Rectangle::new(
            (pixels(640 - size.w), pixels(480 - size.h)).into(),
            (pixels(size.w), pixels(size.h)).into(),
        );
        let clip = Rectangle::from_size((pixels(660), pixels(500)).into());
        title_bar::set_person(window, false);
        assert_eq!(title_bar::state(window), "hidden");
        assert!(decor::window::decorated(window));
        let hidden = decor::window::extents(window).unwrap();
        let hidden_paint = painted(scale, content, clip);
        assert!(!hidden_paint.front.is_empty(), "the outline remains");
        assert!(!hidden_paint.back.is_empty(), "the shadow remains");
        assert!(hidden_paint.clip.is_none(), "square content needs no clip");
        assert_eq!(hidden_paint.outline_radius, 0.0);
        assert_eq!(hidden_paint.shadow_radius, 0.0);
        assert!(decor::window::clips_content(window, false));
        // With no rounded clip, measure the frame by its outline.
        let hidden_frame = hidden_paint
            .front
            .iter()
            .map(|piece| piece.geometry(1.0.into()))
            .reduce(Rectangle::merge)
            .unwrap();
        let hit = decor::window::hit(window, (150.0, -f64::from(hidden.top) - 1.0), size)
            .expect("invisible top resize band");
        assert_eq!(hit.part, ChromePart::Resize(ResizeEdge::Top));

        title_bar::set_person(window, true);
        let shown = decor::window::extents(window).unwrap();
        let shown_paint = painted(scale, content, clip);
        assert!(shown_paint.front.len() > hidden_paint.front.len());
        let rounded = shown_paint.clip.unwrap();
        let radius = decor::window::installed()
            .unwrap()
            .deco
            .metrics
            .corner_radius;
        assert!(radius > 0.0);
        assert_eq!(rounded.radius, radius * scale as f32);
        assert_eq!(shown_paint.outline_radius, rounded.radius);
        assert_eq!(shown_paint.shadow_radius, rounded.radius);
        let shown_clip = rounded.rect;
        let band = (f64::from(shown.top) * scale).round() as i32
            - (f64::from(hidden.top) * scale).round() as i32;
        assert!(band > 0);
        assert_eq!(shown_clip.loc.y + band, hidden_frame.loc.y, "scale {scale}");
        assert_eq!(
            shown_clip.size.h,
            hidden_frame.size.h + band,
            "scale {scale}"
        );
        assert_eq!(shown_clip.loc.x, hidden_frame.loc.x);
        assert_eq!(shown_clip.size.w, hidden_frame.size.w);
    }
}

#[test]
fn floating_csd_corners_follow_the_title_bar_choice() {
    for clip_floating in [true, false] {
        check_floating_csd_corners(clip_floating);
    }
}

fn check_floating_csd_corners(clip_floating: bool) {
    use comp_model::request::WindowOp;
    use serde_json::Value;

    let mut theme = ChromeTheme::from_source(ChromeStyle::Win11, None);
    let radius = theme.deco.metrics.corner_radius;
    assert!(radius > 0.0);
    theme.clip_floating = clip_floating;
    decor::window::install(theme);
    decor::window::menu_services(["term".into()].into_iter().collect());
    let mut renderer = PixmanRenderer::new().unwrap();
    for (app, follows) in [("mix.term", true), ("org.example.Other", false)] {
        let mut h = Harness::new();
        let (surface, _, top) = h.mapped_toplevel(300, 200);
        top.set_app_id(app.into());
        h.roundtrip();
        let w = window(&h, &surface);
        configure(&mut h, &surface, &w, Mode::ClientSide);
        let id = h
            .comp()
            .registry
            .id_for_handle(&h.handle_of(&surface))
            .unwrap();
        let generation = h.comp().registry.get(id).unwrap().generation();
        let mut lp = h.policy_loop();
        std::mem::swap(&mut h.wire.inner.comp, &mut lp.inner.comp);

        assert!(!decor::window::content_corners(&w, false).square);
        for show in [false, true] {
            let (rc, reply) = policy_host::control::window(
                &mut lp,
                &WindowOp::Decorations {
                    id: id.0,
                    generation,
                    show,
                    remember: false,
                },
            )
            .unwrap()
            .into_wire();
            let reply: Value = serde_json::from_str(&reply).unwrap();
            let square = follows && !show;
            if follows {
                assert_eq!(rc, 0, "{reply}");
                assert_eq!(reply["title_bar"], if square { "hidden" } else { "shown" });
            } else {
                assert_eq!(rc, 10, "{reply}");
                assert_eq!(reply["error"], "title_bar_unavailable");
                assert_eq!(title_bar::state(&w), "client");
            }
            let corners = decor::window::content_corners(&w, false);
            assert_eq!(corners.square, square, "{app} show={show}");
            assert_eq!(
                decor::window::clips_content(&w, false),
                square || clip_floating,
                "{app} show={show} clip_floating={clip_floating}",
            );
            assert!(decor::window::extents(&w).is_none(), "CSD keeps its frame");
            let painted = decor::render::elements(
                &mut renderer,
                &w,
                false,
                Rectangle::new((20, 20).into(), (300, 200).into()),
                (300, 200).into(),
                1.0,
                Rectangle::from_size((400, 300).into()),
                decor::render::Pass::Presented,
                1.0,
            );
            assert_eq!(
                painted.clip.map(|clip| clip.radius),
                (clip_floating && !square).then_some(radius),
                "{app} show={show} clip_floating={clip_floating}",
            );
            assert_eq!(painted.outline_radius, if square { 0.0 } else { radius });
        }
    }
}

#[test]
fn title_bar_eligibility_geometry_and_app_memory() {
    let mut h = Harness::new();
    let original = base::load();
    decor::window::install(ChromeTheme::from_source(ChromeStyle::Win11, None));
    let client = (
        "This app draws its own title bar",
        "viud draws no title bar here, so it cannot hide or show one; if the app has a 'use system title bar' setting, turn it on and reopen the window. Super+drag still moves it.",
    );
    let (surface, xdg, top) = h.mapped_toplevel(300, 200);
    let w = window(&h, &surface);
    assert_eq!(title_bar::validate(&w, false, false), Err(client));
    configure(&mut h, &surface, &w, Mode::ClientSide);
    assert_eq!(title_bar::state(&w), "client");
    assert_eq!(title_bar::validate(&w, false, false), Err(client));
    decor::window::menu_services(std::collections::BTreeSet::from(["term".into()]));
    top.set_app_id("dev.mixos.term".into());
    h.roundtrip();
    assert_eq!(title_bar::validate(&w, false, false), Ok(None));
    title_bar::set_person(&w, false);
    assert_eq!(title_bar::state(&w), "hidden");
    assert_eq!(title_bar::reason(&w), Some("person"));
    assert!(!decor::window::decorated(&w));
    top.set_app_id(String::new());
    h.roundtrip();
    configure(&mut h, &surface, &w, Mode::ServerSide);
    assert_eq!(
        title_bar::validate(&w, true, false),
        Err((
            "This window has no app name",
            "omit remember to change this window only"
        ))
    );
    let origin = h.wire.inner.space.state.element_location(&w).unwrap();
    let configures = h.client.state.configures;
    protocols::window::ident::set_keyboard_focused(w.toplevel().unwrap().wl_surface(), true);
    check_frame(&w);
    h.roundtrip();
    assert!(mode::server_side(w.toplevel().unwrap()));
    assert_eq!(h.client.state.configures, configures);
    assert_eq!(h.wire.inner.space.state.element_location(&w), Some(origin));

    let disabled = base::Preference {
        decorations_ssd: false,
        ..base::load()
    };
    base::save(&disabled).unwrap();
    assert_eq!(
        title_bar::validate(&w, false, false),
        Err((
            "Title bars are off for all windows",
            "the decorations_ssd preference is off (decoration.enabled in the comp snapshot); turn it on and reopen the window, it applies to windows opened afterwards",
        ))
    );
    base::save(&original).unwrap();
    mode::destroyed(w.toplevel().unwrap());
    assert_eq!(title_bar::validate(&w, true, false), Err(client));
    assert_eq!(title_bar::choices(&w).person, Some(true));
    top.set_app_id("dev.mixos.term".into());
    h.roundtrip();
    configure(&mut h, &surface, &w, Mode::ClientSide);
    assert_eq!(
        title_bar::validate(&w, true, false),
        Ok(Some("mix.term".into()))
    );
    title_bar::remember("mix.term", true).unwrap();
    assert_eq!(title_bar::state(&w), "shown", "person overrides the app");
    top.destroy();
    xdg.destroy();
    surface.destroy();
    h.roundtrip();
    let saved =
        policy_host::remember::capture_windows(h.comp(), h.wire.inner.all_world_spaces(), &[]);
    assert_eq!(saved, serde_json::json!({}));
    policy_host::remember::store(saved).unwrap();
    assert!(base::title_bar_hidden_apps().contains("mix.term"));
    let (surface, _, top) = h.mapped_toplevel(300, 200);
    top.set_app_id("mix.term".into());
    h.roundtrip();
    let reopened = window(&h, &surface);
    configure(&mut h, &surface, &reopened, Mode::ClientSide);
    assert_eq!(title_bar::state(&reopened), "hidden");
    assert_eq!(title_bar::reason(&reopened), Some("app"));
    assert!(!decor::window::decorated(&reopened));
    title_bar::remember("mix.term", false).unwrap();
    assert_eq!(title_bar::state(&reopened), "client");
    configure(&mut h, &surface, &reopened, Mode::ServerSide);
    assert_eq!(title_bar::state(&reopened), "shown");
    assert!(base::title_bar_hidden_apps().is_empty());

    // An over-long app id is refused for the app memory with a hint; the
    // window-only choice still works, and the longest kept id is accepted.
    top.set_app_id("a".repeat(base::TITLE_BAR_APP_MAX_BYTES + 1));
    h.roundtrip();
    for show in [false, true] {
        assert_eq!(
            title_bar::validate(&reopened, true, show),
            Err(title_bar::APP_TOO_LONG)
        );
    }
    assert_eq!(title_bar::validate(&reopened, false, false), Ok(None));
    let longest = "a".repeat(base::TITLE_BAR_APP_MAX_BYTES);
    top.set_app_id(longest.clone());
    h.roundtrip();
    assert_eq!(
        title_bar::validate(&reopened, true, false),
        Ok(Some(longest))
    );

    // The X11 policy uses the live Motif hints, with no xdg-decoration mode.
    // SAFETY: Atoms stores only u32 ids and this fixture has no X11 connection.
    let atoms: Atoms = unsafe { std::mem::zeroed() };
    let x11 = X11Surface::new(
        None,
        2,
        false,
        Weak::new(),
        atoms,
        None,
        Rectangle::new((0, 0).into(), (300, 200).into()),
        Arc::new(AtomicBool::new(false)),
    );
    x11.set_wl_surface_offline(Some(reopened.toplevel().unwrap().wl_surface().clone()));
    let xwindow = Window::new_x11_window(x11.clone());
    check_frame(&xwindow);
    x11.set_motif_hints_offline([1 << 1, 0, 0, 0, 0]);
    assert_eq!(title_bar::validate(&xwindow, false, false), Err(client));
}
