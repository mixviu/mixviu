// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! Agent-first frame capture: no input-authority or active-VT gate.

use comp_model::capture::CaptureFrameSpec;
use comp_model::reply::ControlReply;
use dispatcher::state::RedrawReason;
use dispatcher::wire::trait_::wire_trait::WireTrait;
use serde_json::json;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use std::time::{Duration, Instant};
use world::state::Loop;

pub(super) const DEADLINE: Duration = Duration::from_secs(3);

const THUMB_INTERVAL: Duration =
    Duration::from_millis(comp_model::capture::WINDOW_THUMB_INTERVAL_MS);
thread_local! {
    static THUMB_ACTIVE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    static THUMB_RECENT: std::cell::RefCell<Vec<(comp_model::capture::CaptureWindow, Instant)>> = const { std::cell::RefCell::new(Vec::new()) };
}
struct ThumbnailPermit;
impl Drop for ThumbnailPermit {
    fn drop(&mut self) {
        THUMB_ACTIVE.set(None);
    }
}
fn thumbnail_permit(
    target: comp_model::capture::CaptureWindow,
) -> Result<ThumbnailPermit, ControlReply> {
    thumbnail_permit_at(target, Instant::now())
}

fn thumbnail_permit_at(
    target: comp_model::capture::CaptureWindow,
    now: Instant,
) -> Result<ThumbnailPermit, ControlReply> {
    let retry = THUMB_RECENT.with_borrow_mut(|recent| {
        recent.retain(|(_, at)| now.duration_since(*at) < THUMB_INTERVAL);
        recent
            .iter()
            .find(|(w, _)| *w == target)
            .map(|(_, at)| THUMB_INTERVAL.saturating_sub(now.duration_since(*at)))
    });
    if THUMB_ACTIVE.get().is_some() || retry.is_some() {
        let remaining = THUMB_ACTIVE
            .get()
            .map(|at| (at + DEADLINE).saturating_duration_since(now));
        let delay = remaining
            .map(|hold| hold.max(THUMB_INTERVAL))
            .unwrap_or_else(|| retry.unwrap_or(THUMB_INTERVAL));
        return Err(ControlReply::refused(
            "busy",
            json!({"retry_after_ms":delay.as_nanos().div_ceil(1_000_000).max(1)}),
        ));
    }
    THUMB_ACTIVE.set(Some(now));
    THUMB_RECENT.with_borrow_mut(|recent| recent.push((target, now)));
    Ok(ThumbnailPermit)
}

pub fn start(
    lp: &mut Loop,
    spec: CaptureFrameSpec,
    admitted: Instant,
    answer: impl FnOnce(ControlReply) + 'static,
) {
    if world::comp::session_lock::active(lp) {
        answer(ControlReply::refused("locked", json!({})));
        return;
    }
    record_frame(lp, spec, admitted, answer);
}

