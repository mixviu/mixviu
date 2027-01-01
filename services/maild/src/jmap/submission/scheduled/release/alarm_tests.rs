// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

use super::*;
use crate::db::{DavPrecondition, calendar};
use crate::jmap::submission::scheduled::tests::{draft, fixture, hold, request};

#[cfg(target_os = "linux")]
#[tokio::test]
async fn one_realtime_timer_takes_the_earlier_deadline_in_either_order() {
    use std::os::fd::AsRawFd;

    for (mail, reminder) in [(600, 120), (120, 600)] {
        let (_dir, built) = fixture().await;
        let state = built.app_state.clone();
        drop(built);
        let args = request(draft(&state), &mail.to_string(), &["bob@example.com"]);
        hold(&state, args).await;
        add(&state, 1, (Utc::now().timestamp() + reminder) * 1000).await;
        let timer = RealtimeTimer::new().unwrap();
        // One outstanding write notification returns control after arming.
        state.db.scheduled_wake.notify_one();
        run_step(&state, &timer, &mut alarms::Pass::default())
            .await
            .unwrap();
        let mut spec = std::mem::MaybeUninit::<libc::itimerspec>::uninit();
        // SAFETY: the timer owns the descriptor and the output is writable.
        assert_eq!(
            unsafe { libc::timerfd_gettime(timer.0.get_ref().as_raw_fd(), spec.as_mut_ptr()) },
            0
        );
        // SAFETY: timerfd_gettime succeeded.
        let left = unsafe { spec.assume_init() }.it_value.tv_sec;
        assert!((90..=121).contains(&left), "timer armed for {left}s");
    }
}

async fn add(state: &AppState, count: usize, at: i64) {
    let db = &state.db;
    let cal = calendar::create_calendar(&db.conn, 1, "Alarm test", None, None, None, &["todo"])
        .await
        .unwrap();
    {
        let conn = db.conn.lock().unwrap();
        calendar::alarm::ready(&conn, 1).unwrap();
        conn.execute(
            "UPDATE calendar_item_window SET ready=1 WHERE account_id=1",
            [],
        )
        .unwrap();
    }
    let trigger = DateTime::<Utc>::from_timestamp_millis(at)
        .unwrap()
        .format("%Y%m%dT%H%M%SZ");
    for n in 0..count {
        let raw = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:{n}\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER;VALUE=DATE-TIME:{trigger}\r\nEND:VALARM\r\nEND:VTODO\r\nEND:VCALENDAR\r\n"
        );
        calendar::conditional_upsert_event_by_uid(
            &db.conn,
            1,
            cal,
            &n.to_string(),
            &json!({(davproto::ical::RAW_ICAL_KEY):raw}),
            &DavPrecondition::default(),
        )
        .await
        .unwrap();
    }
}

fn changes(state: &AppState) -> i64 {
    state
        .db
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(DISTINCT object_id) FROM changelog WHERE object_type='Alarm'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn startup_after_missed_deadline_takes_64_then_yields_and_pushes_once() {
    let (_dir, built) = fixture().await;
    let state = built.app_state.clone();
    drop(built);
    let due = (Utc::now().timestamp() + 3600) * 1000;
    add(&state, 65, due).await;
    let mut rx = state.state_tx.subscribe(1).unwrap();
    let mut pass = alarms::Pass::default();
    assert_eq!(pass.step(&state, due - 1).await, Some(due));
    assert_eq!(changes(&state), 0);
    // A new scheduler has no in-memory record of the due time.
    let mut restarted = alarms::Pass::default();
    restarted.step(&state, due + 1000).await;
    assert_eq!(changes(&state), 64);
    assert!(rx.try_recv().is_err());
    restarted.step(&state, due + 1000).await;
    assert_eq!(changes(&state), 65);
    let frame = rx.try_recv().unwrap();
    assert_eq!(
        frame.changed["Alarm"],
        changelog::current_state(&state.db.conn, 1, "Alarm")
            .await
            .unwrap()
    );
    assert_eq!(restarted.step(&state, due + 1000).await, None);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn a_clock_set_back_brings_the_alarm_back_and_waits_no_longer() {
    let (_dir, built) = fixture().await;
    let state = built.app_state.clone();
    drop(built);
    let now = Utc::now().timestamp_millis();
    let due = (now / 1000 + 3600) * 1000;
    add(&state, 1, due).await;
    let mut pass = alarms::Pass::default();
    pass.step(&state, due + 1000).await;
    assert_eq!(pass.step(&state, due + 1000).await, None);
    let mut next = None;
    for _ in 0..500 {
        next = pass.step(&state, now).await;
        if next.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(next, Some(due));

    let sql = |sql: &str| state.db.conn.lock().unwrap().execute_batch(sql).unwrap();
    sql("ALTER TABLE calendar_alarm RENAME TO away");
    let retry = pass.step(&state, due).await.unwrap();
    assert_eq!(retry, due + 60_000);
    sql("ALTER TABLE away RENAME TO calendar_alarm");
    assert_ne!(pass.step(&state, now).await, Some(retry));
}

#[tokio::test]
async fn alarm_failure_waits_sixty_seconds_without_delaying_a_send_and_vice_versa() {
    for fail_alarm in [true, false] {
        let (_dir, built) = fixture().await;
        let state = built.app_state.clone();
        drop(built);
        hold(&state, request(draft(&state), "300", &["bob@example.com"])).await;
        let now = Utc::now().timestamp_millis();
        add(&state, 1, now - 1000).await;
        let sql = |sql: &str| state.db.conn.lock().unwrap().execute_batch(sql).unwrap();
        sql(&format!(
            "UPDATE scheduled_submissions SET due_ms={}",
            now - 1000
        ));
        sql(if fail_alarm {
            "CREATE TRIGGER fault BEFORE INSERT ON changelog WHEN NEW.object_type='Alarm'
             BEGIN SELECT RAISE(ABORT,'alarm fault'); END"
        } else {
            "CREATE TRIGGER fault BEFORE UPDATE ON scheduled_submissions WHEN NEW.phase='released'
             BEGIN SELECT RAISE(ABORT,'send fault'); END"
        });
        let mut pass = alarms::Pass::default();
        let timer = RealtimeTimer::new().unwrap();
        let result = run_step(&state, &timer, &mut pass).await;
        sql("DROP TRIGGER fault");
        if fail_alarm {
            result.unwrap();
            assert_eq!(phases(&state)[0].1, "released");
            let retry = pass.step(&state, now + 59_999).await.unwrap();
            assert!(retry >= now + 60_000);
            assert_eq!(changes(&state), 0);
            pass.step(&state, retry).await;
            assert_eq!(changes(&state), 1);
        } else {
            assert!(result.is_err());
            assert_eq!(phases(&state)[0].1, "held");
            assert_eq!(changes(&state), 1);
        }
    }
}
