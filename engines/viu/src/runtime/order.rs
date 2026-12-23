// SPDX-License-Identifier: MIT OR Apache-2.0
//! Owner-resolved panel settings transactions, never a private host file.
use super::*;

fn request(shared: &State, args: &Value) -> Result<settings::ApplyRequest, Value> {
    let snapshot = shared
        .settings_snapshot
        .as_ref()
        .ok_or_else(|| json!({"error_code":"SETTINGS_NOT_READY","message":"The settings have not arrived yet","hint":"Send the same command again in a moment"}))?;
    let expected_revision = match args.get("expected_revision") {
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| json!({"error_code":"INVALID_ARGUMENT","message":"expected_revision must be a settings revision"}))?,
        None => snapshot.revision,
    };
    // Resolve owners and validate against the same snapshot the editor saw.
    // settingsd also fences a concurrent commit after this local check.
    if expected_revision != snapshot.revision {
        return Err(
            json!({"error_code":"conflict","status":"conflict","message":"Settings changed; refresh Arrange and try again"}),
        );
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
    transaction(shared, changes, args.get("expected_revision"))
}

pub(super) fn transaction(
    shared: &State,
    changes: BTreeMap<String, Value>,
    revision: Option<&Value>,
) -> Result<settings::ApplyRequest, Value> {
    let snapshot = shared
        .settings_snapshot
        .as_ref()
        .ok_or_else(|| json!({"error_code":"SETTINGS_NOT_READY","message":"The settings have not arrived yet","hint":"Send the same command again in a moment"}))?;
    let expected_revision = revision
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()
        .map_err(|_| json!({"error_code":"INVALID_ARGUMENT"}))?
        .unwrap_or(snapshot.revision);
    if expected_revision != snapshot.revision {
        return Err(json!({"error_code":"conflict"}));
    }
    settings::registry::apply(&snapshot.values, &changes, &[]).map_err(
        |diagnostics| json!({"error_code":"INVALID_ARGUMENT","diagnostics":diagnostics}),
    )?;
    Ok(settings::ApplyRequest {
        binding: snapshot.binding.clone(),
        expected_incarnation: snapshot.incarnation.clone(),
        expected_revision,
        operation_id: format!(
            "panel-settings-{}",
            std::fs::read_to_string("/proc/sys/kernel/random/uuid")
                .map_err(|error| json!({"error_code":"SETTINGS_UNAVAILABLE","message":format!("Cannot create panel operation ID: {error}")}))?
                .trim()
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
    submit(client, &req).await
}

pub(super) async fn submit(
    client: &bus::SupervisedClient,
    req: &settings::ApplyRequest,
) -> (u8, Value) {
    let result = client
        .call_with_headers_raw_within(
            "settingsd",
            "settings.apply",
            &BTreeMap::new(),
            &serde_json::to_string(req).unwrap(),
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
        reply["error_code"] = json!(
            reply["status"]
                .as_str()
                .or_else(|| reply["error_code"].as_str())
                .unwrap_or("SETTINGS_REFUSED")
        );
        reply["message"] = json!(if reply["status"] == "conflict" {
            "Settings changed; refresh Arrange and try again"
        } else {
            "Settings refused panel change"
        });
        return (10, reply);
    }
    // Presentation adopts only the authoritative settings snapshot through
    // the existing consumer; the receipt is not a second snapshot source.
    if serde_json::from_value::<settings::Revision>(reply["receipt"]["revision"].clone()).is_err() {
        return (10, json!({"error_code":"INVALID_SETTINGS_REPLY"}));
    }
    (
        0,
        json!({"applied":true,"revision":reply["receipt"]["revision"]}),
    )
}
