// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;
use std::time::UNIX_EPOCH;

fn fixture() -> (tempfile::TempDir, History) {
    let temp = tempfile::tempdir().unwrap();
    let history = History::new(temp.path().join("history"), "example".into());
    (temp, history)
}

fn operation(history: &mut History, reference: &str) -> u64 {
    history
        .append("example-node", "start", json!(reference), json!({}))
        .unwrap()
}

#[test]
fn sequence_and_reference_survive_restart() {
    let (_temp, mut history) = fixture();
    let before = operation(&mut history, "op1");
    let dir = history.dir.clone();
    drop(history);
    let mut replay = History::new(dir, "example".into());
    let after = operation(&mut replay, "op2");
    assert!(after > before);
    let page = replay
        .query(Query {
            after_seq: before,
            limit: Some(1),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(page.next_after_seq, Some(before + 1));
    let page = replay
        .query(Query {
            after_seq: page.next_after_seq.unwrap(),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(page.rows[0].reference, "op2");
    assert_eq!(page.next_after_seq, None);
}

#[test]
fn torn_last_row_preserves_the_prefix_and_records_a_gap() {
    let (_temp, mut history) = fixture();
    let before = operation(&mut history, "op1");
    let old = history.segment.clone();
    let dir = history.dir.clone();
    OpenOptions::new()
        .append(true)
        .open(&old)
        .unwrap()
        .write_all(b"{\"seq\":9")
        .unwrap();
    drop(history);
    let mut replay = History::new(dir, "example".into());
    assert_eq!(replay.query(Query::default()).unwrap().history, "degraded");
    let after = operation(&mut replay, "op2");
    assert!(after > before);
    assert_ne!(replay.segment, old);
    let page = replay
        .query(Query {
            after_seq: before,
            ..Query::default()
        })
        .unwrap();
    assert!(
        page.rows
            .iter()
            .any(|row| row.kind == "gap" && row.data["reason"] == "torn_row")
    );
    assert!(page.rows.iter().any(|row| row.reference == "op2"));
    assert_eq!(page.history, "ok");
    let dir = replay.dir.clone();
    drop(replay);
    assert_eq!(
        History::new(dir, "example".into())
            .query(Query::default())
            .unwrap()
            .history,
        "ok"
    );
}

#[test]
fn old_cursor_starts_at_oldest_kept_row_and_reports_pruning() {
    let (_temp, mut history) = fixture();
    let start = operation(&mut history, "expired");
    private(&history.segment, false)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    history.day.clear();
    operation(&mut history, "retained");
    history.day.clear();
    operation(&mut history, "latest");
    let page = history
        .query(Query {
            after_seq: 1,
            ..Query::default()
        })
        .unwrap();
    assert!(page.rows.iter().all(|row| row.seq > start));
    assert!(
        page.rows
            .iter()
            .any(|row| row.data["reason"] == "prune" && row.data["dropped"] == 2)
    );
}

#[test]
fn vanished_segment_does_not_interrupt_pruning() {
    let (_temp, mut history) = fixture();
    operation(&mut history, "expired");
    let old = history.segment.clone();
    history.day.clear();
    operation(&mut history, "retained");
    let gone = history.dir.join("0001.jsonl");
    private(&old, false)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    private(&gone, true).unwrap();
    let files = history.files().unwrap();
    fs::remove_file(gone).unwrap();
    let (paths, dropped) = history.prune_plan(files, SystemTime::now()).unwrap();
    assert_eq!(paths.as_slice(), std::slice::from_ref(&old));
    assert_eq!(dropped, 2);
    assert!(old.exists());
}

#[test]
fn unwritable_target_refuses_append_and_recovers_with_drop_count() {
    let (_temp, mut history) = fixture();
    let before = operation(&mut history, "op1");
    let blocked = history.segment.clone();
    let renamed = blocked.with_extension("saved");
    fs::rename(&blocked, &renamed).unwrap();
    fs::create_dir(&blocked).unwrap();
    assert!(
        history
            .append("example-node", "start", json!("lost"), json!({}))
            .is_err()
    );
    fs::remove_dir(&blocked).unwrap();
    fs::rename(renamed, blocked).unwrap();
    assert_eq!(history.query(Query::default()).unwrap().history, "degraded");
    operation(&mut history, "op2");
    let page = history
        .query(Query {
            after_seq: before,
            ..Query::default()
        })
        .unwrap();
    assert!(
        page.rows
            .iter()
            .any(|row| row.data["reason"] == "write_failure" && row.data["dropped"] == 1)
    );
    assert!(page.rows.iter().all(|row| row.reference != "lost"));
}

#[test]
fn full_disk_first_write_leaves_no_segments_or_reused_sequence() {
    let (_temp, mut history) = fixture();
    let before = operation(&mut history, "before");
    let files = history.files().unwrap();
    history.day.clear();
    history.fail_first_write = true;
    for _ in 0..200 {
        let error = history
            .append("example-node", "start", json!("lost"), json!({}))
            .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ENOSPC));
        assert_eq!(history.files().unwrap(), files);
    }
    assert_eq!(history.query(Query::default()).unwrap().history, "degraded");
    let dir = history.dir.clone();
    drop(history);
    let mut replay = History::new(dir, "example".into());
    assert_eq!(operation(&mut replay, "after"), before + 2);
}

#[test]
fn failed_prune_gap_preserves_rows_and_reports_degradation() {
    let (_temp, mut history) = fixture();
    let before = operation(&mut history, "old");
    let old = history.segment.clone();
    private(&old, false)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    history.day.clear();
    operation(&mut history, "keep");
    history.day.clear();
    history.fail_first_write = true;
    assert!(
        history
            .append("example-node", "start", json!("lost"), json!({}))
            .is_err()
    );
    assert!(old.exists());
    assert!(history.prune_pending);
    let page = history.query(Query::default()).unwrap();
    assert_eq!(page.history, "degraded");
    assert!(page.rows.iter().any(|row| row.seq == before));
    history.fail_first_write = false;
    operation(&mut history, "after");
    assert!(!old.exists());
    let dir = history.dir.clone();
    drop(history);
    let page = History::new(dir, "example".into())
        .query(Query::default())
        .unwrap();
    assert_eq!(page.history, "ok");
    assert!(
        page.rows
            .iter()
            .any(|row| row.data["reason"] == "prune" && row.data["dropped"] == 2)
    );
}

#[test]
fn covered_prune_retries_on_later_appends_without_a_second_gap() {
    let (_temp, mut history) = fixture();
    let expired_through = operation(&mut history, "expired");
    let old = history.segment.clone();
    private(&old, false)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    history.day.clear();
    operation(&mut history, "anchor");
    history.day.clear();
    history.blocked_unlink = Some(old.clone());
    operation(&mut history, "gap first");
    assert!(old.exists());
    history.day.clear();
    operation(&mut history, "retry at rotation");
    let page = history.query(Query::default()).unwrap();
    assert_eq!(page.history, "ok");
    assert!(page.rows.iter().all(|row| row.seq > expired_through));
    let gaps: Vec<_> = page
        .rows
        .iter()
        .filter(|row| row.data["reason"] == "prune")
        .collect();
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].data["dropped"], 2);
    assert!(old.exists());
    history.blocked_unlink = None;
    operation(&mut history, "retry without rotation");
    assert!(!old.exists());
}

