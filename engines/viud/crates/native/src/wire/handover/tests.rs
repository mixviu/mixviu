// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use super::*;

use kms::scanout::flip::queue::QueueOutcome;

fn modeset(crtc: u32) -> Option<Value> {
    Some(row("SubmitModeset", None, Some(crtc), None))
}

fn flipped(submission_ns: Option<u64>) -> Result<Option<FrameUserData>, String> {
    Ok(Some(FrameUserData {
        feedback: None,
        submission_ns,
    }))
}

#[test]
fn deferred_modeset_tracks_retry_and_real_completion_on_its_own_pipe() {
    let dir = fixture();
    let mut a = Submission::default();
    let mut b = Submission::default();
    let outcome = a.submit(modeset(34), |_| {
        assert_eq!(rows(&dir)[0]["phase"], "start");
        QueueOutcome::DeferredToWatchdog("resume: busy".into())
    });
    assert_eq!(
        outcome,
        QueueOutcome::DeferredToWatchdog("resume: busy".into())
    );
    a.complete(&flipped(None), false);
    let mut id = None;
    b.submit(modeset(35), |tag| {
        id = tag;
        QueueOutcome::Queued
    });
    assert!(id.is_some());
    b.complete(&flipped(id), false);
    a.submit(None, |tag| {
        assert_eq!(tag, rows(&dir)[0]["boot_ns"].as_u64());
        assert_eq!(rows(&dir).len(), 5);
        QueueOutcome::Queued
    });
    a.complete(&Err("late commit failure".into()), false);
    a.submit(None, |_| QueueOutcome::Queued);
    a.complete(&flipped(None), false);
    let r = rows(&dir);
    assert_eq!(r.len(), 7);
    assert_eq!(r[1]["phase"], "deferred");
    assert_eq!(r[1]["ok"], false);
    assert_eq!(r[1]["error"], "resume: busy");
    assert_eq!(r[4]["crtc"], 35);
    assert_eq!(r[4]["ok"], true);
    assert_eq!(r[5]["commit_pending"], false);
    assert_eq!(r[5]["phase"], "queued");
    assert_eq!(r[6]["submission_ns"], r[0]["boot_ns"]);
    assert_eq!(r[6]["crtc"], 34);
    assert_eq!(r[6]["phase"], "end");
    assert_eq!(r[6]["ok"], false);
    assert_eq!(r[6]["error"], "late commit failure");
    assert_eq!(r[6]["retry_count"], 1);
    assert!(r[6]["elapsed_ms"].is_number());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn watchdog_rekicks_keep_activate_session_in_the_trail() {
    let dir = fixture();
    point("ActivateSession");
    let mut s = Submission::default();
    let deferred = |_| QueueOutcome::DeferredToWatchdog("resume: busy".into());
    s.submit(modeset(34), deferred);
    for _ in 0..1_000 {
        s.submit(modeset(34), deferred);
    }
    let r = rows(&dir);
    assert!(r.len() <= 3, "expected at most three rows, got {}", r.len());
    assert!(r.iter().any(|r| r["event"] == "ActivateSession"));
    assert_eq!(r[1]["phase"], "start");
    assert_eq!(r[2]["phase"], "deferred");
    assert!(r.iter().all(|r| r.get("retry_count").is_none()));

    s.cancel("session paused");
    let r = rows(&dir);
    assert_eq!(r.len(), 4);
    assert_eq!(r[3]["phase"], "end");
    assert_eq!(r[3]["retry_count"], 1_000);
    assert_eq!(r[3]["first_ts"], r[1]["ts"]);
    assert!(r[3]["last_ts"].is_string());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn deferred_retry_records_changes_to_commit_pending_and_error() {
    let dir = fixture();
    let mut s = Submission::default();
    let busy = |_| QueueOutcome::DeferredToWatchdog("busy".into());
    s.submit(modeset(34), busy);
    s.submit(None, busy);
    s.submit(None, busy);
    s.submit(None, |_| QueueOutcome::DeferredToWatchdog("master".into()));
    let r = rows(&dir);
    assert_eq!(r.len(), 4);
    assert_eq!(r[1]["phase"], "deferred");
    assert_eq!(r[1]["commit_pending"], true);
    assert_eq!(r[2]["phase"], "deferred");
    assert_eq!(r[2]["commit_pending"], false);
    assert_eq!(r[2]["error"], "busy");
    assert_eq!(r[3]["phase"], "deferred");
    assert_eq!(r[3]["error"], "master");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn older_frame_can_trigger_submit_but_cannot_confirm_the_modeset() {
    let dir = fixture();
    let mut s = Submission::default();
    let mut id = None;
    s.submit(modeset(34), |tag| {
        id = tag;
        QueueOutcome::Queued
    });
    s.complete(&flipped(None), false);
    s.submit(None, |tag| {
        assert_eq!(tag, None);
        QueueOutcome::Queued
    });
    s.complete(&flipped(id), false);
    let r = rows(&dir);
    assert_eq!(r.len(), 4);
    assert_eq!(r[2]["phase"], "submitted");
    assert_eq!(r[3]["phase"], "end");
    assert_eq!(r[3]["ok"], true);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn retries_rescue_and_teardown_report_terminal_failures_once() {
    let dir = fixture();
    let mut s = Submission::default();
    s.submit(modeset(34), |_| {
        QueueOutcome::DeferredToWatchdog("busy".into())
    });
    s.submit(modeset(34), |_| QueueOutcome::Failed("rejected".into()));
    s.submit(modeset(34), |_| QueueOutcome::Queued);
    let id = rows(&dir).last().unwrap()["submission_ns"].as_u64();
    s.complete(&flipped(id), true);
    s.submit(modeset(34), |_| QueueOutcome::Queued);
    s.complete(&Ok(None), false);
    s.submit(modeset(34), |_| {
        QueueOutcome::DeferredToWatchdog("master".into())
    });
    pause(|| s.cancel("session paused"));
    s.cancel("output removed");
    let ends: Vec<_> = rows(&dir)
        .into_iter()
        .filter(|r| r["phase"] == "end")
        .collect();
    assert_eq!(ends.len(), 4);
    assert!(ends.iter().all(|r| r["ok"] == false));
    assert_eq!(ends[0]["error"], "rejected");
    assert_eq!(ends[1]["completion"], "idle_rescue");
    assert_eq!(ends[2]["error"], "frame_submitted returned no frame");
    assert_eq!(ends[3]["error"], "session paused");
    std::fs::remove_dir_all(dir).unwrap();
}

fn fixture() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("handover-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    TRAIL.with_borrow_mut(|t| {
        *t = Some(Trail::new(
            dir.join("handover-wayland-example.jsonl"),
            "wayland-example".into(),
        ))
    });
    dir
}
fn path(dir: &std::path::Path) -> PathBuf {
    dir.join("handover-wayland-example.jsonl")
}
fn rows(dir: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(path(dir))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}
#[test]
fn encoding_and_activate_start_is_synced_before_commit() {
    let dir = fixture();
    let result = run(
        vec![row(
            "ReclaimModeset",
            Some(12),
            Some(34),
            Some("1920x1080@60".into()),
        )],
        || {
            let r = rows(&dir);
            assert_eq!(r.len(), 1);
            assert_eq!(r[0]["phase"], "start");
            // run returns from emit only after write_all + sync_data succeed.
            TRAIL.with_borrow(|t| assert!(!t.as_ref().unwrap().disabled));
            Err::<(), _>("example error\nquoted: \"".into())
        },
    );
    assert!(result.is_err());
    let r = rows(&dir);
    assert_eq!(r[1]["ok"], false);
    assert_eq!(r[1]["error"], "example error\nquoted: \"");
    assert_eq!(r[1]["connector"], 12);
    assert_eq!(r[1]["crtc"], 34);
    assert_eq!(r[1]["socket"], "wayland-example");
    assert!(r[1]["elapsed_ms"].is_number());
    let ts = r[1]["ts"].as_str().unwrap();
    assert_eq!(ts.len(), 24);
    assert!(ts.ends_with('Z'));
    assert!(r[1]["boot_ns"].as_u64().unwrap() > 0);
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn pause_defers_every_row_until_display_and_input_finish() {
    let dir = fixture();
    pause(|| {
        run(vec![row("CrtcClear", None, Some(34), None)], || Ok(())).unwrap();
        point("DisplayPaused");
        point("InputSuspended");
        assert!(!path(&dir).exists());
    });
    let r = rows(&dir);
    assert_eq!(r.len(), 5);
    assert_eq!(r[0]["event"], "PauseSession");
    assert_eq!(r[4]["event"], "InputSuspended");
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn rotation_keeps_one_previous_file() {
    let dir = fixture();
    let mut r = row("Example", None, None, None);
    r["data"] = json!("x".repeat(400_000));
    for _ in 0..5 {
        emit(r.clone());
    }
    assert_eq!(rows(&dir).len(), 1);
    let previous = path(&dir).with_extension("jsonl.1");
    assert!(std::fs::metadata(&previous).unwrap().len() <= LIMIT);
    assert_eq!(
        std::fs::read_to_string(previous).unwrap().lines().count(),
        2
    );
    assert!(std::fs::metadata(path(&dir)).unwrap().len() <= LIMIT);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    r["data"] = json!("x".repeat(LIMIT as usize));
    emit(r);
    assert_eq!(rows(&dir).len(), 1);
    point("ActivateSession");
    let r = rows(&dir);
    assert_eq!(r.len(), 2);
    assert_eq!(r[1]["event"], "ActivateSession");
    assert!(std::fs::metadata(path(&dir)).unwrap().len() <= LIMIT);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn oversized_live_file_is_truncated_without_rotating_it() {
    let dir = fixture();
    let live = path(&dir);
    let previous = live.with_extension("jsonl.1");
    let original = b"{\"event\":\"VtWatch\"}\n";
    std::fs::write(&previous, original).unwrap();
    std::fs::write(&live, vec![b'x'; LIMIT as usize + 1]).unwrap();
    point("ActivateSession");
    let r = rows(&dir);
    assert_eq!(r.len(), 1);
    assert_eq!(r[0]["event"], "ActivateSession");
    assert!(std::fs::metadata(&live).unwrap().len() <= LIMIT);
    assert_eq!(std::fs::read(&previous).unwrap().as_slice(), original);
    std::fs::remove_dir_all(dir).unwrap();
}
#[test]
fn unwritable_directory_warns_once_and_never_blocks_session() {
    let dir = fixture();
    // A regular file as parent deterministically refuses writes, even as root.
    let blocker = dir.join("not-a-directory");
    std::fs::write(&blocker, "fixture").unwrap();
    TRAIL.with_borrow_mut(|t| t.as_mut().unwrap().path = blocker.join("trail.jsonl"));
    let mut paused = false;
    pause(|| {
        point("DisplayPaused");
        paused = true;
    });
    assert!(paused);
    let mut activated = false;
    run(vec![row("ReclaimModeset", None, None, None)], || {
        activated = true;
        Ok(())
    })
    .unwrap();
    assert!(activated);
    TRAIL.with_borrow(|t| assert_eq!(t.as_ref().unwrap().warnings, 1));
    std::fs::remove_dir_all(dir).unwrap();
}
