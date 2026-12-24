// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use mail_auth::{DnsCache, NoCache, ResolverCache, TxtRecord};
use std::{borrow::Borrow, collections::HashMap, hash::Hash, time::Instant};

pub(crate) struct OfflineDns {
    pub(crate) records: HashMap<Box<str>, TxtRecord>,
    pub(crate) fallback: Option<TxtRecord>,
}

impl ResolverCache<Box<str>, TxtRecord> for OfflineDns {
    fn get<Q>(&self, name: &Q) -> Option<TxtRecord>
    where
        Box<str>: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        Some(
            self.records
                .get(name)
                .or(self.fallback.as_ref())
                .expect("unexpected TXT lookup")
                .clone(),
        )
    }

    fn remove<Q>(&self, _: &Q) -> Option<TxtRecord>
    where
        Box<str>: Borrow<Q>,
        Q: Hash + Eq + ?Sized,
    {
        None
    }

    fn insert(&self, _: Box<str>, _: TxtRecord, _: Instant) {
        panic!("offline TXT cache must satisfy every lookup");
    }
}

impl DnsCache for OfflineDns {
    type Txt = Self;
    type Mx = NoCache;
    type Ipv4 = NoCache;
    type Ipv6 = NoCache;
    type Ptr = NoCache;

    fn txt(&self) -> Option<&Self::Txt> {
        Some(self)
    }

    fn mx(&self) -> Option<&Self::Mx> {
        None
    }

    fn ipv4(&self) -> Option<&Self::Ipv4> {
        None
    }

    fn ipv6(&self) -> Option<&Self::Ipv6> {
        None
    }

    fn ptr(&self) -> Option<&Self::Ptr> {
        None
    }
}