pub(super) fn record_frame(
    lp: &mut Loop,
    spec: CaptureFrameSpec,
    admitted: Instant,
    answer: impl FnOnce(ControlReply) + 'static,
) {
    let thumbnail = if spec.max.is_some() {
        let target = spec.window.expect("validated thumbnail target");
        match world::window::draw::frame::scene::thumbnail_window(lp, target) {
            Ok(window) => Some(window),
            Err(error) => {
                answer(error);
                return;
            }
        }
    } else {
        None
    };
    let permit = if thumbnail.is_some() {
        match thumbnail_permit(spec.window.expect("validated thumbnail target")) {
            Ok(permit) => Some(permit),
            Err(error) => {
                answer(error);
                return;
            }
        }
    } else {
        None
    };
    // Admission consumes the per-window interval even if output resolution below fails.
    let window_output = if let Some(target) = spec.window {
        let window = if let Some(window) = thumbnail {
            window
        } else {
            let id = match lp
                .inner
                .comp
                .registry
                .resolve_window_target(target.id, Some(target.generation))
            {
                Ok(record) => record.id(),
                Err(error) => {
                    answer(ControlReply::WindowTarget {
                        id: target.id,
                        error,
                    });
                    return;
                }
            };
            let Some(window) = crate::control::window_of(lp, id) else {
                answer(ControlReply::WindowTarget {
                    id: target.id,
                    error: surfaces::WindowTargetError::NotMapped,
                });
                return;
            };
            window
        };
        // Resolve in its owning world, even if that world is currently parked.
        lp.inner.all_world_spaces().iter().find_map(|space| {
            space.state.element_location(&window)?;
            space.state.outputs_for_element(&window).first().cloned()
        })
    } else {
        None
    };
    // The window's output, else the named one, else the one under the
    // pointer (as `comp.region.select` chooses), else the first.
    let outputs: Vec<_> = lp.inner.space_state().state.outputs().cloned().collect();
    let names: Vec<String> = outputs.iter().map(|o| o.name()).collect();
    let pointer = lp.inner.cursor_output.clone().and_then(|key| {
        outputs
            .iter()
            .position(|o| world::state::output_key(o) == key)
    });
    let window_at = window_output
        .as_ref()
        .and_then(|w| outputs.iter().position(|o| o == w));
    let output = pick_output(
        &names,
        window_output.is_some(),
        window_at,
        spec.output.as_deref(),
        pointer,
    )
    .map(|at| outputs[at].clone());
    let Some(output) = output else {
        answer(ControlReply::Refused {
            error: "unknown_output",
            detail: json!({"output": spec.output}),
        });
        return;
    };
    if spec.region.is_some() && output.current_transform() != smithay::utils::Transform::Normal {
        answer(ControlReply::refused(
            "unsupported_transform",
            json!({"output":output.name(),"message":"region capture requires an unrotated output"}),
        ));
        return;
    }
    if spec
        .output_generation
        .is_some_and(|expected| expected != lp.inner.comp.output_generation(&output.name()))
    {
        answer(ControlReply::refused(
            "output_changed",
            json!({"output":output.name()}),
        ));
        return;
    }
    if !enqueue_deadline(&output, spec, admitted, &lp.loop_handle, move |result| {
        drop(permit);
        answer(match result {
            Ok(body) => ControlReply::Body(body),
            Err(reply) => reply,
        });
    }) {
        return;
    }
    lp.state.redraw.request_for(RedrawReason::Capture);
    lp.state.redraw.wake();
}

fn enqueue_deadline<D: 'static>(
    output: &smithay::output::Output,
    spec: CaptureFrameSpec,
    admitted: Instant,
    handle: &smithay::reexports::calloop::LoopHandle<'static, D>,
    answer: impl FnOnce(Result<serde_json::Value, ControlReply>) + 'static,
) -> bool {
    let id = screencopy::file::enqueue(output, spec, answer);
    // Render completion and the deadline run on the compositor thread; taking
    // the request makes the second completion a no-op, including lost outputs.
    if handle
        .insert_source(Timer::from_deadline(admitted + DEADLINE), move |_, _, _| {
            screencopy::file::fail(id, "capture deadline passed");
            TimeoutAction::Drop
        })
        .is_err()
    {
        screencopy::file::fail(id, "capture deadline timer unavailable");
        return false;
    }
    true
}

/// Which of `names` a frame comes from: a window capture's own output
/// (`window_at`; none if the window is on no output), else the `named` one,
/// else the output under the pointer, else the first.
fn pick_output(
    names: &[String],
    window: bool,
    window_at: Option<usize>,
    named: Option<&str>,
    pointer: Option<usize>,
) -> Option<usize> {
    if window {
        return window_at;
    }
    match named {
        Some(name) => names
            .iter()
            .position(|n| n == name || comp_model::snapshot::output_key(n) == name),
        None => pointer
            .filter(|at| *at < names.len())
            .or((!names.is_empty()).then_some(0)),
    }
}

#[cfg(test)]
mod tests {
    use super::pick_output;

