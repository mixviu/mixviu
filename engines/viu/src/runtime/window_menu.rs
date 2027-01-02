// SPDX-License-Identifier: MIT OR Apache-2.0
//! An anchored menu seat with no panel mode, page or reservation.
use super::*;
use comp_model::observation::{PLACEMENT_REQUESTED_TOPIC_SUFFIX, WINDOW_MENU_LAYER};
use comp_model::request::{APP_MENU_STRING_BYTES, app_menu_action_id, app_menu_control};
use scene::evaluator::{Compiled, DEFAULT_EVALUATOR, Limits};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{OnceLock, Weak};
use toolkit::menu::{self, Entry, Menu, Row};

const SOURCE: &str = include_str!("window_menu.mx");

fn policy() -> &'static (Arc<dyn Compiled>, Arc<dyn Compiled>) {
    static POLICY: OnceLock<(Arc<dyn Compiled>, Arc<dyn Compiled>)> = OnceLock::new();
    POLICY.get_or_init(|| {
        let (root, workspace) = SOURCE.split_once("\n\n").expect("window menu policy");
        (
            DEFAULT_EVALUATOR.compile(root).expect("window menu rows"),
            DEFAULT_EVALUATOR
                .compile(workspace)
                .expect("workspace menu row"),
        )
    })
}

#[derive(serde::Deserialize)]
struct Choice {
    label: String,
    command: Option<String>,
    index: Option<u32>,
    checked: Option<bool>,
    show: Option<bool>,
    remember: Option<bool>,
    #[serde(default)]
    workspaces: bool,
    #[serde(default)]
    app_menus: bool,
}

const APP_ROW: &str = "app-menu";
const BUDGET: Duration = Duration::from_millis(150);
const TIMEOUT: &str = "The app did not answer within 150 ms. Reopen the window menu to retry.";
const REOPEN: &str = "Reopen the target window's menu and list its current rows.";
pub(super) const STALE: Refusal = ("The target window or menu changed", REOPEN);
pub(super) const SCENE_STALE: Refusal = (
    "The target or menu changed",
    "Reopen the menu and list its current rows.",
);
type Refusal = (&'static str, &'static str);

struct App {
    service: String,
    viewport: String,
    started: OnceLock<Instant>,
    resolved: OnceLock<(Menu, Option<&'static str>)>,
}

pub(super) struct Popup {
    bar_press: Option<BarPress>,
    serial: u64,
    picking: AtomicBool,
    open_path: Mutex<Option<Vec<String>>>,
    keys: Mutex<Vec<egui::Event>>,
    bar_hint: Option<String>,
    app: Option<App>,
    output: String,
    anchor: egui::Pos2,
    requested_ms: f64,
    target: Value,
    menu: Menu,
    actions: Vec<(String, Value)>,
    citizen: Option<String>,
}

impl Popup {
    fn from_event(model: &Value) -> Result<Self, String> {
        let (root, workspace) = policy();
        let limits = Limits {
            max_string_len: 4096,
            max_list_len: 256,
            max_map_len: 64,
            time_limit: Duration::from_millis(4),
        };
        let mut actions = Vec::new();
        let mut row = |choice: Choice| {
            let id = actions.len().to_string();
            let enabled = choice.command.is_some();
            let mut args = json!({});
            if let Some(index) = choice.index {
                args["index"] = json!(index);
            }
            if let Some(show) = choice.show {
                args["show"] = json!(show);
            }
            if let Some(remember) = choice.remember {
                args["remember"] = json!(remember);
            }
            actions.push((choice.command.unwrap_or_default(), args));
            Entry::Row(Row {
                id: Some(id.into()),
                label: choice.label,
                shortcut: None,
                enabled,
                checked: choice.checked,
                children: Vec::new(),
            })
        };
        let globals = [("model", model)];
        let choices: Vec<Choice> = serde_json::from_value(
            root.eval(&globals, &limits)
                .map_err(|error| format!("menu policy: {error:?}"))?,
        )
        .map_err(|error| format!("menu rows: {error}"))?;
        let mut entries = Vec::new();
        let mut app = None;
        for choice in choices {
            if choice.app_menus {
                let mut entry = Row::command(APP_ROW, choice.label, None, false);
                if let Some(service) = model["app"]["service"].as_str() {
                    app = Some(App {
                        service: service.into(),
                        viewport: model["app"]["viewport"].as_str().unwrap_or_default().into(),
                        started: OnceLock::new(),
                        resolved: OnceLock::new(),
                    });
                    entry.enabled = true;
                    entry.children.push(Entry::Row(Row::command(
                        "loading",
                        "Loading…",
                        None,
                        false,
                    )));
                }
                entries.push(Entry::Row(entry));
            } else if choice.workspaces {
                let mut children = Vec::new();
                let names = model["workspaces"]
                    .as_array()
                    .ok_or("missing workspace list")?;
                for (index, name) in names.iter().enumerate() {
                    let index = index + 1;
                    let item = json!({"name":name,"index":index,"number":index.to_string()});
                    let value = workspace
                        .eval(&[globals[0], ("item", &item)], &limits)
                        .map_err(|error| format!("workspace policy: {error:?}"))?;
                    let choice = serde_json::from_value(value)
                        .map_err(|error| format!("workspace row: {error}"))?;
                    children.push(row(choice));
                }
                entries.push(Entry::Row(Row::submenu(choice.label, children)));
            } else {
                entries.push(row(choice));
            }
        }
        let anchor = &model["anchor"];
        Ok(Self {
            bar_press: None,
            serial: model["serial"].as_u64().ok_or("missing menu serial")?,
            picking: AtomicBool::new(false),
            open_path: Mutex::default(),
            keys: Mutex::default(),
            bar_hint: model["title_bar_hint"]
                .as_str()
                .or_else(|| model["title_bar_reason"].as_str())
                .map(str::to_owned),
            app,
            output: anchor["output"]
                .as_str()
                .ok_or("missing anchor output")?
                .to_owned(),
            anchor: egui::pos2(
                anchor["x"].as_f64().ok_or("invalid anchor x")? as f32,
                anchor["y"].as_f64().ok_or("invalid anchor y")? as f32,
            ),
            requested_ms: model["requested_ms"]
                .as_f64()
                .ok_or("missing request time")?,
            target: json!({
                "id": model["id"].as_u64().ok_or("missing window ID")?,
                "generation": model["generation"].as_u64().ok_or("missing window generation")?,
            }),
            menu: Menu {
                title: String::new(),
                entries,
            },
            actions,
            citizen: None,
        })
    }

    fn rows(&self) -> (&Menu, Option<&'static str>) {
        match &self.app {
            None if self.citizen.is_none() => {
                (&self.menu, Some("This window has no connected Mix app."))
            }
            Some(app) => app
                .resolved
                .get()
                .map_or((&self.menu, None), |(menu, hint)| (menu, *hint)),
            _ => (&self.menu, None),
        }
    }

    fn resolve(&self, result: Result<Vec<Entry>, &'static str>) {
        let Some(app) = &self.app else { return };
        app.resolved.get_or_init(|| {
            let mut menu = self.menu.clone();
            let Some(Entry::Row(row)) = menu.entries.last_mut() else {
                unreachable!()
            };
            row.enabled = result.is_ok();
            let hint = result.as_ref().err().copied();
            row.children = result.unwrap_or_default();
            (menu, hint)
        });
    }

    fn action(&self, pick: &str) -> Option<(String, Value)> {
        let (command, args) = self.actions.get(pick.parse::<usize>().ok()?)?;
        if command.is_empty() {
            return None;
        }
        let mut target = self.target.clone();
        target.as_object_mut()?.extend(args.as_object()?.clone());
        Some((command.clone(), target))
    }

