// SPDX-License-Identifier: MIT OR Apache-2.0
use crate::native_bus::Endpoint;
use eframe::egui;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

/// How long a notice stays in the window.
const NOTICE: Duration = Duration::from_secs(8);

#[derive(Default)]
struct Links {
    bus: Option<(Arc<bus::SupervisedClient>, tokio::runtime::Handle)>,
}

pub(super) fn install(ctx: &egui::Context, bus: &Endpoint) {
    let links = ctx.plugin_or_default::<Links>();
    let mut links = links.lock();
    if links.bus.is_none() {
        links.bus = bus.client().zip(bus.runtime_handle());
    }
}

fn notice_id() -> egui::Id {
    egui::Id::new("viu-link-notice")
}

pub(super) fn notice(ctx: &egui::Context) -> &'static str {
    let shown: Option<(&str, Instant)> = ctx.data(|data| data.get_temp(notice_id()));
    let Some((message, since)) = shown else {
        return "";
    };
    let Some(left) = NOTICE.checked_sub(since.elapsed()) else {
        return "";
    };
    if !message.is_empty() {
        ctx.request_repaint_after(left);
    }
    message
}

fn show_notice(ctx: &egui::Context, message: &'static str) {
    ctx.data_mut(|data| data.insert_temp(notice_id(), (message, Instant::now())));
    ctx.request_repaint_of(egui::ViewportId::ROOT);
}

impl egui::Plugin for Links {
    fn debug_name(&self) -> &'static str {
        "viu links"
    }

    fn output_hook(&mut self, ctx: &egui::Context, output: &mut egui::FullOutput) {
        // Take requests before the backend sees them, including for deferred
        // viewports that share the host context.
        let urls = toolkit::markdown::open_links(&mut output.platform_output.commands, |scheme| {
            tracing::warn!(scheme, "Ignored link with unsupported scheme");
        });
        for url in urls {
            let Some((client, runtime)) = &self.bus else {
                show_notice(ctx, "The app service is unavailable.");
                continue;
            };
            let client = client.clone();
            let ctx = ctx.clone();
            runtime.spawn(async move {
                let url = url.trim();
                let mail = url
                    .get(..7)
                    .is_some_and(|head| head.eq_ignore_ascii_case("mailto:"));
                let payload = json!({"uri": url}).to_string();
                let reply = tokio::time::timeout(
                    Duration::from_secs(3),
                    client.call_with_headers_raw_within(
                        "apps",
                        "apps.open",
                        &BTreeMap::new(),
                        &payload,
                        Duration::from_secs(3),
                    ),
                )
                .await;
                // The reply and transport error may contain the URL. Only
                // display fixed messages selected by the service's status.
                let message = match reply {
                    Ok(Ok((0, _, _))) => "",
                    Ok(Ok((14, _, _))) if mail => "No app is set up to open mail links.",
                    Ok(Ok((14, _, _))) => "No app is set up to open web links.",
                    Ok(Ok((11, _, _))) => "The app for this link could not start.",
                    Ok(Ok((10, body, _))) => refusal(&body),
                    Ok(Ok(_)) => "The app service refused to open this link.",
                    _ => "The app service did not answer.",
                };
                show_notice(&ctx, message);
            });
        }
    }
}

fn refusal(body: &str) -> &'static str {
    let body: Value = serde_json::from_str(body).unwrap_or_default();
    match body["error"].as_str() {
        Some("forbidden") => "Opening this kind of link is disabled.",
        Some("invalid_request") => "This link is invalid.",
        Some("limit") => "The app service has reached its launch limit.",
        _ => "The app service refused to open this link.",
    }
}