    #[test]
    fn thumbnail_deadline_releases_unserviceable_output_permit() {
        use super::*;
        use smithay::output::{Output, PhysicalProperties, Subpixel};
        use std::{cell::RefCell, rc::Rc};
        let mut event_loop = smithay::reexports::calloop::EventLoop::<()>::try_new().unwrap();
        let output = Output::new(
            "lost-thumbnail-output".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "test".into(),
                model: "test".into(),
                serial_number: "test".into(),
            },
        );
        let target = comp_model::capture::CaptureWindow {
            id: 90,
            generation: 1,
        };
        let next = comp_model::capture::CaptureWindow {
            id: 91,
            generation: 1,
        };
        let permit = thumbnail_permit(target).unwrap();
        let answers = Rc::new(RefCell::new(Vec::new()));
        let received = answers.clone();
        let spec = comp_model::capture::parse(&json!({"window":{"id":90,"generation":1},
            "max":{"width":64,"height":64},"path":"/tmp/unserviceable-thumbnail.ppm"}))
        .unwrap();
        assert!(enqueue_deadline(
            &output,
            spec,
            Instant::now(),
            &event_loop.handle(),
            move |result| {
                drop(permit);
                received.borrow_mut().push(result);
            }
        ));
        assert!(screencopy::file::pending(&output));
        drop(output); // No output exists to service the queued request.
        assert!(
            thumbnail_permit(next).is_err(),
            "queued thumbnail holds global permit"
        );
        assert_eq!(DEADLINE, Duration::from_secs(3));
        for _ in 0..2 {
            if !answers.borrow().is_empty() {
                break;
            }
            event_loop.dispatch(Some(DEADLINE), &mut ()).unwrap();
        }
        let answers = answers.borrow();
        assert_eq!(answers.len(), 1);
        let error = answers[0].as_ref().unwrap_err().clone().wire_json();
        assert_eq!(error["error"], "capture_failed");
        assert_eq!(error["message"], "capture deadline passed");
        drop(thumbnail_permit(next).expect("deadline must release global permit"));
    }

    #[test]
    fn thumbnail_global_inflight_and_window_interval() {
        use super::*;
        let a = comp_model::capture::CaptureWindow {
            id: 1,
            generation: 1,
        };
        let b = comp_model::capture::CaptureWindow {
            id: 2,
            generation: 1,
        };
        THUMB_RECENT.with_borrow_mut(Vec::clear);
        let now = Instant::now();
        let permit = thumbnail_permit_at(a, now).unwrap();
        let busy = thumbnail_permit_at(b, now)
            .err()
            .expect("global in-flight limit")
            .wire_json();
        assert_eq!(busy["error"], "busy");
        assert_eq!(busy["retry_after_ms"], DEADLINE.as_millis() as u64);
        let busy = thumbnail_permit_at(b, now + Duration::from_millis(101))
            .err()
            .unwrap()
            .wire_json();
        assert_eq!(
            busy["retry_after_ms"],
            (DEADLINE - Duration::from_millis(101)).as_millis() as u64
        );
        drop(permit);
        drop(thumbnail_permit_at(b, now).unwrap());
        let busy = thumbnail_permit_at(a, now + THUMB_INTERVAL - Duration::from_millis(1))
            .err()
            .expect("per-window interval")
            .wire_json();
        assert_eq!(busy["error"], "busy");
        assert_eq!(busy["retry_after_ms"], 1);
        drop(thumbnail_permit_at(a, now + THUMB_INTERVAL).unwrap());
        THUMB_RECENT.with_borrow_mut(Vec::clear);
    }

    #[test]
    fn thumbnail_busy_hint_rounds_up_and_respects_interval() {
        use super::*;
        THUMB_RECENT.with_borrow_mut(Vec::clear);
        let target = comp_model::capture::CaptureWindow {
            id: 3,
            generation: 1,
        };
        let now = Instant::now();
        let permit = thumbnail_permit_at(target, now).unwrap();
        let busy = thumbnail_permit_at(target, now + Duration::from_nanos(1))
            .err()
            .unwrap()
            .wire_json();
        assert_eq!(
            busy["retry_after_ms"],
            DEADLINE.as_millis() as u64,
            "remaining hold must round up to a whole millisecond"
        );
        let busy = thumbnail_permit_at(target, now + DEADLINE - THUMB_INTERVAL / 2)
            .err()
            .unwrap()
            .wire_json();
        assert_eq!(
            busy["retry_after_ms"],
            THUMB_INTERVAL.as_millis() as u64,
            "an active slot must advertise at least the rate-limit interval"
        );
        drop(permit);
        THUMB_RECENT.with_borrow_mut(Vec::clear);
    }

    #[test]
    fn an_unnamed_frame_comes_from_the_pointer_output() {
        let names = ["DP-1".to_owned(), "HDMI-A-1".to_owned()];
        assert_eq!(pick_output(&names, false, None, None, Some(1)), Some(1));
        assert_eq!(pick_output(&names, false, None, None, None), Some(0));
        assert_eq!(
            pick_output(&names, false, None, Some("DP-1"), Some(1)),
            Some(0)
        );
        assert_eq!(pick_output(&names, false, None, Some("VGA"), Some(1)), None);
        assert_eq!(
            pick_output(&names, false, None, Some("o_hdmi_a_1"), Some(0)),
            Some(1)
        );
        assert_eq!(
            pick_output(&names, true, Some(1), Some("DP-1"), Some(0)),
            Some(1)
        );
        assert_eq!(pick_output(&names, true, None, None, Some(0)), None);
        assert_eq!(pick_output(&[], false, None, None, None), None);
    }
}