    fn dispatch(self: &Arc<Self>, comp: &str, pick: &str) -> Option<Outgoing> {
        if let Some(citizen) = &self.citizen {
            if let Some(press) = &self.bar_press {
                return Some(Outgoing::BarPick(BarPick {
                    press: press.clone(),
                    citizen: citizen.clone(),
                    command: pick.into(),
                    body: self.target.clone(),
                    physical: false,
                }));
            }
            return Some(Outgoing::Fire(
                citizen.clone(),
                pick.into(),
                self.target.clone(),
            ));
        }
        if let Some(id) = pick.strip_prefix("app:") {
            self.app.as_ref()?;
            let mut args = self.target.clone();
            args["command"] = json!(id);
            args["menu_serial"] = json!(self.serial);
            self.picking.store(true, Ordering::Release);
            return Some(Outgoing::PickApp(Arc::downgrade(self), args));
        }
        let (command, body) = self.action(pick)?;
        Some(Outgoing::Fire(comp.into(), command, body))
    }
}

// The app supplies labels and action ids only. The compositor chose the
// destination and the sole verb for these rows is the app's own execute.
fn app_entries(menus: &Value) -> Option<Vec<Entry>> {
    const MAX_STRING_BYTES: usize = 64 * 1024;
    fn display(text: &str) -> String {
        let mut out = String::new();
        for c in text.chars().filter(|c| !app_menu_control(*c)) {
            if out.len() + c.len_utf8() > APP_MENU_STRING_BYTES {
                break;
            }
            out.push(c);
        }
        out
    }
    fn rows(
        items: &Value,
        depth: usize,
        remaining: &mut usize,
        bytes: &mut usize,
    ) -> Option<Vec<Entry>> {
        if depth > 16 {
            return None;
        }
        let mut entries = Vec::new();
        for item in items.as_array()? {
            *remaining = remaining.checked_sub(1)?;
            if item["separator"] == true {
                entries.push(Entry::Separator);
                continue;
            }
            let (label, children) = if depth == 0 {
                (item["title"].as_str()?, item.get("rows"))
            } else {
                (item["label"].as_str()?, item.get("submenu"))
            };
            let (id, children) = match children {
                Some(items) => (None, rows(items, depth + 1, remaining, bytes)?),
                None => {
                    let id = item["id"].as_str().filter(|id| app_menu_action_id(id))?;
                    *bytes = bytes.checked_sub(id.len())?;
                    (Some(format!("app:{id}").into()), vec![])
                }
            };
            let label = display(label);
            let shortcut = item["shortcut"].as_str().map(display);
            *bytes = bytes.checked_sub(label.len() + shortcut.as_ref().map_or(0, String::len))?;
            entries.push(Entry::Row(Row {
                id,
                label,
                shortcut,
                enabled: item["enabled"].as_bool().unwrap_or(depth == 0),
                checked: item["checked"].as_bool(),
                children,
            }));
        }
        Some(entries)
    }
    let mut budget = 1024;
    let mut bytes = MAX_STRING_BYTES;
    let entries = rows(menus, 0, &mut budget, &mut bytes)?;
    entries
        .iter()
        .filter_map(Entry::row)
        .any(Row::is_submenu)
        .then_some(entries)
}

pub(super) async fn pick_app(
    state: &Shared,
    client: &bus::SupervisedClient,
    comp: &str,
    current: Weak<Popup>,
    args: Value,
) -> Result<(), Refusal> {
    let popup = current.upgrade().ok_or(STALE)?;
    if !is_current(state, &popup) {
        return Err(STALE);
    }
    // Leave the surface mapped until viud checks its live popup target.
    let reply = tokio::time::timeout(
        Duration::from_secs(1),
        client.call(comp, "comp.window.action", args),
    )
    .await;
    let mut shared = state.lock().unwrap();
    if shared
        .window_menu
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, &popup))
    {
        shared.window_menu = None;
        shared.wake_window_menu();
    }
    match reply {
        Ok(Ok(body)) if body["queued"] == true => Ok(()),
        Ok(_) => Err(STALE),
        Err(_) => Err((
            "The compositor did not confirm the action",
            "Check the app and reopen its window menu before trying again.",
        )),
    }
}

fn is_current(state: &Shared, popup: &Arc<Popup>) -> bool {
    state
        .lock()
        .unwrap()
        .window_menu
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, popup))
}

pub(super) async fn read(state: Shared, client: Arc<bus::SupervisedClient>, current: Weak<Popup>) {
    let Some(popup) = current.upgrade() else {
        return;
    };
    if !is_current(&state, &popup) {
        return;
    }
    let Some(app) = &popup.app else { return };
    let Some(budget) = BUDGET.checked_sub(app.started.get().unwrap().elapsed()) else {
        popup.resolve(Err(TIMEOUT));
        state.lock().unwrap().wake_window_menu();
        return;
    };
    let mut args = json!({"bar":true});
    if !app.viewport.is_empty() {
        args["viewport"] = json!(app.viewport);
    }
    let command = format!("{}.ui.menu.list", app.service);
    let result = match tokio::time::timeout(budget, client.call(&app.service, &command, args)).await
    {
        Err(_) => Err(TIMEOUT),
        Ok(Err(_)) => Err("The app is unavailable or does not support menu queries."),
        Ok(Ok(answer)) => {
            app_entries(&answer["menus"]).ok_or("The app supplied no usable menu bar.")
        }
    };
    // A replacement popup has its own state, even for the same window.
    popup.resolve(result);
    let shared = state.lock().unwrap();
    if shared
        .window_menu
        .as_ref()
        .is_some_and(|p| Arc::ptr_eq(p, &popup))
    {
        shared.wake_window_menu();
    }
}

/// Resolve paths against the visible model, never take a service or action
/// id from the caller. The opening determines the destination.
pub(super) fn drive(
    state: &Shared,
    comp: &str,
    args: &Value,
    driver: &str,
) -> Result<(Value, Option<Outgoing>), Refusal> {
    let mut shared = state.lock().unwrap();
    let popup = shared.window_menu.as_ref().ok_or((
        "No menu is open",
        "Open a panel row menu or comp.window.placement_menu first.",
    ))?;
    let (menu, hint) = popup.rows();
    let mut outgoing = None;
    let op = args["op"].as_str();
    if matches!(op, Some("open" | "pick" | "close"))
        && (args["serial"].as_u64() != Some(popup.serial) || popup.picking.load(Ordering::Acquire))
    {
        return Err(if popup.citizen.is_some() {
            SCENE_STALE
        } else {
            STALE
        });
    }
    match args["op"].as_str() {
        Some("list") => {
            let mut result = toolkit::drive::menu_list(std::slice::from_ref(menu));
            result["hint"] = json!(hint);
            result["title_bar_hint"] = json!(popup.bar_hint);
            result["target"] = popup.target.clone();
            if popup.citizen.is_some()
                && let Some(item) = result["target"].as_object_mut().unwrap().remove("item")
                && let Some(id) = item.get("id").filter(|id| id.is_string() || id.is_number())
            {
                result["target"]["item"] = id.clone();
            }
            result["serial"] = json!(popup.serial);
            return Ok((result, None));
        }
        Some("open" | "pick") => {
            let mut path = vec![menu.title.clone()];
            let mut entries = menu.entries.as_slice();
            let mut selected = None;
            for label in args["path"].as_array().ok_or((
                "Expected a path of row labels",
                "List the menu and send its row labels as an array.",
            ))? {
                let mut matches = entries
                    .iter()
                    .filter_map(Entry::row)
                    .filter(|row| label.as_str() == Some(&row.label));
                let row = matches.next().ok_or((
                    "Unknown menu row",
                    "List the menu and use a path from that reply.",
                ))?;
                if matches.next().is_some() {
                    return Err((
                        "More than one row has that label",
                        "Use the pointer to select the intended row.",
                    ));
                }
                if !row.enabled {
                    return Err((
                        "Menu row is disabled",
                        if row.id.as_deref() == Some(APP_ROW) {
                            hint.unwrap_or(REOPEN)
                        } else {
                            "List the menu and choose an enabled row."
                        },
                    ));
                }
                path.push(row.label.clone());
                entries = &row.children;
                selected = Some(row);
            }
            let row = selected.ok_or((
                "Empty path",
                "List the menu and supply at least one row label.",
            ))?;
            if args["op"] == "open" {
                if !row.is_submenu() {
                    return Err((
                        "This row has no submenu",
                        "Pick an enabled action or open a row with a submenu.",
                    ));
                }
                *popup.open_path.lock().unwrap() = Some(path);
                shared.wake_window_menu();
                return Ok((json!({"queued":true}), None));
            }
            outgoing = Some(
                row.id
                    .as_deref()
                    .and_then(|id| popup.dispatch(comp, id))
                    .ok_or((
                        "This row has no action",
                        "Open the submenu and pick an enabled action.",
                    ))?,
            );
            if let Some(Outgoing::PickApp(_, args)) = &mut outgoing {
                // The app must not take a program's pick for the person's.
                args["driver"] = json!(driver);
                return Ok((json!({"open":false}), outgoing));
            }
            match &mut outgoing {
                Some(Outgoing::BarPick(pick)) => pick.body["driver"] = json!(driver),
                Some(Outgoing::Fire(_, _, body)) if popup.citizen.is_some() => {
                    body["driver"] = json!(driver);
                }
                _ => {}
            }
        }
        Some("close") => {
            if let Some(press) = popup.bar_press.clone() {
                press.finish(&mut shared);
            }
        }
        _ => return Err(("Unknown menu operation", "Use list, open, pick or close.")),
    }
    shared.window_menu = None;
    shared.wake_window_menu();
    Ok((json!({"open":false}), outgoing))
}

