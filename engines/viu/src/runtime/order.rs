// SPDX-License-Identifier: MIT OR Apache-2.0
//! Page order is a settings transaction, never a private host file.
use super::*;
use settings::view::View;

fn request(shared: &State, args: &Value) -> Result<settings::ApplyRequest, Value> {
    let snapshot = shared
        .settings_snapshot
        .as_ref()
        .ok_or_else(|| json!({"error_code":"SETTINGS_NOT_READY"}))?;
    if let Some(revision) = args.get("expected_revision") {
        if revision != &json!(snapshot.revision) {
            return Err(
                json!({"error_code":"conflict","status":"conflict","message":"Page order changed; refresh Arrange and try again"}),
            );
        }
    }
    let edges = args["edges"]
        .as_object()
        .filter(|e| !e.is_empty())
        .ok_or_else(
            || json!({"error_code":"INVALID_ARGUMENT","message":"edges must be a non-empty map"}),
        )?;
    let mut changes = BTreeMap::new();
    for (edge, pages) in edges {
        let owner = shell_edge(edge).and_then(|e| shared.preferences.record(e)).ok_or_else(|| json!({"error_code":"PANEL_NOT_MANAGED","edge":edge,"message":"No settings record manages this edge"}))?;
        changes.insert(format!("shell.panels.{}.pages", owner.id), pages.clone());
    }
    settings::registry::apply(&snapshot.values, &changes, &[]).map_err(
        |diagnostics| json!({"error_code":"INVALID_ARGUMENT","diagnostics":diagnostics}),
    )?;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    Ok(settings::ApplyRequest {
        binding: snapshot.binding.clone(),
        expected_incarnation: snapshot.incarnation.clone(),
        expected_revision,
        operation_id: format!(
            "page-order-{}-{}",
            shared.panel_generation,
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ),
        changes,
        reset: vec![],
        request_digest: None,
    })
}

pub(super) async fn apply(
    state: &Shared,
    client: &bus::SupervisedClient,
    command: &bus::IncomingCommand,
    args: &Value,
) -> (u8, Value) {
    if command.header("broker_origin") == Some("mesh") {
        return (
            10,
            json!({"error_code":"FORBIDDEN","message":"Furniture authority requires a local broker caller"}),
        );
    }
    let req = match request(&state.lock().unwrap(), args) {
        Ok(req) => req,
        Err(error) => return (10, error),
    };
    let result = client
        .call_with_headers_raw_within(
            "settingsd",
            "settings.apply",
            &BTreeMap::new(),
            &serde_json::to_string(&req).unwrap(),
            Duration::from_secs(3),
        )
        .await;
    let (rc, body, _) = match result {
        Ok(reply) => reply,
        Err(error) => {
            return (
                10,
                json!({"error_code":"SETTINGS_UNAVAILABLE","message":error.to_string()}),
            );
        }
    };
    let mut reply: Value = serde_json::from_str(&body)
        .unwrap_or_else(|_| json!({"error_code":"INVALID_SETTINGS_REPLY"}));
    if rc != 0 {
        reply["error_code"] = reply["status"].clone();
        reply["message"] = json!(if reply["status"] == "conflict" {
            "Page order changed; refresh Arrange and try again"
        } else {
            "Settings refused page order"
        });
        return (10, reply);
    }
    // Adopt only the fenced commit, never a speculative local edit. The normal
    // settings consumer subsequently confirms this same revision and publishes.
    let mut shared = state.lock().unwrap();
    let mut snapshot = shared.settings_snapshot.clone().unwrap();
    snapshot.values = settings::registry::apply(&snapshot.values, &req.changes, &[]).unwrap();
    snapshot.revision = match serde_json::from_value(reply["receipt"]["revision"].clone()) {
        Ok(r) => r,
        Err(_) => return (10, json!({"error_code":"INVALID_SETTINGS_REPLY"})),
    };
    shared.preferences =
        crate::preferences::Preferences::prepare(&settings::view::Panels::of(&snapshot.values))
            .unwrap();
    shared.panel_preferences = json!(snapshot.values);
    shared.settings_snapshot = Some(snapshot);
    shared.observe_panels();
    shared.wake();
    (
        0,
        json!({"applied":true,"revision":reply["receipt"]["revision"]}),
    )
}    let expected_revision = match args.get("expected_revision") {
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| json!({"error_code":"INVALID_ARGUMENT","message":"expected_revision must be a settings revision"}))?,
        None => snapshot.revision,
    };

