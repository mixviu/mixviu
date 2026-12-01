// SPDX-License-Identifier: MIT OR Apache-2.0
//! Immutable historical fixture, with no test compiler override.
use crate::store::{Accepted, Stored};

pub(crate) fn fixture() -> Accepted {
    let stored = Stored::parse(include_str!(
        "../../../libraries/design/tests/fixtures/format6-revision1.conf.mix"
    ))
    .unwrap();
    stored
        .check(&settings::Binding {
            instance: "example".into(),
            profile: "default".into(),
        })
        .unwrap();
    let Stored::Current(record) = stored else {
        panic!("format 6")
    };
    record
}
