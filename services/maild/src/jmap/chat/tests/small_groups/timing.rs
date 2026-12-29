// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "optimised group measurements"]
async fn group_timings() {
    use crate::mailstore::chat::create_schema;
    let f = Fixture::new().await;
    let store = &f.store;
    let account = f.alice;
    let empty = |special_use: Option<&str>| ContainerAttrs {
        special_use: special_use.map(str::to_owned),
        subscribed: false,
        extra: json!({}),
    };
    let inbox = store
        .create_mailbox(account, "Inbox", None, empty(Some("\\Inbox")))
        .unwrap();
    let box_id = store
        .create_mailbox(account, "Chat", None, empty(None))
        .unwrap();
    let raw = b"From: sender@example.com\r\nTo: reader@example.com\r\nSubject: fixture\r\n\r\ncommon word";
    let message = mail_parser::MessageParser::default().parse(raw).unwrap();
    let blob = store.put_blob(raw).unwrap();
    for start in (0..20_000).step_by(500) {
        let imports = (start..start + 500)
            .map(|at| EmailImport {
                blob,
                envelope: email::build_envelope(&message),
                in_reply_to: Vec::new(),
                flags: Flags(0),
                tags: Tags::new(),
                received_at: at,
            })
            .collect();
        store.append_emails(account, inbox, imports).unwrap();
    }
    let keys: Vec<_> = {
        let conn = f.db.conn.lock().unwrap();
        (1..=200)
            .map(|n| {
                let key = uuid::Uuid::new_v4().to_string();
                conn.execute(
                    "INSERT INTO accounts(email,password,chat_key) VALUES(?1,'unused',?2)",
                    rusqlite::params![format!("peer{n}@example.com"), key],
                )
                .unwrap();
                key
            })
            .collect()
    };
    let set = account_id_to_setid(account);
    store.mds().with_set_tx(&set, |tx| {
            let db = tx.tx();
            create_schema(db)?;
            db.execute("INSERT INTO mail_chat_box VALUES (1,?1)",[box_id.0.to_string()]).unwrap();
            for (n,key) in keys.iter().enumerate() {
                db.execute("INSERT INTO mail_chats(chat_id,peer_key,last_seq,newest_seq,unread) VALUES(?1,?2,500,500,500)",
                    rusqlite::params![format!("20000000-0000-4000-8000-{n:012x}"),key]).unwrap();
            }
            db.execute_batch("
                CREATE TEMP TABLE chat_bench_line AS
                WITH RECURSIVE nums(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM nums WHERE n<99999)
                SELECT n,printf('10000000-0000-4000-8000-%012x',n) item_id,
                         printf('20000000-0000-4000-8000-%012x',n/500) chat_id FROM nums;
            ").unwrap();
            db.execute(
                "INSERT INTO item(id,blob_hash,size_bytes,received_at)
                 SELECT item_id,?1,?2,n+20000 FROM chat_bench_line",
                rusqlite::params![mds::blob::hex(&blob),raw.len() as i64],
            ).unwrap();
            db.execute(
                "INSERT INTO membership(item_id,container_id,seq,change_seq,flags,added_at)
                 SELECT item_id,?1,n+1,n+1,0,n+20000 FROM chat_bench_line",
                [box_id.0.to_string()],
            ).unwrap();
            db.execute_batch("
                INSERT INTO mail_chat_lines(chat_id,seq,line_id,item_id,mine,state)
                SELECT chat_id,n%500+1,item_id,item_id,0,'delivered' FROM chat_bench_line;
                UPDATE container SET next_seq=100001,change_seq=100001,exists_count=100000,unread_count=100000
                  WHERE id=(SELECT container_id FROM mail_chat_box);
            ").unwrap();
            db.execute(
                "INSERT INTO mail_search(item_id,account_id,body_text)
                 SELECT item_id,?1,'common word' FROM chat_bench_line",
                [account],
            ).unwrap();
            db.execute_batch("
                UPDATE mail_chats SET kind='group',peer_key='' WHERE chat_id IN
                    (SELECT chat_id FROM mail_chats ORDER BY chat_id DESC LIMIT 50);
                INSERT INTO mail_chat_line_info(chat_id,seq,sender,sent_id,revision)
                    SELECT chat_id,seq,json_object('key','author','email','peer1@example.com','name','Peer'),line_id,1
                    FROM mail_chat_lines JOIN mail_chats USING(chat_id) WHERE kind='group';
            ").unwrap();
            db.execute_batch("DROP TABLE chat_bench_line").unwrap();
            Ok(())
        }).unwrap();

    fn sample(values: &mut Vec<f64>, started: Instant, n: usize) {
        if n >= 10 {
            values.push(started.elapsed().as_secs_f64() * 1000.0);
        }
    }
    fn report(kind: &str, mut values: Vec<f64>) {
        values.sort_by(f64::total_cmp);
        assert_eq!(values.len(), 200);
        println!(
            "{kind} n=200 median_ms={:.3} p95_ms={:.3}",
            (values[99] + values[100]) / 2.0,
            values[189]
        );
        if kind == "last of five" {
            assert!(values[189] < 200.0, "delivery p95 was {} ms", values[189]);
        }
    }

    {
        let viewer = f.account(account);
        let mut db = f.db.conn.lock().unwrap();
        let tx = db.transaction().unwrap();
        for n in 150..200 {
            let id = format!("20000000-0000-4000-8000-{n:012x}");
            tx.execute("INSERT INTO chat_groups VALUES(?1,1)", [&id])
                .unwrap();
            for key in std::iter::once(&viewer.key).chain(&keys[..5]) {
                tx.execute("INSERT INTO chat_group_members SELECT ?1,chat_key,email,1,NULL FROM accounts WHERE chat_key=?2",params![id,key]).unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let mut args =
        json!({"filter":{"inMailbox":inbox.0.to_string()},"limit":100,"calculateTotal":true});
    for (kind, count) in [("plain", 20000), ("mixed", 20200), ("common", 20200)] {
        if kind == "mixed" {
            args[PROPERTY] = json!({"show":"all"})
        }
        if kind == "common" {
            args["filter"]["text"] = json!("common")
        }
        let mut times = Vec::new();
        for n in 0..210 {
            let start = Instant::now();
            let response = email::query(&f.db, store, account, args.clone())
                .await
                .unwrap();
            sample(&mut times, start, n);
            assert_eq!(response["total"], count);
            assert_eq!(response["ids"].as_array().unwrap().len(), 100);
            if kind == "mixed" {
                assert!(
                    response[PROPERTY]["chats"]
                        .as_object()
                        .unwrap()
                        .values()
                        .any(|v| v["members"].is_array())
                )
            }
        }
        report(kind, times)
    }
    let mut times = vec![];
    for n in 0..210 {
        let id = format!("20000000-0000-4000-8000-{:012x}", 150 + n % 50);
        let start = Instant::now();
        let page = f
            .chat_call(
                account,
                "Chat/lines",
                json!({"chatId":id,"after":499,"limit":1}),
            )
            .await
            .unwrap();
        sample(&mut times, start, n);
        assert_eq!(page["lines"][0]["seq"], 500);
    }
    report("single", times);
    let f = Arc::new(Fixture::new().await);
    let accounts = f.six();
    let id = f.send(f.alice, first(&[BOB, C, D, E, F])).await["chatId"].clone();
    let mut times = vec![];
    for n in 0..210 {
        if n % 50 == 0 {
            f.clear_rate()
        }
        let request = say(&id, &n.to_string());
        let start = Instant::now();
        f.send(f.alice, request).await;
        let mut reads = tokio::task::JoinSet::new();
        for &account in &accounts[1..] {
            let (f, id) = (f.clone(), id.clone());
            let expected = n.to_string();
            reads.spawn(async move {
                loop {
                    let page = f
                        .chat_call(
                            account,
                            "Chat/lines",
                            json!({"chatId":id,"after":n+1,"limit":1}),
                        )
                        .await
                        .unwrap();
                    if page["lines"][0]["text"] == expected {
                        break;
                    }
                    assert!(start.elapsed() < Duration::from_secs(10));
                    tokio::task::yield_now().await;
                }
            });
        }
        while let Some(read) = reads.join_next().await {
            read.unwrap()
        }
        sample(&mut times, start, n);
    }
    report("last of five", times)
}
