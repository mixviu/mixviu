// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Keep the repository registry and maild's advertised wire surface together.

const REGISTRY: &str = include_str!("../../../docs/docs/spec/bus/commands.conf.mix");

fn registered() -> Vec<&'static str> {
    REGISTRY
        .lines()
        .filter(|line| line.contains("owner:\"maild\""))
        .map(|line| {
            line.split("name:\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
        })
        .collect()
}

#[test]
fn every_advertised_command_is_registered_and_nothing_else() {
    let manifest = maild::bus::command_manifest();
    let names: Vec<&str> = manifest
        .iter()
        .filter(|command| !matches!(command.name.as_str(), "HELP" | "app.describe"))
        .map(|command| command.name.as_str())
        .collect();
    assert!(!names.is_empty());
    assert_eq!(registered(), names);
}

#[test]
fn broker_command_kinds_match_the_registry() {
    use bus::{CommandManifestEntry, native_session::RemoteKind};

    for command in maild::bus::command_permissions() {
        let CommandManifestEntry::Kind { name, kind } = command else {
            panic!("every maild command needs a remote kind");
        };
        if matches!(name.as_str(), "HELP" | "app.describe") {
            assert_eq!(kind, RemoteKind::Query);
            continue;
        }
        let key = format!("name:\"{name}\"");
        let line = REGISTRY.lines().find(|line| line.contains(&key)).unwrap();
        let class = line
            .split("class:\"")
            .nth(1)
            .unwrap()
            .split('"')
            .next()
            .unwrap();
        // A private read still has contract class query.
        let expected = match (class, name.as_str()) {
            ("query", "maild.rules.stats" | "maild.queue.scheduled") => RemoteKind::Private,
            ("query", _) => RemoteKind::Query,
            ("intent", _) => RemoteKind::Intent,
            _ => panic!("unexpected class {class} for {name}"),
        };
        assert_eq!(kind, expected, "{name}");
    }
}
