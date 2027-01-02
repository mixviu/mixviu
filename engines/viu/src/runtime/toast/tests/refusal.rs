// SPDX-License-Identifier: MIT OR Apache-2.0
//! Feed an invalid length after store validation to exercise host refusal.
use super::*;

fn draw(program: &mut impl LayerProgram, ctx: &egui::Context) {
    let info = SurfaceInfo {
        output: Some("test".into()),
        width: 400,
        height: 132,
        scale: 1.0,
    };
    ctx.run_ui(Default::default(), |ui| program.show(ui, &info))
        .drop_without_applying_deltas();
}

fn change_look(state: &Shared) -> Arc<appearance::Look> {
    let look = appearance::fixture("light", 1.5);
    let mut state = state.lock().unwrap();
    state.look = Some(look.clone());
    state.look_revision += 1;
    look
}

fn padding(tree: &mut scene::ResolvedScene, bad: bool) {
    let size = if bad {
        "design.missing"
    } else {
        "design.space_sm"
    };
    tree.nodes["root"]
        .ports
        .insert("padding".into(), json!(size));
}

#[test]
fn panel_keeps_look_after_refused_content() {
    let mut state = State::new();
    let source = include_str!("../../../../../../share/scenes/topbar/scene.mix");
    load(&mut state, source);
    state.bus_connected = Some(true);
    let mut panel = Program {
        edge: "top".into(),
        state: Arc::new(Mutex::new(state)),
        send: tokio::sync::mpsc::unbounded_channel().0,
        views: BTreeMap::new(),
        last: BTreeMap::new(),
        cold: false,
        cold_frame: false,
        surface_origins: BTreeMap::new(),
    };
    let ctx = egui::Context::default();
    panel.setup(&ctx);
    draw(&mut panel, &ctx);
    let first = panel.views["test"].view.revision();
    let look = change_look(&panel.state);
    let replace = |panel: &Program, bad| {
        let mut state = panel.state.lock().unwrap();
        state.bus_connected = Some(false);
        let entry = state.store.scenes.get_mut(TOPBAR_SCENE).unwrap();
        entry.revision += 1;
        padding(&mut entry.tree, bad);
    };
    replace(&panel, true);
    draw(&mut panel, &ctx);
    let attempts = panel.views["test"].view.attempts;
    for _ in 0..3 {
        draw(&mut panel, &ctx);
    }
    let refused = &panel.views["test"];
    let kept = Arc::ptr_eq(&refused.view.theme(), &look.theme);
    let pending = (
        refused.view.revision(),
        refused.projection,
        panel.last["test"].1,
    );
    let repeated = refused.view.attempts - attempts;
    replace(&panel, false);
    draw(&mut panel, &ctx);
    let good = &panel.views["test"];
    assert_eq!(good.view.revision(), first + 2);
    assert!(
        Arc::ptr_eq(&good.view.theme(), &look.theme),
        "lost panel look"
    );
    assert!(good.projection);
    assert!(kept);
    assert_eq!(pending, (first, false, first));
    assert_eq!(repeated, 0);
}

#[test]
fn toast_keeps_look_after_refused_content() {
    let mut toast = program(864);
    let ctx = egui::Context::default();
    toast.setup(&ctx);
    show_question(&mut toast.state.lock().unwrap(), 7);
    let mut card = content(&toast.state.lock().unwrap(), "test").unwrap();
    card.size.1 = 132;
    let first = card.content.revision;
    let mut replace = |toast: &mut ToastProgram, revision, bad| {
        let draft = Arc::make_mut(&mut card.content);
        draft.revision = revision;
        padding(&mut draft.tree, bad);
        card.natural_height = if revision == first { 100 } else { 200 };
        toast.handovers.entry("test".into()).or_default().card = Some(card.clone());
        draw(toast, &ctx);
    };
    replace(&mut toast, first, false);
    let look = change_look(&toast.state);
    replace(&mut toast, first + 1, true);
    let attempts = toast.views["test"].view.attempts;
    for _ in 0..3 {
        draw(&mut toast, &ctx);
    }
    let refused = &toast.views["test"];
    let kept = Arc::ptr_eq(&refused.view.theme(), &look.theme);
    let pending = (refused.view.revision(), refused.projection);
    let repeated = refused.view.attempts - attempts;
    replace(&mut toast, first + 2, false);
    let good = &toast.views["test"];
    assert_eq!(good.view.revision(), first + 2);
    assert!(
        Arc::ptr_eq(&good.view.theme(), &look.theme),
        "lost toast look"
    );
    assert_eq!(good.projection, Some("t_text"));
    assert!(kept);
    assert_eq!(pending, (first, None));
    assert_eq!(repeated, 0);
}
