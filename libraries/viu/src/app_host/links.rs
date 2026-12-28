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
    requests: u64,
}

/// The outcome of the newest link request that has finished.
#[derive(Clone, Copy)]
struct Notice {
    request: u64,
    message: &'static str,
    since: Instant,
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
    notice_at(ctx, Instant::now())
}

fn notice_at(ctx: &egui::Context, now: Instant) -> &'static str {
    let shown: Option<Notice> = ctx.data(|data| data.get_temp(notice_id()));
    let Some(shown) = shown else {
        return "";
    };
    let Some(left) = NOTICE.checked_sub(now.saturating_duration_since(shown.since)) else {
        return "";
    };
    if !shown.message.is_empty() {
        ctx.request_repaint_after(left);
    }
    shown.message
}

/// The newest finished request and its message, however old.
#[cfg(test)]
pub(super) fn last(ctx: &egui::Context) -> Option<(u64, &'static str)> {
    let shown: Option<Notice> = ctx.data(|data| data.get_temp(notice_id()));
    shown.map(|shown| (shown.request, shown.message))
}

/// Replies can arrive out of order. A late one must not replace the notice
/// of a link clicked after it.
fn show_notice(ctx: &egui::Context, request: u64, message: &'static str) {
    ctx.data_mut(|data| {
        let shown: Option<Notice> = data.get_temp(notice_id());
        if shown.is_none_or(|shown| shown.request <= request) {
            let since = Instant::now();
            data.insert_temp(
                notice_id(),
                Notice {
                    request,
                    message,
                    since,
                },
            );
        }
    });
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
            self.requests += 1;
            let request = self.requests;
            let Some((client, runtime)) = &self.bus else {
                show_notice(ctx, request, "The app service is unavailable.");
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
                show_notice(&ctx, request, message);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_reply_does_not_replace_a_newer_notice() {
        let ctx = egui::Context::default();
        assert_eq!(notice(&ctx), "");
        show_notice(&ctx, 2, "second");
        for late in ["", "first"] {
            show_notice(&ctx, 1, late);
            assert_eq!(notice(&ctx), "second");
        }
        show_notice(&ctx, 3, "");
        assert_eq!(notice(&ctx), "");
        show_notice(&ctx, 2, "second");
        assert_eq!(notice(&ctx), "");
    }

    #[test]
    fn a_notice_goes_away_by_itself() {
        let ctx = egui::Context::default();
        let before = Instant::now();
        show_notice(&ctx, 1, "shown");
        let after = Instant::now();
        assert_eq!(notice_at(&ctx, before + NOTICE), "shown");
        let past = Duration::from_millis(1);
        assert_eq!(notice_at(&ctx, after + NOTICE + past), "");
    }

    #[test]
    fn each_refusal_has_its_own_text() {
        for (error, text) in [
            ("forbidden", "Opening this kind of link is disabled."),
            ("invalid_request", "This link is invalid."),
            ("limit", "The app service has reached its launch limit."),
            ("other", "The app service refused to open this link."),
        ] {
            assert_eq!(refusal(&json!({"error": error}).to_string()), text);
        }
        assert_eq!(
            refusal("not json"),
            "The app service refused to open this link."
        );
    }
}