#[derive(Clone)]
struct BarPress {
    key: Key,
    serial: u32,
}

impl BarPress {
    // This release is owed even if a page opens before the bar repaints.
    // A new hold cancels page_keyboard_returns, but not keyboard_releases.
    // viud still checks the opening serial and current focus.
    fn release(&self, state: &mut State) {
        if let Some(ctx) = state.contexts.get(&self.key) {
            ctx.request_repaint();
        }
        queue_release(
            &mut state.keyboard_releases,
            self.key.clone(),
            Some(self.serial),
        );
    }

    fn finish(self, state: &mut State) {
        // Like a bar click, a menu lends the keyboard to a held page.
        // Presentation checks for human focus, viud checks for a newer press.
        if !state.page_held(&self.key.0) {
            if let Some(ctx) = state.contexts.get(&self.key) {
                ctx.request_repaint();
            }
            queue_release(
                &mut state.page_keyboard_returns,
                self.key,
                Some(self.serial),
            );
        }
    }
}

pub(super) struct BarPick {
    press: BarPress,
    pub(super) citizen: String,
    command: String,
    body: Value,
    physical: bool,
}

impl BarPick {
    #[cfg(test)]
    pub(super) fn physical(&self) -> bool {
        self.physical
    }

    // The citizen may call the loader, which calls back into this shell.
    // Only a person's pick may borrow focus while the handler opens a page.
    pub(super) async fn run(self, state: Shared, client: Arc<bus::SupervisedClient>) {
        if !self.physical {
            self.press.release(&mut state.lock().unwrap());
        }
        let input = if self.physical { "physical" } else { "bus" };
        let headers = BTreeMap::from([("viu_input".into(), input.into())]);
        // Bound the whole call, including a stalled send. A late page can
        // still request autofocus through the normal grant path.
        let reply = tokio::time::timeout(
            Duration::from_millis(500),
            client.call_with_headers_raw(
                &self.citizen,
                &self.command,
                &headers,
                &self.body.to_string(),
            ),
        )
        .await;
        if self.physical {
            let mut state = state.lock().unwrap();
            if matches!(reply, Ok(Ok(_))) {
                self.press.finish(&mut state);
            } else {
                self.press.release(&mut state);
            }
        }
    }
}

// Only the opening surface forwards keys. Intercept them before egui can
// move focus or let Escape blur a field. Closing drops the receiver with
// the popup, so delayed input cannot reach a replacement.
#[derive(Default)]
pub(super) struct SceneKeys {
    popup: Weak<Popup>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    held: std::collections::HashSet<(Option<egui::Id>, egui::Key)>,
}

#[cfg(test)]
pub(super) fn assert_scene_keys_idle(ctx: &egui::Context) {
    ctx.with_plugin(|keys: &mut SceneKeys| {
        assert!(keys.popup.upgrade().is_none() && keys.held.is_empty());
    })
    .unwrap();
}

impl egui::Plugin for SceneKeys {
    fn debug_name(&self) -> &'static str {
        "panel scene menu keys"
    }

    fn input_hook(&mut self, ctx: &egui::Context, input: &mut egui::RawInput) {
        let popup = self.popup.upgrade();
        if popup.is_none() && self.held.is_empty() {
            return;
        }
        // Only the person's unambiguous input can steer the menu.
        // A button still down on another seat limits navigation to Escape.
        let personal = toolkit::layer::has_human_keyboard(ctx)
            && toolkit::drive::input_request(ctx).is_none()
            && !toolkit::layer::activation(ctx).other_action;
        let navigate = personal && !toolkit::layer::other_seat_input(ctx);
        let escape = personal && toolkit::layer::escape_serial(ctx).is_some();
        let mut keys = Vec::new();
        // Driver events appended after the layer's keys have no Wayland seat.
        let mut seats = toolkit::layer::key_seats(ctx).into_iter();
        let mut drop_text = None;
        input.events.retain(|event| {
            let seat = match event {
                egui::Event::Key { .. } | egui::Event::Text(_) => seats.next(),
                _ => None,
            };
            // A repeating Space also sends text immediately after the key.
            if drop_text.take() == Some(seat) && matches!(event, egui::Event::Text(_)) {
                return false;
            }
            if !menu::keyboard_event(event) {
                return true;
            }
            let mut accept = navigate;
            if let egui::Event::Key {
                key,
                pressed,
                repeat,
                ..
            } = event
            {
                let hold = (seat, *key);
                if !pressed {
                    // egui saw the press of a key held from before the menu,
                    // so only the release of a swallowed press is dropped.
                    return !self.held.remove(&hold);
                }
                if *repeat && popup.is_none() && self.held.contains(&hold) {
                    drop_text = Some(seat);
                    return false;
                }
                if !repeat {
                    if popup.is_some() {
                        self.held.insert(hold);
                        accept |= escape && *key == egui::Key::Escape;
                    } else {
                        // A fresh press supersedes only this seat's stale hold.
                        self.held.remove(&hold);
                    }
                }
            }
            if popup.is_none() {
                return true;
            }
            if accept
                && matches!(
                    event,
                    egui::Event::Key { pressed: true, .. } | egui::Event::Text(_)
                )
            {
                keys.push(event.clone());
            }
            false
        });
        if let Some(popup) = popup
            && !keys.is_empty()
        {
            popup.keys.lock().unwrap().extend(keys);
            if let Some(wake) = &self.wake {
                wake();
            }
        }
    }
}

/// Open the same output menu seat from a mounted scene. Commands return to
/// the scene's citizen with its original row identity and output.
pub(super) fn open_scene(
    state: &mut State,
    ctx: &egui::Context,
    source: &Key,
    anchor: egui::Pos2,
    route: &view::Route,
    entries: Vec<Entry>,
) {
    let Some(output) = state.resolve_output(Some(&source.0)) else {
        return;
    };
    let event = toolkit::layer::activation(ctx);
    let bar_press = event
        .up
        .filter(|_| {
            is_bar(&source.1)
                && toolkit::layer::pointer_keyboard(ctx)
                && !event.other_action
                && toolkit::drive::input_request(ctx).is_none()
        })
        .map(|serial| BarPress {
            key: source.clone(),
            serial,
        });
    let mut target =
        json!({"scene":route.scene,"node":route.node,"kind":"context","output":output});
    if let Some(item) = &route.item {
        target["item"] = item.clone();
    }
    // viud counts window serials up from one. Keep scene serials in the
    // upper half of the exact integer range shared by JSON and Mix.
    static SCENE_SERIAL: AtomicU64 = AtomicU64::new(1 << 52);
    let popup = Arc::new(Popup {
        bar_press,
        serial: SCENE_SERIAL.fetch_add(1, Ordering::Relaxed),
        picking: AtomicBool::new(false),
        open_path: Mutex::default(),
        keys: Mutex::default(),
        bar_hint: None,
        app: None,
        output,
        anchor,
        requested_ms: 0.0,
        target,
        menu: Menu {
            title: String::new(),
            entries,
        },
        actions: Vec::new(),
        citizen: Some(route.citizen.clone()),
    });
    ctx.with_plugin(|keys: &mut SceneKeys| {
        keys.popup = Arc::downgrade(&popup);
        keys.wake = state.window_menu_wake.clone();
    });
    state.window_menu = Some(popup);
    state.wake_window_menu();
}

