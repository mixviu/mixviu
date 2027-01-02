// SPDX-License-Identifier: MIT OR Apache-2.0
use egui::{Context, RawInput, Rect, pos2, vec2};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use viu::{
    runtime::{Program, Runtime},
    view::SceneView,
    window_frame::WindowFrame,
};

const SCENE: &str = "---\nscene: 1\nname: test\ncitizen: test\n---\n```mix\n{root:{widget:\"column\",children:[]}}\n```\n";
const GROUPS: [&str; 4] = ["gold-menu", "gold-title", "gold-toolbar", "gold-captions"];
const ROUNDING_STEP: f32 = egui::emath::GUI_ROUNDING;
const CAPTIONS: [&str; 3] = ["minimize", "maximize", "close"];
const MENUS: [&str; 6] = ["File", "Edit", "Search", "View", "Tabs", "Help"];
const ICONS: [(&str, &str); 5] = [
    ("file.save", "save"),
    ("help.macros", "scroll-text"),
    ("view.search", "search"),
    ("help.keys", "keyboard"),
    ("view.mode", "moon"),
];

fn view(menu: bool, count: usize) -> SceneView {
    let toolbar: Vec<_> = ICONS[ICONS.len() - count..]
        .iter()
        .map(|(id, icon)| json!({"id":id,"label":id,"icon":icon,"enabled":true}))
        .collect();
    let menus: Vec<_> = MENUS
        .into_iter()
        .filter(|_| menu)
        .map(|label| {
            json!({"id":format!("menu-{label}"),"label":label,"enabled":true,
            "children":[{"id":label,"label":label,"enabled":true}]})
        })
        .collect();
    let options =
        json!({"icon":"file-text","title":"MixViu Editor","menus":menus,"toolbar":toolbar});
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime.load(Program {
        path: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("mix/frame-width-test.mix"),
        source: format!(
            "$frame=require(\"gold-frame.mix\");$model=$frame.apply({{}},{options});send \"viu-local\" \"scenes.model\" body={{generation:viu_context().generation,value:$model}}"
        ),
        scene: "test".into(),
        citizen: "test".into(),
    }).unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    let done = runtime.try_completion().unwrap();
    assert!(done.error.is_none(), "{:?}", done.error);
    viu::gold_frame::mount(SCENE, done.model.unwrap()).unwrap()
}

fn context(text_scale: f64) -> Context {
    context_with(text_scale, 1.0, "left")
}

fn context_with(text_scale: f64, density: f64, menu_side: &str) -> Context {
    let ctx = Context::default();
    let theme = toolkit::session_look::theme(&settings::model::Appearance {
        scheme: "studio".into(),
        menu_side: menu_side.into(),
        ..Default::default()
    })
    .unwrap()
    .with_ui(settings::model::CommonUi {
        text_scale,
        density,
        ..Default::default()
    });
    viu::appearance::install_theme(&ctx, &theme).unwrap();
    ctx
}

fn draw(
    ctx: &Context,
    view: &mut SceneView,
    frame: &mut WindowFrame,
    width: u32,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(width as f32, 240.0),
            )),
            events,
            ..Default::default()
        },
        |ui| {
            frame.show_scene_frame(ui, "MixViu Editor", &json!({"window.decorations":"csd"}));
            view.set_slots(std::collections::BTreeMap::from([(
                "window.header.content".into(),
                frame.geometry["window.header.content"],
            )]))
            .unwrap();
            view.show(ui);
            frame.finish_captions(ui, view.allocated_region("gold-captions"));
        },
    )
}

fn icon_rects(view: &SceneView) -> impl Iterator<Item = (&'static str, Rect)> {
    ICONS.iter().filter_map(|&(id, _)| {
        view.geometry
            .get(&format!("gold-toolbar.command.{id}"))
            .copied()
            .map(|rect| (id, rect))
    })
}

fn caption_rects(frame: &WindowFrame) -> [Rect; 3] {
    CAPTIONS.map(|id| frame.geometry[&format!("window.caption.{id}")])
}