#[test]
fn older_empty_segments_are_pruned_without_losing_the_sequence_anchor() {
    let (_temp, mut history) = fixture();
    let before = operation(&mut history, "anchor");
    let anchor = history.segment.clone();
    let old_empty = history.dir.join("0000.jsonl");
    let new_empty = history.dir.join("9999.jsonl");
    private(&old_empty, true).unwrap();
    private(&new_empty, true).unwrap();
    history.day.clear();
    let after = operation(&mut history, "rotate");
    assert!(after > before);
    assert!(!old_empty.exists());
    assert!(new_empty.exists());
    assert!(anchor.exists());
}

#[test]
fn clock_rollback_does_not_reorder_selection_or_reuse_sequences() {
    let (_temp, mut history) = fixture();
    let today = SystemTime::now();
    let yesterday = today - Duration::from_secs(86_400);
    let seq = history
        .append_at("example-node", "start", json!("first"), json!({}), today)
        .unwrap();
    let next = history
        .append_at(
            "example-node",
            "start",
            json!("second"),
            json!({}),
            yesterday,
        )
        .unwrap();
    let limited = history
        .query(Query {
            limit: Some(2),
            ..Query::default()
        })
        .unwrap();
    assert_eq!(limited.next_after_seq, Some(seq));
    let full = history.query(Query::default()).unwrap();
    assert_eq!(full.rows[0].seq, next);
    let bounded = history
        .query(Query {
            since_utc: Some(DateTime::from(today - Duration::from_secs(1))),
            ..Query::default()
        })
        .unwrap();
    assert!(bounded.rows.iter().all(|row| row.seq <= seq));
}
