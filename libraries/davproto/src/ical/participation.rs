// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

use anyhow::Result;

use super::contact_address;
use super::document::{Component, Document, Property};
use super::invitation::{Answer, attendees, mailbox};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Participation {
    pub answer: Option<Answer>,
    pub declined: bool,
}

/// The account's participation in each written component, in document order.
/// This projection is valid only for the document from which it was read.
#[derive(Default)]
pub struct ParticipationByItem(Vec<Participation>);

impl ParticipationByItem {
    /// Lower ranks take precedence. Equal ranks are ordered by address.
    pub fn read(raw: &str, mut rank: impl FnMut(&str) -> Result<Option<usize>>) -> Result<Self> {
        let Ok(doc) = Document::parse(raw) else {
            return Ok(Self::default());
        };
        let Ok(master) = doc.master() else {
            return Ok(Self::default());
        };
        if master.kind != "VEVENT" {
            return Ok(Self::default());
        }
        let answer = guest_answer(master, &mut rank)?;
        let mut items = Vec::new();
        for item in doc.items() {
            let answer = if std::ptr::eq(item, master) || attendees(item).next().is_none() {
                answer
            } else {
                guest_answer(item, &mut rank)?
            };
            let host = item
                .property("ORGANIZER")
                .or_else(|| master.property("ORGANIZER"));
            let declined = answer == Some(Answer::No)
                && match host {
                    Some(host) => rank(&mailbox(host))?.is_none(),
                    None => false,
                };
            items.push(Participation { answer, declined });
        }
        let len = items
            .iter()
            .rposition(|p| *p != Participation::default())
            .map_or(0, |n| n + 1);
        items.truncate(len);
        Ok(Self(items))
    }

    pub fn encode(&self) -> serde_json::Result<String> {
        let items: Vec<_> = self
            .0
            .iter()
            .map(|item| (item.answer.map(Answer::token), item.declined))
            .collect();
        serde_json::to_string(&items)
    }

    /// Whether the document could need the account's participation before expansion.
    pub fn has_declines(raw: &str) -> bool {
        let Ok(doc) = Document::parse(raw) else {
            return false;
        };
        doc.master()
            .is_ok_and(|master| master.kind == "VEVENT" && !super::model::cancelled(master))
            && doc
                .items()
                .any(|item| attendees(item).any(|guest| partstat(guest) == Some(Answer::No)))
    }

    pub fn decode(json: &str) -> serde_json::Result<Self> {
        let items: Vec<(Option<String>, bool)> = serde_json::from_str(json)?;
        Ok(Self(
            items
                .into_iter()
                .map(|(answer, declined)| Participation {
                    answer: answer.as_deref().and_then(Answer::parse),
                    declined,
                })
                .collect(),
        ))
    }

    pub(super) fn at(&self, index: usize) -> Participation {
        self.0.get(index).copied().unwrap_or_default()
    }
}

fn partstat(guest: &Property) -> Option<Answer> {
    guest
        .parameter("PARTSTAT")
        .and_then(Answer::parse)
        .filter(|answer| *answer != Answer::Unanswered)
}

fn guest_answer(
    item: &Component,
    rank: &mut impl FnMut(&str) -> Result<Option<usize>>,
) -> Result<Option<Answer>> {
    if !attendees(item).any(|guest| partstat(guest).is_some()) {
        return Ok(None);
    }
    let mut own: Option<((usize, String), Option<Answer>)> = None;
    for guest in attendees(item) {
        let address = mailbox(guest);
        if contact_address(&address).is_some()
            && let Some(rank) = rank(&address)?
            && own
                .as_ref()
                .is_none_or(|(key, _)| (rank, &address) < (key.0, &key.1))
        {
            own = Some(((rank, address), partstat(guest)));
        }
    }
    Ok(own.and_then(|(_, answer)| answer))
}
