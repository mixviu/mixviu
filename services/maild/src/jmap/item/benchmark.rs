// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use super::*;
use crate::mailstore::{EmailEnvelope, EmailImport, MailStore, account_id_to_setid};
use mds::{BlobHash, ContainerAttrs, ContainerId, Flags, Tags};
use rusqlite::{Connection, ToSql, params};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

const PERSON: &str = "member@example.org";
const RAW: &[u8] = b"From: member@example.org\r\nTo: owner@example.org\r\nSubject: Inbox message\r\n\r\nThe representative message body.\r\n";
static PLANS: AtomicBool = AtomicBool::new(false);
static SPARSE: AtomicBool = AtomicBool::new(false);

pub(crate) fn page_plan(db: &Connection, source: &str, query: &str, values: &[(&str, &dyn ToSql)]) {
    if !PLANS.load(Ordering::Relaxed) {
        return;
    }
    let mut stmt = db.prepare(&format!("EXPLAIN QUERY PLAN {query}")).unwrap();
    let lines = stmt
        .query_map(values, |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    println!("ITEM_PLAN {source} {}", lines.join(" | "));
    if SPARSE.load(Ordering::Relaxed) && source == "mail past" {
        assert!(
            !lines.iter().any(|step| step.contains("mail_items_by_time")),
            "sparse Inbox page must avoid seeking the account-wide item index"
        );
    }
}

async fn sparse_inbox(db: &Db, root: &std::path::Path, now: i64) {
    let store = Arc::new(SqliteMailStore::new(
        Arc::new(mds::SqliteCasMds::open(root.join("sparse")).unwrap()),
        "example.org",
    ));
    let inbox = store
        .create_mailbox(
            1,
            "Inbox",
            None,
            ContainerAttrs {
                special_use: Some("\\Inbox".into()),
                subscribed: false,
                extra: json!({}),
            },
        )
        .unwrap();
    let elsewhere = store
        .create_mailbox(
            1,
            "Elsewhere",
            None,
            ContainerAttrs {
                special_use: None,
                subscribed: false,
                extra: json!({}),
            },
        )
        .unwrap();
    let blob = store.put_blob(RAW).unwrap();
    store.mds().with_set_tx(&account_id_to_setid(1), |tx| {
        let db = tx.tx();
        let seed = || -> rusqlite::Result<()> {
            db.execute(
                "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<101000)
                 INSERT INTO item(id,blob_hash,size_bytes,received_at)
                 SELECT printf('%012x',i),?1,?2,?3-i FROM n",
                params![mds::blob::hex(&blob), RAW.len() as i64, now],
            )?;
            db.execute(
                "INSERT INTO membership(item_id,container_id,seq,change_seq,added_at)
                 SELECT id,CASE WHEN ?3-received_at>100000 THEN ?1 ELSE ?2 END,
                 ?3-received_at,?3-received_at,received_at FROM item",
                params![inbox.0.to_string(), elsewhere.0.to_string(), now],
            )?;
            db.execute("INSERT INTO mail_search(item_id, subject)
                         SELECT id,'rareword' FROM item WHERE ?1-received_at IN (10,100001,100500,101000)", [now])?;
            db.execute_batch("ANALYZE")
        };
        seed().map_err(|e| mds::Error::Other(e.to_string()))
    }).unwrap();
    let first = json!({"sides":["past"],"show":["mail"],"limit":50});
    let mut resume = first.clone();
    for _ in 0..19 {
        let reply = query(db, &store, 1, resume).await.unwrap();
        resume = json!({"limit":50,"cursor":reply["past"]["cursor"]});
    }
    let search = json!({"sides":["past"],"show":["mail"],"limit":50,"text":"rareword"});
    for (case, args, expected) in [
        ("first", first, 50),
        ("last", resume, 50),
        ("rare", search, 3),
    ] {
        let mut elapsed = Vec::new();
        for _ in 0..25 {
            let start = Instant::now();
            let reply = query(db, &store, 1, args.clone()).await.unwrap();
            elapsed.push(start.elapsed());
            assert_eq!(reply["past"]["rows"].as_array().unwrap().len(), expected);
            if case == "last" {
                assert!(reply["past"]["cursor"].is_null());
            }
        }
        elapsed.sort_unstable();
        let (median, p95) = (elapsed[12], elapsed[23]);
        println!(
            "ITEM_SPARSE {case} median_ms={:.3} p95_ms={:.3}",
            median.as_secs_f64() * 1000.0,
            p95.as_secs_f64() * 1000.0
        );
        assert!(median < Duration::from_millis(50) && p95 < Duration::from_millis(100));
        SPARSE.store(true, Ordering::Relaxed);
        PLANS.store(true, Ordering::Relaxed);
        let result = query(db, &store, 1, args).await;
        PLANS.store(false, Ordering::Relaxed);
        SPARSE.store(false, Ordering::Relaxed);
        result.unwrap();
    }
}

async fn common_inbox(db: &Db, store: &Arc<SqliteMailStore>) {
    store
        .mds()
        .with_set_tx(&account_id_to_setid(1), |tx| {
            let indexed = tx
                .tx()
                .execute(
                    "INSERT INTO mail_search(item_id,subject)
                     SELECT i.id,'commonword' FROM item i WHERE NOT EXISTS(
                         SELECT 1 FROM mail_chat_lines l WHERE l.item_id=i.id)",
                    [],
                )
                .unwrap();
            assert_eq!(indexed, 100_000);
            Ok(())
        })
        .unwrap();
    let first = json!({"sides":["past"],"show":["mail"],"text":"commonword","limit":50});
    let mut deep = first.clone();
    for page_number in 0..20 {
        let reply = query(db, store, 1, deep).await.unwrap();
        assert_eq!(reply["past"]["rows"].as_array().unwrap().len(), 50);
        assert!(reply["past"]["cursor"].is_string());
        if page_number == 0 {
            assert_eq!(reply["past"]["total"], 200);
        }
        deep = json!({"limit":50,"cursor":reply["past"]["cursor"]});
    }
    let mut within_limits = true;
    for (depth, args) in [(1, first), (21, deep)] {
        let mut elapsed = Vec::new();
        for _ in 0..25 {
            let start = Instant::now();
            let reply = query(db, store, 1, args.clone()).await.unwrap();
            elapsed.push(start.elapsed());
            assert_eq!(reply["past"]["rows"].as_array().unwrap().len(), 50);
        }
        elapsed.sort_unstable();
        let (median, p95) = (elapsed[12], elapsed[23]);
        println!(
            "ITEM_COMMON depth={depth} median_ms={:.3} p95_ms={:.3}",
            median.as_secs_f64() * 1000.0,
            p95.as_secs_f64() * 1000.0,
        );
        within_limits &= median < Duration::from_millis(50) && p95 < Duration::from_millis(100);
        PLANS.store(true, Ordering::Relaxed);
        let result = query(db, store, 1, args).await;
        PLANS.store(false, Ordering::Relaxed);
        result.unwrap();
    }
    assert!(
        within_limits,
        "common Inbox search exceeded the contract's limits"
    );
}

fn fill_mail(store: &SqliteMailStore, now: i64) -> (ContainerId, BlobHash) {
    let inbox = store
        .create_mailbox(
            1,
            "Inbox",
            None,
            ContainerAttrs {
                special_use: Some("\\Inbox".into()),
                subscribed: false,
                extra: json!({}),
            },
        )
        .unwrap();
    let blob = store.put_blob(RAW).unwrap();
    let set = account_id_to_setid(1);
    store.with_mail_tx(1, false, &set, |_| Ok(())).unwrap();
    store.mds().with_set_tx(&set, |tx| {
        let db = tx.tx();
        crate::mailstore::chat::create_schema(db)?;
        let seed = || -> rusqlite::Result<()> {
            db.execute_batch(
                "CREATE TEMP TABLE proof_seed(n INTEGER PRIMARY KEY);
                 WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n<105000)
                 INSERT INTO proof_seed SELECT n FROM seq;",
            )?;
            db.execute(
                "INSERT INTO item(id,blob_hash,size_bytes,received_at)
                 SELECT printf('00000000-0000-4000-a000-%012x',n),?1,?2,?3-1000*n FROM proof_seed",
                params![mds::blob::hex(&blob), RAW.len() as i64, now],
            )?;
            db.execute(
                "INSERT INTO membership(item_id,container_id,seq,change_seq,added_at)
                 SELECT printf('00000000-0000-4000-a000-%012x',n),?1,n,n,?2 FROM proof_seed",
                params![inbox.0.to_string(), now],
            )?;
            db.execute(
                "INSERT INTO mail_envelopes(item_id,from_addr,subject,message_id)
                 SELECT printf('00000000-0000-4000-a000-%012x',n),
                    CASE WHEN n%3=0 THEN ?1 ELSE printf('person-%d@example.org',n%5000) END,
                    'Inbox message', printf('proof-%d@example.org',n) FROM proof_seed",
                [PERSON],
            )?;
            db.execute_batch(
                "INSERT INTO mail_addresses(email,at,item_id,role,visible,sent,seen)
                 SELECT e.from_addr,i.received_at,i.id,1,1,0,0 FROM item i JOIN mail_envelopes e ON e.item_id=i.id;",
            )?;
            db.execute(
                "INSERT INTO mail_chats(chat_id,peer_key,topic,last_seq,newest_seq,newest_at,started_at,peer_address)
                 SELECT printf('chat-%05d',n),printf('peer-%05d',n),'Chat',1,1,?1-995*(n-100000),?1,
                    CASE WHEN n%3=0 THEN ?2 ELSE printf('person-%d@example.org',n%5000) END
                 FROM proof_seed WHERE n>100000",
                params![now, PERSON],
            )?;
            db.execute_batch(
                "INSERT INTO mail_chat_lines(chat_id,seq,line_id,item_id,mine,state)
                 SELECT printf('chat-%05d',n),1,printf('line-%05d',n),
                    printf('00000000-0000-4000-a000-%012x',n),0,'sent' FROM proof_seed WHERE n>100000;
                 DROP TABLE proof_seed;",
            )?;
            db.execute(
                "UPDATE item SET received_at=(SELECT c.newest_at FROM mail_chat_lines l
                 JOIN mail_chats c ON c.chat_id=l.chat_id WHERE l.item_id=item.id)
                 WHERE id IN (SELECT item_id FROM mail_chat_lines)", [],
            )?;
            db.execute("UPDATE container SET next_seq=105001 WHERE id=?1", [inbox.0.to_string()])?;
            db.execute_batch("ANALYZE;")?;
            Ok(())
        };
        seed().map_err(|error| mds::Error::Other(error.to_string()))
    }).unwrap();
    (inbox, blob)
}