#[test]
fn narrow_frames_fit_with_whole_controls() {
    // Egui uses fractional points, including when the viewport has an integer width.
    const ROUNDING: f32 = 0.01;
    for scale in [1.0, 1.5, 2.0] {
        let ctx = context(scale);
        let chrome = toolkit::chrome::Chrome::of(&ctx);
        for menu in [false, true] {
            for count in [0, 2, 5] {
                let mut view = view(menu, count);
                let mut frame = WindowFrame::default();
                for width in (240..=1000).step_by(4) {
                    draw(&ctx, &mut view, &mut frame, width, vec![]).drop_without_applying_deltas();
                    let case = format!("{width} px, scale {scale}, menu {menu}, {count} icons");
                    let band = frame.geometry["window.header.content"];
                    let groups = GROUPS.map(|id| view.allocated_region(id).unwrap());
                    for (i, rect) in groups.iter().enumerate() {
                        assert!(
                            band.expand(ROUNDING).contains_rect(*rect),
                            "{case}, {}: {rect:?} leaves {band:?}",
                            GROUPS[i]
                        );
                        for (j, other) in groups.iter().enumerate().skip(i + 1) {
                            assert!(
                                rect.intersect(*other).width() <= ROUNDING,
                                "{case}, {} {rect:?} overlaps {} {other:?}",
                                GROUPS[i],
                                GROUPS[j]
                            );
                        }
                    }
                    let drawn = view.geometry["gold-menu"];
                    assert!(
                        groups[0].expand(2.0 * ROUNDING_STEP).contains_rect(drawn),
                        "{case}, menu {drawn:?} leaves {:?}",
                        groups[0]
                    );
                    let toolbar = groups[2];
                    let icons: Vec<_> = icon_rects(&view).collect();
                    let shown = icons.len();
                    assert!(shown <= count, "{case}, unexpected toolbar icons");
                    assert!(
                        icons
                            .iter()
                            .map(|(id, _)| *id)
                            .eq(ICONS[ICONS.len() - shown..].iter().map(|&(id, _)| id)),
                        "{case}, icons must give way from the left"
                    );
                    for (id, rect) in icons {
                        assert!(
                            toolbar.expand(ROUNDING).contains_rect(rect),
                            "{case}, {id} {rect:?} leaves toolbar {toolbar:?}"
                        );
                        assert!(
                            (rect.width() - chrome.style.control as f32).abs() < ROUNDING,
                            "{case}, cut icon {id}: {rect:?}"
                        );
                    }
                    if width == 1000 {
                        assert_eq!(shown, count, "{case}, room for all icons");
                    }
                    let captions = groups[3];
                    for rect in caption_rects(&frame) {
                        assert!(
                            captions.expand(ROUNDING).contains_rect(rect),
                            "{case}, caption {rect:?} leaves {captions:?}"
                        );
                        assert!(
                            (rect.width() - captions.width() / 3.0).abs() < ROUNDING,
                            "{case}, uneven captions"
                        );
                        assert!(
                            rect.width() + ROUNDING
                                >= (chrome.style.control as f32).min(chrome.metrics.caption_width),
                            "{case}, too little space for a caption"
                        );
                        assert_eq!(rect.y_range(), band.y_range(), "{case}, cut caption");
                    }
                }
            }
        }
    }
}

/// Egui snaps a drawn rectangle to 1/32 of a point, so a group can get a
/// little less than it measured. A row that fits must still be drawn as a row.
#[test]
fn a_menu_row_with_room_is_never_replaced_by_the_button() {
    for side in ["left", "center", "right"] {
        for (scale, density) in [1.0, 1.15, 1.5]
            .into_iter()
            .flat_map(|scale| [0.85, 1.0, 1.2].map(|density| (scale, density)))
        {
            let ctx = context_with(scale, density, side);
            let mut view = view(true, 2);
            let mut frame = WindowFrame::default();
            for width in 1200..1208 {
                draw(&ctx, &mut view, &mut frame, width, vec![]).drop_without_applying_deltas();
                let measured = view.allocated_region("gold-menu").unwrap().width();
                let drawn = view.geometry["gold-menu"].width();
                assert!(
                    drawn > measured / 2.0,
                    "{width} px, scale {scale}, density {density}, menu {side}: drew {drawn} of {measured}"
                );
            }
        }
    }
}

