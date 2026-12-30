// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use std::collections::HashMap;

pub(in crate::jmap::chat) fn summary(db: &Connection, account: i32, id: &str) -> Result<Value> {
    let viewer = member(db, "id", account)?.ok_or(Refusal::Recipient)?;
    if let Some(row) = peer::mesh::summary(db, id, &viewer)? {
        return Ok(row);
    }
    let mut members = Vec::new();
    let mut left = true;
    let mut revision = 0;
    if let Some(list) = List::read(db, id)? {
        left = !list.active().any(|s| s.key == viewer.key);
        if !left {
            revision = list.revision;
            for seat in list.active() {
                let m = member(db, "chat_key", &seat.key)?;
                members.push(json!({"id":public_id(id,&seat.key),
                    "email":m.as_ref().map(|p|&p.address).unwrap_or(&seat.address),
                    "name":m.as_ref().and_then(|p|p.name.as_ref()),"me":seat.key==viewer.key,
                    "available":m.is_some_and(|p|p.access.is_open())}));
            }
        }
    }
    Ok(json!({"members":members,"left":left,"revision":revision,
        "peer":{"email":null,"name":null,"available":viewer.access.is_open() && !left && members.len()>1}}))
}

pub(in crate::jmap::chat) fn addresses(
    conn: &Mutex<Connection>,
    account: i32,
    id: &str,
) -> Result<Option<HashMap<String, String>>> {
    let db = conn
        .lock()
        .map_err(|_| anyhow!("account DB lock poisoned"))?;
    if let Some(map) = peer::mesh::addresses(&db, id)? {
        return Ok(Some(map));
    }
    let Some(list) = List::read(&db, id)? else {
        return Ok(None);
    };
    if !member(&db, "id", account)?.is_some_and(|m| list.seats.iter().any(|s| s.key == m.key)) {
        return Ok(None);
    }
    Ok(Some(
        list.seats.into_iter().map(|s| (s.key, s.address)).collect(),
    ))
}

pub(in crate::jmap::chat) fn decorate(
    db: &Connection,
    id: &str,
    seq: i64,
    row: &mut Value,
    addresses: &HashMap<String, String>,
) -> mds::Result<()> {
    let Some((sender,event,reason,copies))=db.prepare_cached(
        "SELECT sender,event,reason,copies FROM mail_chat_line_info WHERE chat_id=?1 AND seq=?2").map_err(sql)?
        .query_row(params![id,seq],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<i64>>(3)?)))
        .optional().map_err(sql)? else{return Ok(())};
    let data = serde_json::from_str::<Value>(&sender).map_err(sql)?;
    if let Some(text) = data.get("text") {
        row["text"] = text.clone()
    }
    let person: Person = serde_json::from_str(&sender).map_err(sql)?;
    row["from"] = json!({"email":person.email,"name":person.name});
    if let Some(people) = data.get("restored") {
        row["event"] = json!({"restored":people})
    }
    if let Some(reason) = reason {
        row["reason"] = serde_json::from_str(&reason).unwrap_or_else(|_| json!(reason))
    } else if let Some(event) = event {
        row["event"] = serde_json::from_str::<Change>(&event)
            .map_err(sql)?
            .public(id)
    }
    if let Some(total) = copies {
        let missing = db
            .prepare_cached(
                "SELECT c.member_key,c.state,a.reason FROM mail_chat_copies c
             LEFT JOIN mail_chat_attempts a USING(chat_id,seq,member_key)
             WHERE c.chat_id=?1 AND c.seq=?2 ORDER BY c.rowid",
            )
            .map_err(sql)?
            .query_map(params![id, seq], |r| {
                let key = r.get::<_, String>(0)?;
                let email = data["destinations"][&key]
                    .as_str()
                    .or_else(|| addresses.get(&key).map(String::as_str));
                let mut copy = json!({"email":email,"state":r.get::<_,String>(1)?});
                if let Some(code) = r.get::<_, Option<String>>(2)? {
                    copy["reason"] = if code == "chatDisabled" {
                        chat_disabled_reason()
                    } else {
                        json!({"code":code,"node":domain(&key).split('.').next()})
                    };
                }
                Ok(copy)
            })
            .map_err(sql)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(sql)?;
        row["copies"] =
            json!({"of":total,"delivered":total-missing.len() as i64,"missing":missing});
    }
    Ok(())
}

