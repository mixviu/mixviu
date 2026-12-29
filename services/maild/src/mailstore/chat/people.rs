// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

use super::view::{historical_address,newest_visible,visible_tally};
use std::collections::{HashMap,HashSet};
use serde_json::{Value,json};

#[derive(Default)]
struct Contact {
    newest: Option<i64>,
    name: Option<(i64,String)>,
    unread: u64,
    included: bool,
}

impl Contact {
    fn record(&mut self, at:i64, name:Option<&str>, unread:bool, included:bool) {
        self.newest = self.newest.max(Some(at));
        self.included |= included;
        self.unread += u64::from(unread);
        if let Some(name) = name.map(str::trim).filter(|s|!s.is_empty())
            && self.name.as_ref().is_none_or(|(old,_)|at>*old) {
            self.name=Some((at,name.chars().take(200).collect()));
        }
    }
}

const FROM:u8=1;
const TO:u8=2;
const CC:u8=4;

fn addresses(raw:&[u8], from:String,to:String,cc:String)->HashMap<String,(u8,Option<String>)>{
    let mut out = HashMap::new();
    let mut add = |address:&str,role:u8,name:Option<&str>| {
        if !address.contains('@') {return;}
        let row = out.entry(address.to_ascii_lowercase()).or_insert((0,None));
        row.0 |= role;
        if row.1.is_none(){row.1=name.map(str::to_owned);}
    };
    if let Some(msg) = mail_parser::MessageParser::default().parse_headers(raw){
        for (role,header) in [(FROM,msg.from()),(TO,msg.to()),(CC,msg.cc())] {
            if let Some(header)=header {
                for addr in header.iter() {
                    if let Some(email) = addr.address.as_deref(){
                        add(email,role,addr.name.as_deref());
                    }
                }
            }
        }
    }
    add(&from,FROM,None);
    for (role,list) in [(TO,to),(CC,cc)] {
        for email in serde_json::from_str::<Vec<String>>(&list).unwrap_or_default() {
            add(&email,role,None);
        }
    }
    out
}

impl SqliteMailStore {
    pub(crate) fn people(&self,account:AccountId, own:&HashSet<String>,
        lookup:impl Fn(&str)->Result<Option<(String,Option<String>)>>) -> Result<Vec<Value>> {
        let mut contacts = HashMap::<String,Contact>::new();
        let mut pairs = Vec::new();
        let result = self.mds.with_set_read(&account_id_to_setid(account), |db|{
            let db=db.unchecked_transaction().map_err(sql)?;
            let marked=has_schema(&db)?;
            let unmarked=if marked {"AND NOT EXISTS(SELECT 1 FROM mail_chat_lines WHERE item_id=e.item_id)"}else{""};
            let mut stmt=db.prepare_cached(&format!(
                r"SELECT i.received_at,i.blob_hash,e.from_addr,e.to_addrs,e.cc_addrs,
                    EXISTS(SELECT 1 FROM membership m JOIN container c ON c.id=m.container_id
                        WHERE m.item_id=e.item_id AND json_extract(c.attrs,'$.special_use')='\Sent'),
                    NOT EXISTS(SELECT 1 FROM membership m WHERE m.item_id=e.item_id AND m.flags & ?1 != 0)
                FROM mail_envelopes e JOIN item i ON e.item_id=i.id WHERE {INCLUDED} {unmarked}"
            )).map_err(sql)?;
            let mut rows=stmt.query([Flags::SEEN]).map_err(sql)?;
            while let Some(r)=rows.next().map_err(sql)? {
                let at=r.get(0).map_err(sql)?;
                let raw=blob::from_hex(&r.get::<_,String>(1).map_err(sql)?)
                    .and_then(|hash|self.mds.get_blob(&hash).ok()).unwrap_or_default();
                let addresses=addresses(&raw,r.get(2).map_err(sql)?,r.get(3).map_err(sql)?,r.get(4).map_err(sql)?);
                let sent=r.get::<_,bool>(5).map_err(sql)? || addresses.iter().any(|(email,(role,_))|role&FROM!=0 && own.contains(email));
                let unread:bool=r.get(6).map_err(sql)?;
                for (email,(role,name)) in addresses {
                    if !own.contains(&email) {
                        contacts.entry(email).or_default().record(at,name.as_deref(),unread && role&FROM!=0,sent && role&TO!=0);
                    }
                }
            }
            if marked {
                let mut stmt=db.prepare_cached("SELECT chat_id,peer_key,newest_seq,muted FROM mail_chats WHERE kind='pair' ORDER BY chat_id").map_err(sql)?;
                let mut rows=stmt.query([]).map_err(sql)?;
                while let Some(r)=rows.next().map_err(sql)? {
                    let id:String=r.get(0).map_err(sql)?;
                    if let Some((item,_,at))=newest_visible(&db,&id,r.get(2).map_err(sql)?)? {
                        let unread=!r.get::<_,bool>(3).map_err(sql)? && visible_tally(&db,&id)?.1>0;
                        pairs.push((r.get::<_,String>(1).map_err(sql)?,historical_address(&db,&item)?,at,unread));
                    }
                }
            }
            Ok(())
        });
        if !matches!(result,Err(mds::Error::SetNotFound(_))){result?;}
        // Release the set before reading peer accounts, as for the mixed page.
        for (key,previous,at,unread) in pairs {
            if let Some((email,name))=lookup(&key)?.or_else(||previous.map(|e|(e,None))) {
                let email=email.to_ascii_lowercase();
                if !own.contains(&email){
                    contacts.entry(email).or_default().record(at,name.as_deref(),unread,true);
                }
            }
        }
        let mut list=contacts.into_iter().filter(|(_,c)|c.included).collect::<Vec<_>>();
        list.sort_unstable_by(|(a,x),(b,y)|y.newest.cmp(&x.newest).then_with(||a.cmp(b)));
        Ok(list.into_iter().map(|(email,c)|json!({"email":email,"name":c.name.map(|(_,n)|n),
            "newestAt":c.newest.and_then(utc_date),"unread":c.unread})).collect())
    }
}

const INCLUDED: &str = r"EXISTS (SELECT 1 FROM membership m JOIN container c ON c.id=m.container_id
    WHERE m.item_id=e.item_id AND COALESCE(json_extract(c.attrs,'$.special_use'),'')
    NOT IN ('\Trash','\Junk','\Drafts'))";

impl SqliteMailStore {
    pub(super) fn person_ids(&self, db: &rusqlite::Connection, person: &str) -> mds::Result<String> {
        let ids = db.prepare_cached(&format!(
            "SELECT e.item_id FROM mail_envelopes e WHERE
             (lower(e.from_addr)=?1 OR EXISTS (SELECT 1 FROM json_each(e.to_addrs) WHERE lower(value)=?1)
             OR EXISTS (SELECT 1 FROM json_each(e.cc_addrs) WHERE lower(value)=?1)) AND {INCLUDED}"
        )).map_err(sql)?.query_map([person], |r| r.get::<_,String>(0)).map_err(sql)?
            .collect::<rusqlite::Result<Vec<_>>>().map_err(sql)?;
        serde_json::to_string(&ids).map_err(|err| mds::Error::Other(err.to_string()))
    }
}
