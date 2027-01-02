// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2027 Mark Constable <mc@mixviu.ai>

use std::collections::{HashMap, HashSet};

use anyhow::Result;

use super::contact_address;
use super::document::{Document, Property};
use super::invitation::{Answer, attendees, mailbox};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct Participation {
    pub answer: Option<Answer>,
    pub declined: bool,
    pub open_invitation: bool,
}

/// The account's participation in each written component, in document order.
/// This projection is valid only for the document from which it was read.
#[derive(Default)]
pub struct ParticipationByItem(Vec<Participation>);

impl ParticipationByItem {
    /// Lower ranks take precedence. Equal ranks are ordered by address.
    pub fn read(
        raw: &str,
        rank: impl FnOnce(HashSet<&str>) -> Result<HashMap<String, usize>>,
    ) -> Result<Self> {
        let Ok(doc) = Document::parse(raw) else {
            return Ok(Self::default());
        };
        let Ok((master, detached)) = doc.schedule_item() else {
            return Ok(Self::default());
        };
        if master.kind != "VEVENT" {
            return Ok(Self::default());
        }
        let host = |item: &super::document::Component| item.property("ORGANIZER").map(mailbox);
        let main_host = host(master);
        let components: Vec<_> = doc
            .items()
            .map(|item| {
                let guests: Vec<_> = attendees(item)
                    .map(|guest| (mailbox(guest), partstat(guest)))
                    .collect();
                (item, host(item), guests)
            })
            .collect();
        let mut addresses: HashSet<_> = components
            .iter()
            .flat_map(|(_, host, guests)| {
                host.iter()
                    .map(String::as_str)
                    .chain(guests.iter().map(|(address, _)| address.as_str()))
            })
            .filter(|address| contact_address(address).is_some())
            .collect();
        if !components.iter().any(|(_, _, guests)| !guests.is_empty()) {
            return Ok(Self::default());
        }
        if let Some(address) = main_host
            .as_deref()
            .filter(|host| contact_address(host).is_some())
        {
            addresses.insert(address);
        }
        let ranks = if addresses.is_empty() {
            HashMap::new()
        } else {
            rank(addresses)?
        };
        let answer = |guests: &[(String, Option<Answer>)]| {
            guests
                .iter()
                .filter_map(|(address, answer)| Some(((ranks.get(address)?, address), *answer)))
                .min_by(|(a, _), (b, _)| a.cmp(b))
                .and_then(|(_, answer)| answer)
        };
        let main_answer = components
            .iter()
            .find(|(item, _, _)| std::ptr::eq(*item, master))
            .and_then(|(_, _, guests)| answer(guests));
        let mut items = Vec::new();
        for (item, host, guests) in &components {
            let answer = if !detached && (std::ptr::eq(*item, master) || guests.is_empty()) {
                main_answer
            } else {
                answer(guests)
            };
            let host = host
                .as_ref()
                .or_else(|| if detached { None } else { main_host.as_ref() });
            let declined =
                answer == Some(Answer::No) && host.is_some_and(|host| !ranks.contains_key(host));
            let open_invitation = answer == Some(Answer::Unanswered)
                && host.is_some_and(|host| {
                    contact_address(host).is_some() && !ranks.contains_key(host)
                });
            items.push(Participation {
                answer,
                declined,
                open_invitation,
            });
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
            .map(|item| {
                (
                    item.answer.map(Answer::token),
                    item.declined,
                    item.open_invitation,
                )
            })
            .collect();
        serde_json::to_string(&items)
    }

    /// Whether the document could need the account's participation before expansion.
    pub fn has_declines(raw: &str) -> bool {
        let Ok(doc) = Document::parse(raw) else {
            return false;
        };
        doc.schedule_item().is_ok_and(|(master, detached)| {
            master.kind == "VEVENT" && (detached || !super::model::cancelled(master))
        }) && doc
            .items()
            .any(|item| attendees(item).any(|guest| partstat(guest) == Some(Answer::No)))
    }

    pub fn decode(json: &str) -> serde_json::Result<Self> {
        let items: Vec<(Option<String>, bool, bool)> = serde_json::from_str(json).or_else(|_| {
            let old: Vec<(Option<String>, bool)> = serde_json::from_str(json)?;
            Ok::<_, serde_json::Error>(
                old.into_iter()
                    .map(|(answer, declined)| (answer, declined, false))
                    .collect(),
            )
        })?;
        Ok(Self(
            items
                .into_iter()
                .map(|(answer, declined, open_invitation)| Participation {
                    answer: answer.as_deref().and_then(Answer::parse),
                    declined,
                    open_invitation,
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
        .map_or(Some(Answer::Unanswered), Answer::parse)
}
