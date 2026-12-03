// SPDX-License-Identifier: MIT OR Apache-2.0
//! Runtime window-menu pin, using the native compositor Bus catalogue.
use egui::Context;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
pub(super) struct Pin {
    pub row: Option<Value>,
    busy: bool,
}

pub(super) fn state(ctx: &Context) -> Arc<Mutex<Pin>> {
    let key = crate::window_id(ctx.viewport_id(), "toolkit.window-pin");
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<Pin>>>(key).clone())
}

pub(super) fn request(ctx: &Context, toggle: bool) {
    let shared = state(ctx);
    {
        let mut pin = shared.lock().unwrap();
        if pin.busy {
            return;
        }
        pin.busy = true;
    }
    let ctx = ctx.clone();
    let app_id = if ctx.viewport_id() == egui::ViewportId::ROOT {
        super::app_id()
    } else {
        let key = crate::window_id(ctx.viewport_id(), "toolkit.window-app-id");
        ctx.data(|d| d.get_temp::<String>(key))
    };
    // No rendering thread waits on the Bus. One bounded request per opening
    // or click; no polling, saved state, or second transport.
    std::thread::spawn(move || {
        let result = (|| {
            let app_id = app_id?;
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()?;
            runtime.block_on(async {
                let url = bus::client_helpers::resolve_noded_url();
                let service = format!("window-pin-{}", uuid::Uuid::new_v4().simple());
                let options = bus::native_client::SupervisedClient::connect_options(&service, &url);
                let client = tokio::time::timeout(Duration::from_secs(2), options.connect())
                    .await
                    .ok()?
                    .ok()?;
                let call = |command: &'static str, args: Value| {
                    let client = &client;
                    async move {
                        let (rc, body, _) = tokio::time::timeout(
                            Duration::from_secs(2),
                            client.call_with_headers_raw(
                                "comp",
                                command,
                                &Default::default(),
                                &args.to_string(),
                            ),
                        )
                        .await
                        .ok()?
                        .ok()?;
                        (rc == 0)
                            .then(|| serde_json::from_str::<Value>(&body).ok())
                            .flatten()
                    }
                };
                let mut row = crate::saved::Frame::own_window(&app_id, call).await?;
                if toggle {
                    let reply = call(
                        "comp.window.on_all_workspaces",
                        json!({
                            "id":row["id"], "generation":row["generation"],
                            "on":row["on_all_workspaces"] != true
                        }),
                    )
                    .await?;
                    row["on_all_workspaces"] = reply["on_all_workspaces"].clone();
                }
                Some(row)
            })
        })();
        let mut pin = shared.lock().unwrap();
        pin.row = result;
        pin.busy = false;
        drop(pin);
        ctx.request_repaint();
    });
}
