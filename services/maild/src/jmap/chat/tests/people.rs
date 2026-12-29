// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

const ANN: &str = "ann@example.com";

impl Fixture {
    fn letter(&self, account: i32, folder: ContainerId, headers: &str, at: i64) -> String {
        let raw = format!("{headers}\r\nSubject: note {at}\r\n\r\nlunch\r\n");
        let blob = self.store.put_blob(raw.as_bytes()).unwrap();
        self.store.append_emails(account,folder,vec![import(blob,&parse(raw.as_bytes()).unwrap(),at)])
            .unwrap()[0].0.0.to_string()
    }

    async fn person(&self, account: i32, address: &str) -> Value {
        email::query(&self.db,&self.store,account,json!({(PROPERTY):{"show":"all","person":address}})).await.unwrap()
    }
}

#[tokio::test]
async fn person_exact_headers_and_folders() {
    let f = Fixture::new().await;
    assert_eq!(f.person(f.alice, ANN).await["total"], 0);
    let inbox = f.mailbox(f.alice,"Inbox",Some("\\Inbox"));
    let sent = f.mailbox(f.alice,"Sent",Some("\\Sent"));
    let archive = f.mailbox(f.alice,"Archive",Some("\\Archive"));
    let from = f.letter(f.alice,inbox,"From: ANN@example.com",1);
    let before = f.person(f.alice,ANN).await;
    assert_eq!(before["ids"],json!([from]));
    let to = f.letter(f.alice,sent,"From: alice@example.com\r\nTo: bob@example.com, Ann <ann@example.com>",2);
    assert_ne!(before["queryState"],f.person(f.alice,ANN).await["queryState"]);
    f.store.add_memberships(f.alice,item(&json!(to)),&[archive]).unwrap();
    let cc = f.letter(f.alice,archive,"From: bob@example.com\r\nCc: ann@example.com",3);
    for name in ["Trash","Junk","Drafts"] {
        let folder = f.mailbox(f.alice,name,Some(&format!("\\{name}")));
        f.letter(f.alice,folder,"From: ann@example.com",4);
    }
    f.letter(f.alice,inbox,"From: \"ann@example.com\" <joann@example.com>\r\nTo: ann@sub.example.com\r\nBcc: ann@example.com\r\nReply-To: ann@example.com",5);
    let page = f.person(f.alice,"Ann@EXAMPLE.com").await;
    assert_eq!(page["ids"],json!([cc,to,from]));
    assert_eq!(page["total"],3);
    for bad in [json!(""),json!("ann"),json!("a@@b"),json!("Ann <ann@example.com>"),json!(null),json!([ANN])] {
        let err = email::query(&f.db,&f.store,f.alice,json!({(PROPERTY):{"show":"mail","person":bad}})).await.unwrap_err();
        assert_eq!(err.downcast_ref::<crate::jmap::types::JmapMethodError>().unwrap().error_type,"invalidArguments");
    }
}

#[tokio::test]
async fn person_pages_and_moved_line() {
    let f = Fixture::new().await;
    let inbox = f.mailbox(f.alice,"Inbox",Some("\\Inbox"));
    let archive = f.mailbox(f.alice,"Archive",Some("\\Archive"));
    let first = f.letter(f.alice,inbox,"From: bob@example.com",1);
    let other = f.letter(f.alice,archive,"From: alice@example.com\r\nTo: bob@example.com",1);
    let unrelated = f.letter(f.alice,inbox,"From: ann@example.com",2);
    let line = f.send(f.alice,start(BOB,"lunch")).await;
    let latest = f.send(f.alice,start(BOB,"later")).await;
    f.store.move_email(f.alice,item(&line["id"]),archive).unwrap();
    let plain = email::query(&f.db,&f.store,f.alice,json!({(PROPERTY):{"show":"mail"}})).await.unwrap();
    assert_eq!(plain["ids"],json!([unrelated,first]));
    for property in ["receivedAt","subject","from"] {
        for asc in [true,false] {
            for search in [false,true] {
                let mut args = json!({"filter":{"inMailbox":inbox.0.to_string()},"sort":[{"property":property,"isAscending":asc}],
                    (PROPERTY):{"show":"all","person":BOB},"limit":1});
                if search { args["filter"]["text"]=json!("lunch"); }
                let mut ids = Vec::new();
                for n in 0..=3 {
                    args["position"]=json!(n);
                    let page = email::query(&f.db,&f.store,f.alice,args.clone()).await.unwrap();
                    assert_eq!(page["total"],3);
                    assert_eq!(page["queryState"],plain["queryState"]);
                    if n == 3 { assert_eq!(page["ids"],json!([])); break; }
                    let id = page["ids"][0].as_str().unwrap();
                    if page["ids"][0]==latest["id"] && search {
                        assert_eq!(page[PROPERTY]["chats"][id]["matchSeq"],1);
                    }
                    ids.push(id.to_string());
                }
                ids.sort();
                let mut wanted = vec![first.clone(),other.clone(),latest["id"].as_str().unwrap().to_string()];
                wanted.sort();
                assert_eq!(ids,wanted);
            }
        }
    }
    let old = f.person(f.alice,BOB).await;
    let id = latest["chatId"].as_str().unwrap();
    f.chat_call(f.alice,"Chat/set",json!({"update":{(id):{"archivedTo":2}}})).await.unwrap();
    let new = f.person(f.alice,BOB).await;
    assert_ne!(old["queryState"],new["queryState"]);
    assert_eq!(new["total"],2);
}

#[tokio::test]
async fn person_current_group_only() {
    let f = Fixture::new().await;
    create_account(&f.db,ANN);
    let line = f.send(f.alice,json!({"to":[BOB,ANN],"lineId":Uuid::new_v4(),"text":"hello"})).await;
    let before = f.person(f.alice,BOB).await;
    assert_eq!(before["ids"],json!([line["id"]]));
    assert_eq!(f.person(f.bob,ALICE).await["total"],1);
    let members = before[PROPERTY]["chats"][line["id"].as_str().unwrap()]["members"].as_array().unwrap();
    let bob = members.iter().find(|m|m["email"]==BOB).unwrap();
    f.send(f.alice,json!({"id":line["chatId"],"lineId":Uuid::new_v4(),"text":"","remove":[bob["id"]]})).await;
    let after = f.person(f.alice,BOB).await;
    assert_ne!(before["queryState"],after["queryState"]);
    assert_eq!(after["total"],0);
    assert_eq!(f.person(f.bob,ALICE).await["total"],0);
    assert_eq!(f.person(f.alice,ANN).await["total"],1);
}