#[test]
fn narrow_captions_respond_to_clicks() {
    let ctx = context(2.0);
    let mut view = view(true, 5);
    let mut frame = WindowFrame::default();
    let width = 240;
    draw(&ctx, &mut view, &mut frame, width, vec![]).drop_without_applying_deltas();
    for (caption, rect) in CAPTIONS.into_iter().zip(caption_rects(&frame)) {
        let pos = rect.center();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let output = draw(
            &ctx,
            &mut view,
            &mut frame,
            width,
            vec![egui::Event::PointerMoved(pos), button(true), button(false)],
        );
        let commands = &output.viewport_output[&egui::ViewportId::ROOT].commands;
        match caption {
            "close" => assert!(frame.close_requested),
            "minimize" => assert!(commands.contains(&egui::ViewportCommand::Minimized(true))),
            "maximize" => assert!(commands.contains(&egui::ViewportCommand::Maximized(true))),
            _ => unreachable!(),
        }
        output.drop_without_applying_deltas();
    }
}

#[test]
fn wide_frames_keep_the_plasma_rectangles() {
    // 32 px controls, 6 px gaps, the original 38 px title band and 46 px captions.
    // Zero and two icons have the same group allocations in these cases.
    let ctx = context(1.0);
    let chrome = toolkit::chrome::Chrome::of(&ctx);
    let mut full_menu = 0.0;
    ctx.run_ui(Default::default(), |ui| {
        let font = egui::FontId::proportional(chrome.style.body_size as f32);
        full_menu = 44.0
            + MENUS
                .iter()
                .map(|label| {
                    ui.painter()
                        .layout_no_wrap((*label).into(), font.clone(), egui::Color32::PLACEHOLDER)
                        .size()
                        .x
                        + 2.0 * chrome.metrics.menu_title_padding.x
                })
                .sum::<f32>();
    })
    .drop_without_applying_deltas();
    for menu in [false, true] {
        for count in [0, 2, 5] {
            let mut view = view(menu, count);
            let mut frame = WindowFrame::default();
            let sparse = count < 5;
            for width in [480, 600, 680, 800] {
                draw(&ctx, &mut view, &mut frame, width, vec![]).drop_without_applying_deltas();
                let menu_right = match (width, menu) {
                    (480 | 600, _) => 44.0 + 32.0,
                    (_, true) => full_menu,
                    (_, false) => 44.0,
                };
                let right = width as f32;
                let caption_left = right - 138.0;
                let toolbar_left =
                    caption_left - if sparse { 4.0 * 38.0 } else { 5.0 * 38.0 + 4.0 };
                // The same title and typeface as before. Use the full window
                // centre when it fits, otherwise centre in the remaining slot.
                let natural = 138.781_25;
                let room = toolbar_left - menu_right;
                let centre = if (right + natural) * 0.5 <= toolbar_left
                    && (right - natural) * 0.5 >= menu_right
                {
                    right * 0.5
                } else {
                    (toolbar_left + menu_right) * 0.5
                };
                let half = room.min(natural) * 0.5;
                let title = [centre - half, centre + half];
                let drawn_title = title.map(|x| (x / ROUNDING_STEP).round() * ROUNDING_STEP);
                let row = |[left, right]: [f32; 2]| {
                    // The whole bar: no rule takes a point off its height.
                    Rect::from_min_max(pos2(left, 0.0), pos2(right, 38.0))
                };
                let toolbar = row([toolbar_left, caption_left]);
                let expected = [
                    row([0.0, menu_right]),
                    row(title),
                    toolbar,
                    row([caption_left, right]),
                ];
                assert_eq!(
                    GROUPS.map(|id| view.allocated_region(id).unwrap()),
                    expected,
                    "{width}, menu {menu}, {count} icons"
                );
                assert_eq!(view.geometry["gold-menu"], row([0.0, menu_right]));
                assert_eq!(view.geometry["gold-title"], row(drawn_title));
                assert_eq!(view.geometry["gold-toolbar"], toolbar);
                assert_eq!(
                    caption_rects(&frame),
                    [
                        row([right - 138.0, right - 92.0]),
                        row([right - 92.0, right - 46.0]),
                        row([right - 46.0, right]),
                    ]
                );
                let icons: Vec<_> = icon_rects(&view).map(|(_, rect)| rect).collect();
                let expected_icons: Vec<_> = (0..count)
                    .rev()
                    .map(|n| {
                        let right = caption_left - 4.0 - 38.0 * n as f32;
                        Rect::from_min_max(pos2(right - 32.0, 3.0), pos2(right, 35.0))
                    })
                    .collect();
                assert_eq!(icons, expected_icons);
            }
        }
    }
}