pub(in crate::jmap::chat) async fn lookup(
    db: &Db,
    store: &Arc<SqliteMailStore>,
    domains: &::props::Runtime,
    account: i32,
    args: Value,
) -> Result<Value> {
    validate_lists(&args).map_err(|r| methods::error("invalidArguments", &r.to_string()))?;
    let deadline = tokio::time::Instant::now() + REFUSAL_FLOOR;
    let home = Home {
        db: db.conn.clone(),
        store: store.clone(),
        domains: domains.clone(),
    };
    let result=tokio::task::spawn_blocking(move||{
        home.reserve_lookup(account)?;
        let to:Vec<String>=serde_json::from_value(args["to"].clone()).map_err(|_|methods::error("invalidArguments","Supply addresses."))?;
        if args.get("lineId").is_some()||args.get("topic").is_some(){
            let line=args["lineId"].as_str().and_then(|s|s.parse::<Uuid>().ok()).ok_or_else(||methods::error("invalidArguments","Supply a UUID lineId."))?;
            let mut addresses = to.iter().map(|s| s.to_ascii_lowercase()).collect::<Vec<_>>();
            addresses.sort_unstable();
            let _lane=home.store.groups.lane(account);
            let chat=home.store.read_chat(account,|db|db.query_row(
                "SELECT i.chat_id FROM mail_chat_line_info i JOIN mail_chats c USING(chat_id)
                 WHERE i.request IS NOT NULL AND i.sent_id=?1 AND c.topic=?2 AND json_type(event,'$.start')='array'
                   AND (SELECT json_group_array(address) FROM
                       (SELECT lower(value->>'email') AS address FROM json_each(i.event,'$.start')
                        ORDER BY address))=?3",
                 params![line.to_string(),args["topic"].as_str().unwrap_or_default(),json!(addresses).to_string()],
                 |r|r.get::<_,String>(0)).optional().map_err(sql))?;
            return Ok(json!({"chatId":chat}))
        }
        let check=(||->Result<()>{
            if to.is_empty(){return Err(Refusal::Recipient.into())}
            if home.check_remote(account,&to)?{return Ok(())}
            let people = {
                let conn = home.conn()?;
                let mut people = resolve(&conn, &to)?;
                people.push(Person::from(&member(&conn, "id", account)?.ok_or(Refusal::Recipient)?));
                people
            };
            let mut policy = Policy::default();
            for p in &people {
                policy.load(&home, &p.email)?;
            }
            check_set(&policy, &*home.conn()?, &people, None)
        })();
        match check {
            Ok(())=>Ok(json!({"available":true,"chatId":null})),
            Err(e) if matches!(e.downcast_ref::<Refusal>(),Some(Refusal::Peer(..)))=>{let Some(Refusal::Peer(code,node))=e.downcast_ref() else{unreachable!()};Ok(json!({"available":false,"chatId":null,"reason":{"code":code,"node":node}}))},
            Err(e) if e.is::<Refusal>()=>Ok(json!({"available":false,"chatId":null})),
            Err(e)=>Err(e)
        }
    }).await??;
    if result["available"] == false {
        tokio::time::sleep_until(deadline).await
    }
    Ok(result)
}

impl Home {
    fn reserve_lookup(&self, account: i32) -> Result<()> {
        let mut conn = self.conn()?;
        let db = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let now = datetime::Utc::now().timestamp_millis();
        db.execute(
            "DELETE FROM mail_chat_lookup_rate WHERE account_id=?1 AND looked_up_at<=?2",
            params![account, now - 60000],
        )?;
        let used: i64 = db.query_row(
            "SELECT count(*) FROM mail_chat_lookup_rate WHERE account_id=?1",
            [account],
            |r| r.get(0),
        )?;
        if used >= 30 {
            return Err(methods::error(
                "rateLimit",
                "Chat lookup is limited to 30 requests a minute.",
            ));
        }
        db.execute(
            "INSERT INTO mail_chat_lookup_rate(account_id,looked_up_at) VALUES(?1,?2)",
            params![account, now],
        )?;
        db.commit()?;
        Ok(())
    }
}
