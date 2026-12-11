// SPDX-License-Identifier: MIT OR Apache-2.0
//! Built-in forms: complete geometry and widget grammar, without a palette.
use crate::source::StyleValueSource;
use std::collections::BTreeMap;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Form {
    #[default]
    Mixviu,
}

impl Form {
    pub const ALL: [Self; 1] = [Self::Mixviu];
    pub const NAMES: &'static [&'static str] = &["mixviu"];

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|form| form.name() == name)
    }

    /// Select this form through the compiler's token-bundle axis.
    pub const fn style(self) -> crate::Style {
        match self {
            Self::Mixviu => crate::Style::Mixviu,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Mixviu => "mixviu",
        }
    }

    pub(crate) fn tokens(self) -> &'static BTreeMap<String, StyleValueSource> {
        static MIXVIU: LazyLock<BTreeMap<String, StyleValueSource>> = LazyLock::new(|| {
            strict::from_str(include_str!("forms/mixviu.form.conf.mix"))
                .expect("the built-in house form is strict data")
        });
        match self {
            Self::Mixviu => &MIXVIU,
        }
    }
}
