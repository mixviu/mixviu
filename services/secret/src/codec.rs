// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Canonical, length-prefixed v1 records. Reject before allocating from wire lengths.
use crate::{
    Error::{Invalid, Tampered},
    Result,
};
use std::collections::BTreeMap;
use zeroize::{Zeroize, Zeroizing};

pub const TABLE: usize = 1 << 20;
pub const BODY: usize = 16 << 20;
pub const COUNT: usize = 4096;
pub type Attributes = BTreeMap<String, String>;
pub type Table = BTreeMap<String, Attributes>;
pub type Items = BTreeMap<String, Item>;

#[derive(Clone, PartialEq)]
pub struct Item {
    pub label: Zeroizing<String>,
    pub content_type: Zeroizing<String>,
    pub secret: Zeroizing<Vec<u8>>,
    pub created: u64,
    pub modified: u64,
}

pub fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}
pub fn valid_attrs(attrs: &Attributes) -> bool {
    attrs.len() <= 64
        && attrs
            .iter()
            .all(|(k, v)| k.len() <= 1024 && v.len() <= 1024)
}
pub struct Reader<'a>(pub &'a [u8]);
impl<'a> Reader<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(n).ok_or(Tampered)?;
        self.0 = tail;
        Ok(head)
    }
    pub fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().unwrap())
    }
    pub fn number(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    pub fn length(&mut self, max: usize) -> Result<usize> {
        let n = u32::from_le_bytes(self.array()?) as usize;
        if n > max { Err(Tampered) } else { Ok(n) }
    }
    pub fn field(&mut self, max: usize) -> Result<&'a [u8]> {
        let n = self.length(max)?;
        self.take(n)
    }
    fn string(&mut self, max: usize) -> Result<&'a str> {
        std::str::from_utf8(self.field(max)?).map_err(|_| Tampered)
    }
    pub fn finish(self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Tampered)
        }
    }
}

pub fn read_table(bytes: &[u8]) -> Result<Table> {
    let mut r = Reader(bytes);
    let mut table = Table::new();
    for _ in 0..r.length(COUNT)? {
        let id = r.string(32)?;
        if !valid_id(id)
            || table
                .last_key_value()
                .is_some_and(|(prev, _)| prev.as_str() >= id)
        {
            return Err(Tampered);
        }
        let mut attrs = Attributes::new();
        for _ in 0..r.length(64)? {
            let k = r.string(1024)?;
            if attrs
                .last_key_value()
                .is_some_and(|(prev, _)| prev.as_str() >= k)
            {
                return Err(Tampered);
            }
            attrs.insert(k.into(), r.string(1024)?.into());
        }
        table.insert(id.into(), attrs);
    }
    r.finish()?;
    Ok(table)
}
pub fn read_body(bytes: &[u8], table: &Table) -> Result<Items> {
    let mut r = Reader(bytes);
    let mut items = Items::new();
    for id in table.keys() {
        if r.string(32)? != id {
            return Err(Tampered);
        }
        items.insert(
            id.clone(),
            Item {
                label: Zeroizing::new(r.string(BODY)?.into()),
                content_type: Zeroizing::new(r.string(BODY)?.into()),
                secret: Zeroizing::new(r.field(BODY)?.to_vec()),
                created: r.number()?,
                modified: r.number()?,
            },
        );
    }
    r.finish()?;
    Ok(items)
}
pub fn size(out: &mut Vec<u8>, n: usize) {
    out.extend((n as u32).to_le_bytes());
}
pub fn field(out: &mut Vec<u8>, bytes: &[u8]) {
    size(out, bytes.len());
    out.extend(bytes);
}
pub fn encode(table: &Table, items: &Items) -> Result<(Vec<u8>, Zeroizing<Vec<u8>>)> {
    if table.len() > COUNT || table.len() != items.len() {
        return Err(Invalid);
    }
    let mut clear = Vec::new();
    size(&mut clear, table.len());
    let mut len = 0usize;
    for (id, attrs) in table {
        if !valid_id(id) || !valid_attrs(attrs) {
            return Err(Invalid);
        }
        field(&mut clear, id.as_bytes());
        size(&mut clear, attrs.len());
        for (k, v) in attrs {
            field(&mut clear, k.as_bytes());
            field(&mut clear, v.as_bytes());
        }
        if clear.len() > TABLE {
            return Err(Invalid);
        }
        let i = items.get(id).ok_or(Invalid)?;
        len += 64 + i.label.len() + i.content_type.len() + i.secret.len();
        if len > BODY - 16 {
            return Err(Invalid);
        }
    }
    // Reserve once so plaintext never moves through a freed allocation.
    let mut body = Zeroizing::new(Vec::with_capacity(len + 16));
    for (id, i) in items {
        field(&mut body, id.as_bytes());
        field(&mut body, i.label.as_bytes());
        field(&mut body, i.content_type.as_bytes());
        field(&mut body, &i.secret);
        body.extend(i.created.to_le_bytes());
        body.extend(i.modified.to_le_bytes());
    }
    Ok((clear, body))
}

pub fn wipe_attrs(attrs: &mut Attributes) {
    while let Some((mut key, mut value)) = attrs.pop_first() {
        key.zeroize();
        value.zeroize();
    }
}
