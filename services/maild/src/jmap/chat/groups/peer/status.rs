// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use std::collections::BTreeMap;

impl Home {
    pub(super) fn history(&self, node: &str, action: &str, reason: &str) {
        let record = || -> Result<()> {
            let db = self.conn()?;
            let now = now_ms();
            // The same refusal is noted once a minute, as contact notes its
            // rows, so a neighbour cannot push out the rows about reachability.
            // A change of reachability always gets its row.
            let noted = action != "reachability"
                && db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM chat_peer_history
                     WHERE node=?1 AND action=?2 AND reason=?3 AND at>?4)",
                    params![node, action, reason, now - 60_000],
                    |r| r.get::<_, bool>(0),
                )?;
            if noted {
                return Ok(());
            }
            db.execute(
                "INSERT INTO chat_peer_history VALUES(?1,?2,?3,?4)",
                params![now, node, action, reason],
            )?;
            db.execute(
                "DELETE FROM chat_peer_history WHERE rowid<=last_insert_rowid()-1000",
                [],
            )?;
            Ok(())
        };
        if let Err(e) = record() {
            tracing::warn!(%e,"chat history write failed");
        }
    }

    pub(super) fn contact(&self, node: &str, incoming: Option<&str>, failure: Option<&str>) {
        let record = || -> Result<()> {
            let now = now_ms();
            let away = failure == Some("away");
            let db = self.conn()?;
            let before = db
                .query_row(
                    "SELECT away_since IS NOT NULL FROM chat_nodes WHERE node=?1",
                    [node],
                    |r| r.get::<_, bool>(0),
                )
                .optional()?
                .unwrap_or(false);
            db.execute("INSERT INTO chat_nodes(node,away_since,last_answer,reason,incoming,outgoing)
                VALUES(?1,?2,?3,?4,?5,?6)
                ON CONFLICT(node) DO UPDATE SET
                away_since=CASE WHEN excluded.away_since IS NOT NULL THEN coalesce(away_since,excluded.away_since) END,
                last_answer=coalesce(excluded.last_answer,last_answer),
                incoming=coalesce(excluded.incoming,incoming),
                outgoing=coalesce(excluded.outgoing,outgoing),
                reason=CASE WHEN excluded.incoming IS NOT NULL AND reason IS NOT 'away' THEN reason ELSE excluded.reason END
                WHERE (away_since IS NULL) <> (excluded.away_since IS NULL)
                   OR (excluded.incoming IS NOT NULL AND incoming IS NOT excluded.incoming)
                   OR (excluded.outgoing IS NOT NULL AND outgoing IS NOT excluded.outgoing)
                   OR (excluded.incoming IS NULL AND reason IS NOT excluded.reason)
                   OR (excluded.last_answer IS NOT NULL AND coalesce(last_answer / 60000,-1) <> excluded.last_answer / 60000)",
                params![node,away.then_some(now),(!away).then_some(now),failure,incoming,
                    (incoming.is_none() && !away).then_some(!matches!(failure,Some("notAllowed"|"policy"|"removed"|"update")))])?;
            drop(db);
            if before != away {
                self.history(node, "reachability", if away { "away" } else { "online" });
            }
            Ok(())
        };
        if let Err(e) = record() {
            tracing::warn!(%e,"chat status write failed");
        }
    }

    pub(super) fn status(&self, history: bool) -> Result<Value> {
        if history {
            let db = self.conn()?;
            let rows=db.prepare("SELECT at,node,action,reason FROM chat_peer_history ORDER BY rowid DESC")?
                .query_map([],|r|Ok(json!({"at":r.get::<_,i64>(0)?,"node":r.get::<_,String>(1)?,"action":r.get::<_,String>(2)?,"reason":r.get::<_,String>(3)?})))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            return Ok(json!({"rows":rows}));
        }
        let rule = self.rule();
        let accounts = self
            .conn()?
            .prepare("SELECT id FROM accounts")?
            .query_map([], |r| r.get::<_, i32>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut waiting = BTreeMap::<String, BTreeMap<String, i64>>::new();
        for account in accounts {
            let rows=self.store.read_chat(account,|db|{
                db.prepare("SELECT member_key,reason,count(*) FROM (
                    SELECT member_key,first_value(reason) OVER (
                        PARTITION BY chat_id,member_key ORDER BY seq
                    ) reason FROM mail_chat_attempts JOIN mail_chat_copies USING(chat_id,seq,member_key)
                    WHERE state='waiting'
                ) GROUP BY member_key,reason
                UNION ALL SELECT member_key,'withdraw',count(*) FROM mail_chat_withdrawals GROUP BY member_key
                UNION ALL SELECT '@'||m.home,'change',count(*) FROM mail_chat_mesh m JOIN mail_chat_line_info i USING(chat_id,seq) WHERE m.request IS NOT NULL AND i.revision IS NULL AND i.reason IS NULL GROUP BY m.home").map_err(sql)?
                .query_map([],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,i64>(2)?))).map_err(sql)?
                .collect::<rusqlite::Result<Vec<_>>>().map_err(sql)
            })?;
            for (key, reason, n) in rows {
                if let Some(node) = rule.node(domain(&key)) {
                    *waiting
                        .entry(node.into())
                        .or_default()
                        .entry(reason)
                        .or_default() += n;
                }
            }
        }
        let db = self.conn()?;
        let mut nodes = Vec::new();
        for node in rule.neighbours {
            let mut row=db.query_row("SELECT incoming,outgoing,away_since,last_answer,reason FROM chat_nodes WHERE node=?1",[&node],|r|Ok(json!({
                "incoming":r.get::<_,Option<String>>(0)?,"outgoing":r.get::<_,Option<bool>>(1)?,
                "awaySince":r.get::<_,Option<i64>>(2)?,"lastAnswer":r.get::<_,Option<i64>>(3)?,"reason":r.get::<_,Option<String>>(4)?
            }))).optional()?.unwrap_or(json!({"incoming":null,"outgoing":null,"reason":"unknown"}));
            let reasons = waiting.remove(&node).unwrap_or_default();
            row["listsWaiting"] = json!(db.query_row(
                "SELECT count(*) FROM chat_mesh_owed WHERE node=?1",
                [&node],
                |r| r.get::<_, i64>(0)
            )?);
            row["storedBytes"] = json!({
                "lists": mesh::stored_bytes(&db, &node, "lists")?,
                "decisions": mesh::stored_bytes(&db, &node, "decisions")?,
            });
            row["node"] = json!(node);
            row["waiting"] = json!(reasons.values().sum::<i64>());
            row["reasons"] = json!(reasons);
            nodes.push(row);
        }
        Ok(json!({"nodes":nodes}))
    }
}
