use super::*;

fn device(process: &process::Process, x: i32, y: i32) {
    fs::write(
        process.root.join("record-input"),
        format!("device-motion:{x}:{y}"),
    )
    .unwrap();
    thread::sleep(Duration::from_millis(100));
}

fn focus(bus: &Bus) -> Value {
    bus.call("comp.props.get", json!({"path":"focus.keyboard"}))
}

fn order(bus: &Bus) -> Vec<Value> {
    bus.call("comp.windows.list", json!({}))["windows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["id"].clone())
        .collect()
}

#[test]
#[cfg_attr(
    not(feature = "compositor-fixtures"),
    ignore = "requires compositor fixtures"
)]
fn pointer_focus_dwell_is_sloppy_and_never_raises() {
    if !process::record_available() {
        return;
    }
    let bus = Bus::start("pointer-focus-dwell");
    let mut process = process::spawn_preferences("pointer-focus-dwell", &bus.url, json!({}));
    bus.ready();
    let mut b = Pattern::named(connect(&mut process), "focus-b", false);
    b.wait_callback(0);
    let br = bus.window_for("focus-b", &mut [&mut b]);
    bus.call(
        "comp.window.place",
        place_args(&br, json!({"x":100,"y":100})),
    );
    let mut a = Pattern::named(connect(&mut process), "focus-a", false);
    a.wait_callback(0);
    let ar = bus.window_for("focus-a", &mut [&mut a, &mut b]);
    bus.call(
        "comp.window.place",
        place_args(&ar, json!({"x":200,"y":120})),
    );
    pump_patterns(&mut [&mut a, &mut b]);
    bus.call("comp.window.focus", place_args(&ar, json!({"raise":true})));
    let before = order(&bus);
    device(&process, 120, 140);
    device(&process, 10, 10);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(focus(&bus), ar["id"], "leaving before dwell must cancel");
    device(&process, 121, 141);
    thread::sleep(Duration::from_millis(350));
    assert_eq!(focus(&bus), br["id"], "physical enter must focus B");
    assert_eq!(order(&bus), before, "pointer enter raised B");
    device(&process, 11, 11);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(focus(&bus), br["id"], "background must retain sloppy focus");
}