/// The existing shell connection delivers this topic beside its normal command
/// loop, so settings and panel replies cannot block painting a menu.
pub(super) fn delivery(
    state: &Shared,
    comp: &str,
    topic: &str,
    command: &bus::IncomingCommand,
) -> bool {
    if command.topic() != Some(topic) {
        return false;
    }
    let publisher = command.header("broker_service");
    let origin = command.header("broker_origin");
    if publisher != Some(comp) || origin != Some("local") {
        eprintln!(
            "INFO window menu refused: topic={topic} publisher={publisher:?} origin={origin:?}"
        );
        return true;
    }
    let Ok(body) = serde_json::from_str::<Value>(&command.body) else {
        eprintln!("INFO window menu refused: invalid event JSON");
        return true;
    };
    let popup = match body["open"].as_bool() {
        Some(true) => Popup::from_event(&body).map(|popup| Some(Arc::new(popup))),
        Some(false) => Ok(None),
        None => Err("event has no open flag".into()),
    };
    match popup {
        Ok(popup) => {
            let mut shared = state.lock().unwrap();
            if popup.is_none()
                && shared.window_menu.as_ref().is_some_and(|current| {
                    current.citizen.is_some() || body["serial"].as_u64() != Some(current.serial)
                })
            {
                return true;
            }
            shared.window_menu = popup;
            shared.wake_window_menu();
        }
        Err(error) => eprintln!("INFO window menu refused: {error}"),
    }
    true
}

pub(super) fn topic(comp: &str) -> String {
    format!("{comp}.{PLACEMENT_REQUESTED_TOPIC_SUFFIX}")
}

#[derive(Default)]
struct Paint {
    popup: Weak<Popup>,
    opened: bool,
    submenu_started: Option<Instant>,
    look_revision: u64,
    top_inset: i32,
}

impl State {
    pub(super) fn wake_window_menu(&self) {
        if let Some(wake) = &self.window_menu_wake {
            wake();
        }
    }
}

struct Program {
    state: Shared,
    comp: String,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
    paint: BTreeMap<String, Paint>,
}

fn output_key(info: &SurfaceInfo) -> String {
    comp_model::snapshot::output_key(info.output.as_deref().unwrap_or_default())
}

impl LayerProgram for Program {
    fn set_waker(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.state.lock().unwrap().window_menu_wake = Some(wake);
    }

    fn setup(&mut self, ctx: &egui::Context) {
        toolkit::install(ctx, &toolkit::Theme::embedded());
    }

    fn presentation(&mut self, ctx: &egui::Context, info: &SurfaceInfo) -> LayerPresentation {
        let key = output_key(info);
        let shared = self.state.lock().unwrap();
        let paint = self.paint.entry(key.clone()).or_default();
        if paint.look_revision != shared.look_revision
            && let Some(look) = &shared.look
        {
            appearance::install(ctx, &look.theme, look.text_scale, false);
            paint.look_revision = shared.look_revision;
        }
        let visible = shared
            .window_menu
            .as_ref()
            .is_some_and(|popup| popup.output == key);
        if visible {
            let output = info.output.as_deref().unwrap_or("default");
            // This overlay ignores layer-shell reservations, including a docked bar.
            paint.top_inset = if shared
                .window_menu
                .as_ref()
                .is_some_and(|popup| popup.citizen.is_some())
            {
                0
            } else {
                shared.bar_inset(output, edges::Edge::Top, false)
            };
        }
        LayerPresentation {
            visible,
            margin: Some((paint.top_inset, 0, 0, 0)),
            ..Default::default()
        }
    }

    fn show(&mut self, ui: &mut egui::Ui, info: &SurfaceInfo) {
        let started = Instant::now();
        let key = output_key(info);
        let popup = self.state.lock().unwrap().window_menu.clone();
        let Some(popup) = popup.filter(|popup| popup.output == key) else {
            return;
        };
        if popup.picking.load(Ordering::Acquire) {
            return;
        }
        let paint = self.paint.entry(key).or_default();
        let identity = Arc::downgrade(&popup);
        let opening = !paint.popup.ptr_eq(&identity);
        if opening {
            paint.popup = identity;
            paint.opened = false;
            paint.submenu_started = None;
        }
        let before = menu::painted_levels(ui.ctx());
        let local_anchor = popup.anchor - egui::vec2(0.0, paint.top_inset as f32);
        let anchor = (local_anchor.to_vec2() / ui.ctx().zoom_factor()).to_pos2();
        let (rows, hint) = popup.rows();
        let mut tips = Vec::new();
        if let Some(hint) = &popup.bar_hint {
            tips.push(("0", hint.clone()));
        }
        if let Some(hint) = hint {
            tips.push((APP_ROW, hint.into()));
        }
        let path = popup.open_path.lock().unwrap().take();
        if popup.citizen.is_some() {
            // This layer has no keyboard. Only use the opener's events,
            // after any pending Bus expansion has reached the widget.
            ui.input_mut(|input| {
                input.events.retain(|event| !menu::keyboard_event(event));
                if input.pointer.primary_released() {
                    // A completed click wins over keys queued for this frame.
                    popup.keys.lock().unwrap().clear();
                } else if path.is_none() {
                    input.events.append(&mut popup.keys.lock().unwrap());
                }
            });
        }
        let picked = menu::with_tooltips(ui, &tips, |ui| {
            if popup.citizen.is_some() {
                let picked = menu::panel_context_at(ui, rows, anchor, opening);
                // The widget leaves events following a pick to its host.
                ui.input_mut(|input| input.events.retain(|event| !menu::keyboard_event(event)));
                picked
            } else {
                menu::context_at(ui, rows, anchor, opening)
            }
        });
        if let Some(path) = path {
            let _ = menu::open_path(ui.ctx(), &path);
        }
        if let Some(app) = &popup.app
            && app.resolved.get().is_none()
            && menu::current(ui.ctx())
                .is_some_and(|nav| nav.path.len() > 1 && nav.path[0].as_deref() == Some("App Menu"))
        {
            if app.started.set(started).is_ok() {
                let _ = self.send.send(Outgoing::ReadMenu(Arc::downgrade(&popup)));
            }
            if let Some(wait) = BUDGET.checked_sub(app.started.get().unwrap().elapsed()) {
                ui.ctx().request_repaint_after(wait);
            } else {
                popup.resolve(Err(TIMEOUT));
                ui.ctx().request_repaint();
            }
        }
        if menu::painted_levels(ui.ctx()) > 1 && before < 2 {
            paint.submenu_started = Some(started);
        }
        if !menu::is_open(ui.ctx())
            || ui.input(|i| i.events.contains(&egui::Event::WindowFocused(false)))
        {
            let mut shared = self.state.lock().unwrap();
            if shared
                .window_menu
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &popup))
            {
                let mut action = picked
                    .as_deref()
                    .and_then(|id| popup.dispatch(&self.comp, id));
                if let Some(Outgoing::BarPick(pick)) = &mut action {
                    pick.physical = !toolkit::layer::other_seat_input(ui.ctx())
                        && toolkit::drive::input_request(ui.ctx()).is_none();
                    pick.body["release_serial"] = json!(pick.press.serial);
                    shared.autofocus_events.note(
                        ui.ctx(),
                        &pick.citizen,
                        &pick.body,
                        Some(&pick.press.key),
                    );
                } else if let (Some(_), Some(citizen)) = (&picked, &popup.citizen) {
                    shared.autofocus_events.0.remove(citizen);
                } else if let Some(press) = popup.bar_press.clone() {
                    press.finish(&mut shared);
                }
                if !matches!(action, Some(Outgoing::PickApp(..))) {
                    shared.window_menu = None;
                    shared.wake_window_menu();
                }
                if let Some(action) = action {
                    let _ = self.send.send(action);
                }
            }
            ui.ctx().request_discard("dismissed window menu");
        }
    }

    fn presented(&mut self, info: &SurfaceInfo) {
        let key = output_key(info);
        let shared = self.state.lock().unwrap();
        let Some(popup) = shared
            .window_menu
            .as_ref()
            .filter(|popup| popup.output == key)
        else {
            return;
        };
        let Some(paint) = self
            .paint
            .get_mut(&key)
            .filter(|paint| paint.popup.ptr_eq(&Arc::downgrade(popup)))
        else {
            return;
        };
        if !paint.opened {
            paint.opened = true;
            if popup.citizen.is_none()
                && let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
            {
                let elapsed = now.as_secs_f64() * 1000.0 - popup.requested_ms;
                eprintln!("VIU_WINDOW_MENU_OPEN_PAINT_MS={elapsed:.3}");
            }
        }
        if let Some(started) = paint.submenu_started.take() {
            let elapsed = started.elapsed().as_secs_f64() * 1000.0;
            eprintln!("VIU_WINDOW_MENU_SUBMENU_PAINT_MS={elapsed:.3}");
        }
    }

    fn removed(&mut self, _: &egui::Context, info: &SurfaceInfo) {
        let key = output_key(info);
        self.paint.remove(&key);
        let mut shared = self.state.lock().unwrap();
        if shared
            .window_menu
            .as_ref()
            .is_some_and(|popup| popup.output == key)
        {
            eprintln!("INFO window menu dismissed: output {key} was removed");
            shared.window_menu = None;
        }
    }
}