fn mail_arrives(
    store: Arc<SqliteMailStore>,
    inbox: ContainerId,
    blob: BlobHash,
    stop: Arc<AtomicBool>,
) -> usize {
    let mut count = 0;
    while !stop.load(Ordering::Relaxed) {
        let envelope = EmailEnvelope {
            from: PERSON.into(),
            to: vec!["owner@example.org".into()],
            cc: vec![],
            bcc: vec![],
            reply_to: vec![],
            subject: "Incoming mail".into(),
            date: 0,
            message_id: None,
        };
        store
            .append_emails(
                1,
                inbox,
                vec![EmailImport {
                    blob,
                    envelope,
                    in_reply_to: Vec::new(),
                    flags: Flags(0),
                    tags: Tags::default(),
                    received_at: datetime::Utc::now().timestamp_millis(),
                }],
            )
            .unwrap();
        count += 1;
        std::thread::sleep(Duration::from_millis(15));
    }
    count
}

struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
// cargo test --release --locked -p maild --lib combined_list_release_proof -- --nocapture
async fn combined_list_release_proof() {
    let filling = Instant::now();
    let dir = tempfile::tempdir().unwrap();
    let db = Db::connect(
        dir.path().join("accounts.sqlite").to_str().unwrap(),
        dir.path().to_str().unwrap(),
    )
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let store = Arc::new(SqliteMailStore::new(
        Arc::new(mds::SqliteCasMds::open(dir.path().join("mail")).unwrap()),
        "example.org",
    ));
    let now = datetime::Utc::now().timestamp();
    {
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO accounts(id,email,password) VALUES(1,'owner@example.org','unused');
             INSERT INTO calendars(id,account_id,name) VALUES('cal',1,'Proof');
             INSERT INTO addressbooks(id,account_id,name) VALUES('ab',1,'Proof');
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<5000)
             INSERT INTO contacts(id,addressbook_id,account_id,uid,data,full_name,email)
             SELECT printf('person-%d',i),'ab',1,printf('person-%d',i),'{}',
                    printf('Person %d',i),printf('person-%d@example.org',i) FROM n;",
        )
        .unwrap();
        calendar::fill_benchmark_events(&conn, now, PERSON).unwrap();
        conn.execute_batch("ANALYZE").unwrap();
    }
    crate::jmap::alarm::release_proof(&db).await;
    let (inbox, blob) = fill_mail(&store, now * 1000);
    println!("ITEM_FILL seconds={:.3}", filling.elapsed().as_secs_f64());
    for (side, kind) in [("ahead", "todo"), ("past", "note")] {
        let args = json!({"sides":[side],"show":[kind],"limit":50});
        let reply = query(&db, &store, 1, args).await.unwrap();
        let ids = pim::wanted_mail(&reply);
        let mut timings = Vec::new();
        for _ in 0..25 {
            let clock = Instant::now();
            let found = store.linked_mail(1, &ids).unwrap();
            timings.push(clock.elapsed());
            assert!(!found.is_empty() && found.len() < ids.len());
        }
        timings.sort_unstable();
        println!(
            "ITEM_LINKS kind={kind} ids={} median_ms={:.3} p95_ms={:.3}",
            ids.len(),
            timings[12].as_secs_f64() * 1000.0,
            timings[23].as_secs_f64() * 1000.0
        );
        assert!(
            timings[23] < Duration::from_millis(5),
            "{kind} link lookup took {:?} at p95",
            timings[23]
        );
    }
    common_inbox(&db, &store).await;
    let mut scenarios = Vec::new();
    for side in ["ahead", "past"] {
        for (person, explicit_pim) in [(false, false), (true, false), (false, true)] {
            let filter = if person { json!([PERSON]) } else { json!([]) };
            let mut first = json!({"sides":[side],"person":filter,"limit":50});
            if explicit_pim {
                first["show"] = json!(["mail", "chat", "event", "todo", "note"]);
            }
            PLANS.store(true, Ordering::Relaxed);
            let reply = query(&db, &store, 1, first.clone()).await.unwrap();
            PLANS.store(false, Ordering::Relaxed);
            assert!(!reply["indexPending"].as_bool().unwrap());
            let mut cursor = reply[side]["cursor"].clone();
            for _ in 1..20 {
                let page = query(&db, &store, 1, json!({"cursor":cursor,"limit":50}))
                    .await
                    .unwrap();
                assert_eq!(page[side]["rows"].as_array().unwrap().len(), 50);
                cursor = page[side]["cursor"].clone();
                assert!(cursor.is_string());
            }
            scenarios.push((
                side,
                person,
                explicit_pim,
                first,
                json!({"cursor":cursor,"limit":50}),
            ));
        }
    }
    for incoming in [false, true] {
        let stop = Stop(Arc::new(AtomicBool::new(false)));
        let writer = incoming.then(|| {
            let (stop, store) = (stop.0.clone(), store.clone());
            tokio::task::spawn_blocking(move || mail_arrives(store, inbox, blob, stop))
        });
        for (side, person, explicit_pim, first, deep) in &scenarios {
            for (depth, args) in [(1, first), (21, deep)] {
                let mut samples = Vec::new();
                for _ in 0..25 {
                    let clock = Instant::now();
                    let reply = query(&db, &store, 1, args.clone()).await.unwrap();
                    samples.push(clock.elapsed());
                    assert_eq!(reply[*side]["rows"].as_array().unwrap().len(), 50);
                }
                samples.sort_unstable();
                let median = samples[samples.len() / 2];
                let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
                println!(
                    "ITEM_PROOF side={side} person={person} explicit_pim={explicit_pim} depth={depth} incoming={incoming} median_ms={:.3} p95_ms={:.3}",
                    median.as_secs_f64() * 1000.0,
                    p95.as_secs_f64() * 1000.0,
                );
                assert!(
                    median < Duration::from_millis(50) && p95 < Duration::from_millis(100),
                    "{side} person={person} explicit_pim={explicit_pim} depth={depth} incoming={incoming}: {median:?}, {p95:?}"
                );
            }
        }
        drop(stop);
        if let Some(writer) = writer {
            let count = writer.await.unwrap();
            println!("ITEM_ARRIVALS {count}");
            assert!(count > 0);
        }
    }
    sparse_inbox(&db, dir.path(), now * 1000).await;
}
