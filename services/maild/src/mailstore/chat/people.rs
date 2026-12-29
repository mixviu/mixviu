// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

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