pub(super) fn start(
    state: Shared,
    comp: String,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
) -> std::thread::JoinHandle<()> {
    let _ = policy();
    std::thread::spawn(move || {
        let options = LayerOptions {
            namespace: WINDOW_MENU_LAYER.into(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            keyboard: KeyboardInteractivity::None,
            exclusive_zone: -1,
            size: (0, 0),
            outputs: Outputs::Each,
        };
        if let Err(error) = layer::run(
            options,
            Program {
                state,
                comp,
                send,
                paint: BTreeMap::new(),
            },
        ) {
            eprintln!("viu window menu: {error}");
            std::process::exit(1);
        }
    })
}

#[cfg(test)]
pub(super) fn test_program(
    state: Shared,
    send: tokio::sync::mpsc::UnboundedSender<Outgoing>,
) -> impl LayerProgram {
    Program {
        state,
        comp: "comp".into(),
        send,
        paint: BTreeMap::new(),
    }
}

#[cfg(test)]
pub(super) use tests::painted_rows;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_model_bounds_display_strings_and_rejects_invalid_action_ids() {
        let label = format!("A\n\u{202e}{}", "é".repeat(256));
        let mut model = json!([{"title":label,"rows":[
            {"id":"open","label":label,"enabled":true,"shortcut":label}
        ]}]);
        let entries = app_entries(&model).unwrap();
        let menu = entries[0].row().unwrap();
        let row = menu.children[0].row().unwrap();
        for text in [&menu.label, &row.label, row.shortcut.as_ref().unwrap()] {
            assert_eq!(text.len(), 255);
            assert!(!text.chars().any(app_menu_control));
        }
        for id in ["a".repeat(257), "a\u{2067}b".into()] {
            model[0]["rows"][0]["id"] = json!(id);
            assert!(app_entries(&model).is_none());
        }
        model[0]["rows"][0]["id"] = json!("a".repeat(256));
        assert!(app_entries(&model).is_some());
        model[0]["rows"] = json!(vec![model[0]["rows"][0].clone(); 100]);
        assert!(app_entries(&model).is_none(), "aggregate string budget");
    }

    #[test]
    fn replacement_popup_refuses_old_serial_and_keeps_its_own_menu_model() {
        let state = Arc::new(Mutex::new(State::new()));
        let topic = topic("comp");
        let mut event = open_event(&topic, 20);
        let mut model: Value = serde_json::from_str(&event.body).unwrap();
        model["app"] = json!({"service":"example","viewport":"child"});
        event.body = model.to_string();
        assert!(delivery(&state, "comp", &topic, &event));
        let old = state.lock().unwrap().window_menu.clone().unwrap();
        model["serial"] = json!(2);
        model["generation"] = json!(4);
        event.body = model.to_string();
        assert!(delivery(&state, "comp", &topic, &event));
        old.resolve(Ok(vec![Entry::Row(Row::command("old", "Old", None, true))]));
        assert!(!is_current(&state, &old));
        event.body = json!({"open":false,"id":7,"serial":1}).to_string();
        assert!(delivery(&state, "comp", &topic, &event));
        let error = drive(
            &state,
            "comp",
            &json!({"op":"pick","serial":1,"path":["Keep above"]}),
            "local:agent",
        );
        assert!(matches!(error, Err(STALE)));
        let (list, _) = drive(&state, "comp", &json!({"op":"list"}), "local:agent").unwrap();
        assert_eq!(list["serial"], 2);
        assert_eq!(list["target"]["generation"], 4);
        assert_eq!(
            list["menus"][0]["rows"].as_array().unwrap().last().unwrap()["submenu"][0]["label"],
            "Loading…"
        );
    }

    #[tokio::test]
    async fn app_menu_reads_once_on_expansion_and_runs_only_enabled_actions() {
        use super::super::idle_bus::{Service, native, ready};
        let broker = test_broker::Broker::start();
        let _settings = Service::start(&broker, "settingsd").await;
        let (compositor, mut comp_requests, comp_forward) = native(&broker, "comp").await;
        let actions = tokio::spawn(async move {
            let mut accepted = false;
            while let Some(request) = comp_requests.recv().await {
                let mut reply = json!({});
                let mut rc = 0;
                if request.command == "comp.window.action" {
                    let args: Value = serde_json::from_str(&request.body).unwrap();
                    assert_eq!(
                        args,
                        json!({"command":"file.open","id":7,"generation":3,"menu_serial":1,"driver":"local:agent"})
                    );
                    if accepted {
                        // This time the window has been replaced in the compositor.
                        rc = 10;
                    } else {
                        accepted = true;
                        compositor
                            .send(
                                "example",
                                "example.execute",
                                json!({"id":"file.open","window":"editor"}),
                            )
                            .await
                            .unwrap();
                        reply = json!({"queued":true});
                    }
                }
                compositor
                    .respond_parts(
                        request.generation,
                        &request.from,
                        &request.command,
                        request.id.as_deref(),
                        rc,
                        &reply.to_string(),
                    )
                    .await
                    .unwrap();
            }
        });
        let (app, mut requests, app_forward) = native(&broker, "example").await;
        let (agent, _incoming, agent_forward) = native(&broker, "agent").await;
        let (client, incoming, forward) = native(&broker, "shell").await;
        let (send, recv) = tokio::sync::mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(State::new()));
        let worker = tokio::spawn(worker_connected(
            client,
            "shell".into(),
            "comp".into(),
            state.clone(),
            recv,
            incoming,
        ));
        let drive = |args| agent.call("shell", "shell.ui.menu", args);
        let topic = topic("comp");
        let mut event = open_event(&topic, 20);
        let mut model: Value = serde_json::from_str(&event.body).unwrap();
        model["app"] = json!({"service":"example","viewport":"editor"});
        event.body = model.to_string();
        let open = || assert!(delivery(&state, "comp", &topic, &event));
        let mut program = Program {
            state: state.clone(),
            comp: "comp".into(),
            send,
            paint: BTreeMap::new(),
        };
        let ctx = egui::Context::default();
        program.setup(&ctx);
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 1280,
            height: 720,
            scale: 1.0,
        };
        let mut paint = |text| painted_rows(&mut program, &ctx, &info, 0, [text]);
        open();
        paint("App Menu");
        let list = drive(json!({"op":"list"})).await.unwrap();
        let rows = list["menus"][0]["rows"].as_array().unwrap();
        assert_eq!(rows.first().unwrap()["label"], "Hide title bar");
        assert_eq!(rows.last().unwrap()["label"], "App Menu");
        assert!(requests.try_recv().is_err());
        let expand = json!({"op":"open","serial":1,"path":["App Menu"]});
        drive(expand.clone()).await.unwrap();
        paint("App Menu");
        paint("Loading…");
        paint("Loading…");
        let req = ready("app menu read", requests.recv()).await.unwrap();
        assert_eq!(req.command, "example.ui.menu.list");
        assert_eq!(
            serde_json::from_str::<Value>(&req.body).unwrap(),
            json!({"bar":true,"viewport":"editor"})
        );
        let answer = json!({"menus":[
            {"title":"File","rows":[{"label":"Open","id":"file.open","enabled":true,"shortcut":"Ctrl+O"},
                {"label":"Save","id":"file.save","enabled":false}]},
            {"title":"View","rows":[{"label":"Tree","id":"view.tree","enabled":true,"checked":true}]}
        ]});
        app.respond_parts(
            req.generation,
            &req.from,
            &req.command,
            req.id.as_deref(),
            0,
            &answer.to_string(),
        )
        .await
        .unwrap();
        let wait = || {
            ready("menu resolved", async {
                loop {
                    if state
                        .lock()
                        .unwrap()
                        .window_menu
                        .as_ref()
                        .unwrap()
                        .app
                        .as_ref()
                        .unwrap()
                        .resolved
                        .get()
                        .is_some()
                    {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
            })
        };
        wait().await;
        paint("File");
        let list = drive(json!({"op":"list"})).await.unwrap();
        let menus = &list["menus"][0]["rows"].as_array().unwrap().last().unwrap()["submenu"];
        assert_eq!(menus[0]["submenu"][0]["shortcut"], "Ctrl+O");
        assert_eq!(menus[1]["submenu"][0]["checked"], true);
        drive(json!({"op":"open","serial":1,"path":["App Menu","File"]}))
            .await
            .unwrap();
        paint("File");
        paint("Open");
        assert!(
            drive(json!({"op":"pick","serial":1,"path":["App Menu","File","Save"]}))
                .await
                .is_err()
        );
        let pick = json!({"op":"pick","serial":1,"path":["App Menu","File","Open"]});
        drive(pick.clone()).await.unwrap();
        let req = ready("app action", requests.recv()).await.unwrap();
        assert_eq!(req.command, "example.execute");
        assert_eq!(
            serde_json::from_str::<Value>(&req.body).unwrap(),
            json!({"id":"file.open","window":"editor"})
        );
        assert!(state.lock().unwrap().window_menu.is_none());
        open();
        state
            .lock()
            .unwrap()
            .window_menu
            .as_ref()
            .unwrap()
            .resolve(app_entries(&answer["menus"]).ok_or("No menus"));
        assert!(
            drive(pick).await.is_err(),
            "compositor refused stale window"
        );
        assert!(requests.try_recv().is_err());
        open();
        paint("App Menu");
        assert!(requests.try_recv().is_err());
        drive(expand).await.unwrap();
        paint("App Menu");
        assert_eq!(
            ready("new read", requests.recv()).await.unwrap().command,
            "example.ui.menu.list"
        );
        wait().await;
        let list = drive(json!({"op":"list"})).await.unwrap();
        assert_eq!(list["hint"], TIMEOUT);
        assert_eq!(
            list["menus"][0]["rows"].as_array().unwrap().last().unwrap()["enabled"],
            false
        );
        drive(json!({"op":"pick","serial":1,"path":["Keep above"]}))
            .await
            .unwrap();
        assert!(requests.try_recv().is_err());
        for task in [forward, app_forward, agent_forward, comp_forward, actions] {
            task.abort();
        }
        worker.abort();
    }

    #[test]
    fn title_bar_rows_send_the_choice_to_the_window_generation() {
        let event = open_event("comp.window.menu.changed", 20);
        let mut model: Value = serde_json::from_str(&event.body).unwrap();
        let row = |popup: &Popup, label| {
            popup
                .menu
                .entries
                .iter()
                .find_map(|entry| match entry {
                    Entry::Row(row) if row.label == label => Some(row.clone()),
                    _ => None,
                })
                .unwrap()
        };
        for (state, label, show) in [
            ("shown", "Hide title bar", false),
            ("client", "Hide title bar", false),
            ("hidden", "Show title bar", true),
        ] {
            model["title_bar"] = json!(state);
            model["title_bar_app_hidden"] = json!(show);
            let popup = Popup::from_event(&model).unwrap();
            let (menu, hint) = popup.rows();
            let names = menu
                .entries
                .iter()
                .map(|entry| entry.row().unwrap().label.as_str())
                .collect::<Vec<_>>();
            assert_eq!(
                names,
                [
                    label,
                    "Keep above",
                    "On all workspaces",
                    "Move to workspace",
                    "Minimise",
                    "Restore",
                    "Always hide for this app",
                    "Lower",
                    "Close",
                    "App Menu"
                ]
            );
            assert!(!menu.entries.last().unwrap().row().unwrap().enabled);
            assert!(hint.is_some());
            let toggle = row(&popup, label);
            assert!(toggle.enabled);
            let remember = row(&popup, "Always hide for this app");
            assert_eq!(remember.checked, Some(show));
            for (item, remember) in [(toggle, false), (remember, true)] {
                let id = item.id.unwrap();
                let (command, args) = popup.action(id.as_ref()).unwrap();
                assert_eq!(command, "comp.window.decorations");
                assert_eq!(args["id"], 7);
                assert_eq!(args["generation"], 3);
                assert_eq!(args["show"], show);
                assert_eq!(args.get("remember").is_some(), remember);
            }
        }
        model["title_bar"] = json!("client");
        model["title_bar_reason"] = json!("This app draws its own title bar");
        model["title_bar_app_reason"] = model["title_bar_reason"].clone();
        let popup = Popup::from_event(&model).unwrap();
        assert!(!row(&popup, "Hide title bar").enabled);
        assert_eq!(
            popup.bar_hint.as_deref(),
            model["title_bar_reason"].as_str()
        );
        assert!(!row(&popup, "Always hide for this app").enabled);
    }

    fn label(shape: &egui::Shape, text: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(shape) if shape.galley.text() == text => {
                Some(egui::Rect::from_min_size(shape.pos, shape.galley.size()))
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| label(shape, text)),
            _ => None,
        }
    }

    fn open_event(topic: &str, y: i32) -> bus::IncomingCommand {
        bus::IncomingCommand {
            generation: 1,
            from: "comp".into(),
            command: PLACEMENT_REQUESTED_TOPIC_SUFFIX.into(),
            id: None,
            args: Value::Null,
            body: json!({
                "open":true,"id":7,"generation":3,"serial":1,"event_seq":1,"requested_ms":0.0,
                "keep_above":true,"all_workspaces":false,"maximized":true,
                "workspaces":["", "Work", "Mail"],"window_workspace":2,"current_workspace":1,
                "anchor":{"x":45,"y":y,"output":"o_test"}
            })
            .to_string(),
            headers: BTreeMap::from([
                ("topic".into(), topic.into()),
                ("broker_origin".into(), "local".into()),
                ("broker_service".into(), "comp".into()),
            ]),
        }
    }

    fn mount_scene(state: &mut State, output: &str, source: &str) {
        let output = comp_model::snapshot::output_key(output);
        state
            .store
            .request_mounted(
                SceneCommand::Load,
                "",
                &json!({"source": source}),
                Some(&SceneMount {
                    output: &output,
                    owner: "scenes",
                    accepted_at: 1,
                }),
            )
            .unwrap();
    }

    fn panel_program(state: &Shared, edge: &str) -> super::super::Program {
        let (send, _) = tokio::sync::mpsc::unbounded_channel();
        super::super::Program {
            edge: edge.into(),
            state: state.clone(),
            send,
            views: BTreeMap::new(),
            last: BTreeMap::new(),
            cold: false,
            surface_origins: BTreeMap::new(),
            cold_frame: false,
        }
    }

    fn top_bar(output: &str, height: u32, mode: PanelMode, gap: i32) -> (Shared, i32, i32) {
        let mut state = State::new();
        state.outputs = json!({
            "o_test":{"name":"test","width":1280,"height":height},
            "o_other":{"name":"other","width":1280,"height":height},
        });
        state.preferences =
            crate::preferences::Preferences::prepare(&crate::preferences::panels_of(&[
                ("shell.panels.top.enabled", json!(true)),
                ("shell.panels.top.autohide", json!(true)),
                ("shell.panels.top.gap", json!(gap > 0)),
                ("window.gaps", json!(gap)),
            ]))
            .unwrap();
        mount_scene(
            &mut state,
            output,
            include_str!("../../../../share/scenes/topbar/scene.mix"),
        );
        state.input(output, "top", PanelInput::SetMode(mode));
        state.started -= Duration::from_secs(1);
        let state = Arc::new(Mutex::new(state));
        let info = SurfaceInfo {
            output: Some(output.into()),
            width: 1280,
            height,
            scale: 2.5,
        };
        let bar = panel_program(&state, "top").presentation(&egui::Context::default(), &info);
        assert_eq!(bar.visible, mode != PanelMode::Hidden);
        let top = bar.margin.unwrap().0;
        let zone = bar.exclusive_zone.unwrap();
        if bar.visible {
            assert_eq!(top, gap);
            let height = bar.size.unwrap().1;
            assert!(height >= 36);
            (
                state,
                top + height as i32,
                if zone > 0 { top + zone } else { 0 },
            )
        } else {
            (state, 0, 0)
        }
    }

    pub(in crate::runtime) fn painted_rows<const N: usize>(
        program: &mut impl LayerProgram,
        ctx: &egui::Context,
        info: &SurfaceInfo,
        top: i32,
        labels: [&str; N],
    ) -> [egui::Rect; N] {
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(info.width as f32, info.height as f32),
            )),
            ..Default::default()
        };
        raw.viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(info.scale);
        let mut frame = ctx.run_ui(raw, |ui| program.show(ui, info));
        frame.textures_delta.clear();
        labels.map(|text| {
            let (bounds, clip) = frame
                .shapes
                .iter()
                .find_map(|shape| label(&shape.shape, text).map(|r| (r, shape.clip_rect)))
                .unwrap_or_else(|| panic!("{text} missing from paint"));
            assert!(clip.contains_rect(bounds), "{text} clipped at {bounds:?}");
            let zoom = ctx.zoom_factor();
            let origin = egui::vec2(0.0, top as f32);
            egui::Rect::from_min_max(bounds.min * zoom + origin, bounds.max * zoom + origin)
        })
    }

    fn menu_rows(state: Shared, height: u32, anchor_y: i32) -> (i32, [egui::Rect; 3]) {
        let (send, _) = tokio::sync::mpsc::unbounded_channel();
        let topic = topic("comp");
        assert!(delivery(
            &state,
            "comp",
            &topic,
            &open_event(&topic, anchor_y)
        ));
        let mut program = Program {
            state,
            comp: "comp".into(),
            send,
            paint: BTreeMap::new(),
        };
        let ctx = egui::Context::default();
        program.setup(&ctx);
        let mut info = SurfaceInfo {
            output: Some("test".into()),
            width: 1280,
            height,
            scale: 2.5,
        };
        let presentation = program.presentation(&ctx, &info);
        assert!(presentation.visible);
        // The menu overlay ignores exclusive zones. Apply its layer-shell margins.
        let (top, _, bottom, _) = presentation.margin.unwrap();
        info.height -= (top + bottom) as u32;
        (
            top,
            painted_rows(
                &mut program,
                &ctx,
                &info,
                top,
                ["Keep above", "On all workspaces", "Close"],
            ),
        )
    }

    #[test]
    fn window_menu_rows_clear_the_top_bar_with_a_gap() {
        for mode in [PanelMode::Hidden, PanelMode::Pinned, PanelMode::Docked] {
            let (state, bar_bottom, _) = top_bar("test", 720, mode, 16);
            let (top, rows) = menu_rows(state, 720, 0);
            for row in rows {
                assert!(
                    row.top() >= bar_bottom as f32,
                    "{mode:?}: {row:?}, bar ends at {bar_bottom}"
                );
            }
            assert_eq!(top, bar_bottom, "{mode:?}: menu surface origin");
        }
    }

    #[test]
    fn window_menu_near_the_bottom_stays_on_a_short_output() {
        let height = 320;
        let (state, bar_bottom, _) = top_bar("test", height, PanelMode::Pinned, 16);
        let (_, rows) = menu_rows(state, height, height as i32 - 4);
        for row in rows {
            assert!(
                row.top() >= bar_bottom as f32 && row.bottom() <= height as f32,
                "{row:?}"
            );
        }
    }

    #[test]
    fn window_menu_ignores_a_bar_on_another_output() {
        let (state, bar_bottom, _) = top_bar("other", 720, PanelMode::Pinned, 16);
        assert!(bar_bottom > 0);
        let (top, rows) = menu_rows(state, 720, 0);
        let (hidden, _, _) = top_bar("test", 720, PanelMode::Hidden, 16);
        assert_eq!((top, rows), menu_rows(hidden, 720, 0));
        assert_eq!(top, 0);
    }

    #[test]
    fn window_menu_keeps_its_anchor_below_a_pinned_bar() {
        let (pinned, bar_bottom, _) = top_bar("test", 720, PanelMode::Pinned, 16);
        let (hidden, _, _) = top_bar("test", 720, PanelMode::Hidden, 16);
        let anchor = bar_bottom + 30;
        assert_eq!(
            menu_rows(pinned, 720, anchor).1,
            menu_rows(hidden, 720, anchor).1
        );
    }

    #[test]
    fn held_left_popup_clears_the_top_bar_once() {
        let mut hidden_row = None;
        for mode in [PanelMode::Hidden, PanelMode::Pinned, PanelMode::Docked] {
            let (state, bar_bottom, reserved) = top_bar("test", 720, mode, 16);
            {
                let mut shared = state.lock().unwrap();
                mount_scene(
                    &mut shared,
                    "test",
                    include_str!("../../../../share/scenes/launcher/scene.mix"),
                );
                shared.holds.insert(
                    ("test".into(), "left".into()),
                    super::super::PanelHold {
                        owner: "scenes".into(),
                        page: Some("scene-launcher".into()),
                        anchor: None,
                        opened_at: 1,
                    },
                );
                shared.input("test", "left", PanelInput::Hold(true));
                shared.started -= Duration::from_secs(1);
            }
            let mut program = panel_program(&state, "left");
            let ctx = egui::Context::default();
            program.setup(&ctx);
            let mut info = SurfaceInfo {
                output: Some("test".into()),
                width: 440,
                height: 720,
                scale: 2.5,
            };
            let presentation = program.presentation(&ctx, &info);
            assert!(presentation.visible);
            let (top, _, bottom, _) = presentation.margin.unwrap();
            let origin = top + reserved;
            assert_eq!(origin, bar_bottom, "{mode:?}: popup surface origin");
            info.height -= (origin + bottom) as u32;
            let [row] = painted_rows(&mut program, &ctx, &info, origin, ["Applications"]);
            let baseline = *hidden_row.get_or_insert(row.top());
            assert_eq!(
                row.top(),
                baseline + bar_bottom as f32,
                "{mode:?}: first painted row"
            );
        }
    }

    #[test]
    fn row_return_click_and_enter_run_once_and_drop_trailing_keys() {
        let (state, _, _) = top_bar("test", 720, PanelMode::Pinned, 0);
        let ctx = egui::Context::default();
        let (send, mut recv) = tokio::sync::mpsc::unbounded_channel();
        let mut menu = test_program(state.clone(), send);
        menu.setup(&ctx);
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 1280,
            height: 720,
            scale: 1.0,
        };
        let (_, content) = state.lock().unwrap().content("test", "top").unwrap();
        let tree = &content.tree;
        let route = view::Route::new(tree, "apps_btn", &tree.nodes["apps_btn"]);
        open_scene(
            &mut state.lock().unwrap(),
            &egui::Context::default(),
            &("test".into(), "top".into()),
            egui::Pos2::ZERO,
            &route,
            vec![Entry::Row(Row::command("choose", "Choose", None, true))],
        );
        let [rect] = painted_rows(&mut menu, &ctx, &info, 0, ["Choose"]);
        let pos = (rect.center().to_vec2() / ctx.zoom_factor()).to_pos2();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        for pressed in [true, false] {
            if !pressed {
                let popup = state.lock().unwrap().window_menu.clone().unwrap();
                for key in [egui::Key::Enter, egui::Key::Space, egui::Key::Escape] {
                    popup.keys.lock().unwrap().push(egui::Event::Key {
                        key,
                        pressed: true,
                        repeat: false,
                        physical_key: None,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
            }
            let raw = egui::RawInput {
                events: vec![egui::Event::PointerMoved(pos), button(pressed)],
                ..Default::default()
            };
            ctx.run_ui(raw, |ui| {
                menu.show(ui, &info);
                assert!(!ui.input(|i| i.events.iter().any(menu::keyboard_event)));
            })
            .drop_without_applying_deltas();
        }
        assert!(matches!(recv.try_recv(), Ok(Outgoing::Fire(_, cmd, _)) if cmd == "choose"));
        assert!(recv.try_recv().is_err());
        assert!(state.lock().unwrap().window_menu.is_none());
    }

    #[test]
    fn window_menu_paints_both_levels_from_one_event() {
        let state = Arc::new(Mutex::new(State::new()));
        let (send, mut outgoing) = tokio::sync::mpsc::unbounded_channel();
        let mut program = Program {
            state: state.clone(),
            comp: "comp".into(),
            send,
            paint: BTreeMap::new(),
        };
        let ctx = egui::Context::default();
        program.setup(&ctx);
        let info = SurfaceInfo {
            output: Some("test".into()),
            width: 1280,
            height: 720,
            scale: 1.0,
        };
        let input = |time, events| egui::RawInput {
            time: Some(time),
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280., 720.),
            )),
            events,
            ..Default::default()
        };
        // Fonts and surface setup are complete before the compositor event.
        ctx.run_ui(input(0., vec![]), |_| {})
            .drop_without_applying_deltas();
        let topic = topic("comp");
        let mut event = open_event(&topic, 80);
        let _ = policy();
        let start = Instant::now();
        assert!(delivery(&state, "comp", &topic, &event));
        assert!(program.presentation(&ctx, &info).visible);
        {
            let shared = state.lock().unwrap();
            let popup = shared.window_menu.as_ref().unwrap();
            let Entry::Row(workspaces) = &popup.menu.entries[3] else {
                panic!("workspace submenu missing");
            };
            let rows: Vec<_> = workspaces
                .children
                .iter()
                .map(|entry| match entry {
                    Entry::Row(row) => (row.label.as_str(), row.checked),
                    _ => panic!("expected a workspace row"),
                })
                .collect();
            assert_eq!(
                rows,
                [
                    ("Workspace 1", Some(false)),
                    ("Work", Some(true)),
                    ("Mail", Some(false))
                ]
            );
        }
        let first = ctx.run_ui(input(1., vec![]), |ui| program.show(ui, &info));
        let open_ms = start.elapsed().as_secs_f64() * 1000.0;
        let position = |out: &egui::FullOutput, text| {
            out.shapes
                .iter()
                .find_map(|shape| label(&shape.shape, text))
                .unwrap_or_else(|| panic!("{text} missing from paint"))
                .center()
        };
        let move_to = position(&first, "Move to workspace");
        position(&first, "Restore");
        first.drop_without_applying_deltas();
        let start = Instant::now();
        let second = ctx.run_ui(
            input(1.016, vec![egui::Event::PointerMoved(move_to)]),
            |ui| program.show(ui, &info),
        );
        let submenu_ms = start.elapsed().as_secs_f64() * 1000.0;
        position(&second, "Workspace 1");
        position(&second, "Work");
        let mail = position(&second, "Mail");
        second.drop_without_applying_deltas();
        assert!(
            outgoing.try_recv().is_err(),
            "opening either level sends no command"
        );
        println!("WINDOW_MENU_RENDER open_ms={open_ms:.3} submenu_ms={submenu_ms:.3}");
        // Painting both levels from one event is proved structurally above.
        // Wall-clock time in a debug build under the parallel test pool is
        // not a latency measurement (62.65 ms seen on #719's gate), so only a
        // gross ceiling stays here; the desk measures real paint latency
        // through VIU_WINDOW_MENU_OPEN_PAINT_MS / _SUBMENU_PAINT_MS.
        assert!(
            open_ms < 500. && submenu_ms < 500.,
            "window menu paint stalled: open {open_ms:.3} ms, submenu {submenu_ms:.3} ms"
        );

        for (time, events) in [
            (1.032, vec![egui::Event::PointerMoved(mail)]),
            (
                1.048,
                vec![egui::Event::PointerButton {
                    pos: mail,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                }],
            ),
            (
                1.064,
                vec![egui::Event::PointerButton {
                    pos: mail,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: Default::default(),
                }],
            ),
        ] {
            ctx.run_ui(input(time, events), |ui| program.show(ui, &info))
                .drop_without_applying_deltas();
        }
        match outgoing
            .try_recv()
            .expect("picking Mail must send a window action")
        {
            Outgoing::Fire(service, command, args) => {
                assert_eq!(service, "comp");
                assert_eq!(command, "comp.window.send_to_workspace");
                assert_eq!(args, json!({"id":7,"generation":3,"index":3}));
            }
            _ => panic!("expected a compositor window action"),
        }
        assert!(outgoing.try_recv().is_err());
        assert!(!program.presentation(&ctx, &info).visible);

        let panel_state = state.lock().unwrap().panel_snapshot("o_test");
        let owner = event.headers.remove("broker_service").unwrap();
        assert!(delivery(&state, "comp", &topic, &event));
        assert!(!program.presentation(&ctx, &info).visible);
        event.headers.insert("broker_service".into(), owner);
        let mut model: Value = serde_json::from_str(&event.body).unwrap();
        model["app"] = json!({"service":"example"});
        event.body = model.to_string();
        assert!(delivery(&state, "comp", &topic, &event));
        assert!(program.presentation(&ctx, &info).visible);
        let frame = ctx.run_ui(input(2., vec![]), |ui| program.show(ui, &info));
        let point = position(&frame, "App Menu");
        frame.drop_without_applying_deltas();
        assert!(outgoing.try_recv().is_err());
        let frame = ctx.run_ui(input(2.016, vec![egui::Event::PointerMoved(point)]), |ui| {
            program.show(ui, &info)
        });
        position(&frame, "Loading…");
        frame.drop_without_applying_deltas();
        let Outgoing::ReadMenu(request) = outgoing.try_recv().unwrap() else {
            panic!("hover must request the app menu");
        };
        let popup = request.upgrade().unwrap();
        popup.resolve(app_entries(&json!([])).ok_or("No menus"));
        let (menu, hint) = popup.rows();
        assert_eq!(hint, Some("No menus"));
        assert!(!menu.entries.last().unwrap().row().unwrap().enabled);
        assert!(outgoing.try_recv().is_err());
        event.body = json!({"open":false,"id":7,"serial":1,"event_seq":2}).to_string();
        assert!(delivery(&state, "comp", &topic, &event));
        assert!(!program.presentation(&ctx, &info).visible);
        assert_eq!(state.lock().unwrap().panel_snapshot("o_test"), panel_state);
    }
}
