// SPDX-License-Identifier: MIT OR Apache-2.0
//! Optimistic mode changes, fenced against the snapshot already applied here.
use super::*;
use settings::view::View;

pub(super) struct Pending {
    edge: String,
    request: Result<settings::ApplyRequest, Value>,
}

pub(super) fn queue(shared: &mut State, edge: &str, mode: PanelMode, revision: Option<&Value>) {
    // Top persistence is deliberately deferred pending its ownership ruling.
    if edge == "top" {
        tracing::warn!("top mode is not persisted");
        return;
    }
    if shell_edge(edge)
        .and_then(|e| shared.preferences.record(e))
        .is_none()
    {
        tracing::warn!(edge, "unmanaged panel mode is not persisted");
        return;
    }
    let request = (|| {
        let owner = shell_edge(edge)
            .and_then(|e| shared.preferences.record(e))
            .ok_or_else(|| json!({"error_code":"PANEL_NOT_MANAGED"}))?;
        let snapshot = shared
            .settings_snapshot
            .as_ref()
            .ok_or_else(|| json!({"error_code":"SETTINGS_NOT_READY"}))?;
        let path = format!("shell.panels.{}", owner.id);
        let stored = settings::view::Panels::of(&snapshot.values);
        let stored = stored
            .get(&owner.id)
            .ok_or_else(|| json!({"error_code":"PANEL_NOT_MANAGED"}))?;
        let value = match mode {
            PanelMode::Pinned => "overlay",
            PanelMode::Docked => "dock",
            PanelMode::Hidden => &stored.mode,
        };
        order::transaction(
            shared,
            BTreeMap::from([
                (format!("{path}.mode"), json!(value)),
                (format!("{path}.autohide"), json!(mode == PanelMode::Hidden)),
            ]),
            revision,
        )
    })();
    shared.mode_writes.push(Pending {
        edge: edge.into(),
        request,
    });
}

pub(super) async fn flush(state: &Shared, client: &bus::SupervisedClient) -> Option<(u8, Value)> {
    let writes = std::mem::take(&mut state.lock().unwrap().mode_writes);
    let mut failure = None;
    for pending in writes {
        let (rc, reply) = match pending.request {
            Ok(request) => order::submit(client, &request).await,
            Err(error) => (10, error),
        };
        if rc == 0 {
            continue;
        }
        let mut shared = state.lock().unwrap();
        let stored = shell_edge(&pending.edge)
            .and_then(|e| shared.preferences.record(e))
            .map_or(PanelMode::Hidden, |r| r.preference.mode());
        let now = shared.started.elapsed();
        for ((_, edge), panel) in &mut shared.panels {
            if edge == &pending.edge {
                let _ = panel.apply(now, PanelInput::SetMode(stored));
            }
        }
        tracing::warn!(edge = pending.edge, error = %reply, "panel mode persistence refused; restored stored mode");
        shared
            .errors
            .insert(format!("panel.mode.{}", pending.edge), reply.to_string());
        failure = Some((rc, reply));
        shared.observe_panels();
        shared.wake();
    }
    failure
}
