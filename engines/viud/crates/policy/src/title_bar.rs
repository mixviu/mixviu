// SPDX-License-Identifier: MIT OR Apache-2.0

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Choices {
    pub person: Option<bool>,
    pub rule: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Person,
    Rule,
    App,
}

impl Source {
    pub fn name(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Rule => "rule",
            Self::App => "app",
        }
    }
}

pub fn resolve(eligible: bool, choices: Choices, app_hide: bool) -> Option<(bool, Source)> {
    eligible.then_some({
        if let Some(show) = choices.person {
            (show, Source::Person)
        } else if let Some(show) = choices.rule {
            (show, Source::Rule)
        } else {
            (!app_hide, Source::App)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eligibility_and_precedence() {
        for person in [None, Some(false), Some(true)] {
            for rule in [None, Some(false), Some(true)] {
                for app_hide in [false, true] {
                    let choices = Choices { person, rule };
                    assert_eq!(resolve(false, choices, app_hide), None);
                    let source = match (person, rule) {
                        (Some(_), _) => Source::Person,
                        (None, Some(_)) => Source::Rule,
                        _ => Source::App,
                    };
                    assert_eq!(
                        resolve(true, choices, app_hide),
                        Some((person.or(rule).unwrap_or(!app_hide), source))
                    );
                }
            }
        }
    }
}
