// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! The `comp.*` catalogue: 69 commands in three families and 14 base topics.

pub use crate::observation::{
    CORNER_CLICKED_TOPIC_SUFFIX, CORNER_CLICKED_V2_TOPIC_SUFFIX, CORNER_ENTERED_TOPIC_SUFFIX,
    CORNER_LEFT_TOPIC_SUFFIX, FOCUS_TOPIC_SUFFIX, OUTPUT_TOPIC_SUFFIX, PANEL_COMMAND_TOPIC_SUFFIX,
    PLACEMENT_TOPIC_SUFFIX, POINTER_TOPIC_SUFFIX, PROPS_TOPIC_SUFFIX, SESSION_TOPIC_SUFFIX,
    SURFACE_MAPPED_TOPIC_SUFFIX, SURFACE_UNMAPPED_TOPIC_SUFFIX, TOPIC_SUFFIXES, topic_name,
};

/// The service name on KMS.
pub const SERVICE: &str = "comp";
/// The service name nested (`--bus-service` overrides either). Commands stay
/// literal `comp.*` under it.
pub const NESTED_SERVICE: &str = "comp-nested";
/// The service name for the render-node-only virtual output.
pub const HEADLESS_SERVICE: &str = "comp-headless";

/// noded's own props topic; its `services.registered` diffs carry the full
/// registration set, which is how the compositor sees a panel-holder
/// service leave the Bus. Only the local broker may speak on it.
pub const REGISTRY_TOPIC: &str = "noded.props.changed";

/// The read commands answered from a snapshot.
pub const READ_COMMANDS: &[&str] = &[
    "comp.info",
    "comp.session.get",
    "comp.props.get",
    "comp.props.list",
    "comp.props.describe",
    "comp.windows.list",
    "comp.workspaces.list",
];

/// Caller audit classes. Capture also requires verified same-uid admission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandClass {
    Read,
    Window,
    Input,
    Capture,
    Debug,
}

impl CommandClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Window => "window",
            Self::Input => "input",
            Self::Capture => "capture",
            Self::Debug => "debug",
        }
    }
}

/// Explicit membership: adding a command without a class fails completeness.
pub fn command_class(command: &str) -> Option<CommandClass> {
    use CommandClass::*;
    Some(match command {
        "comp.actions"
        | "comp.info"
        | "comp.session.get"
        | "comp.props.get"
        | "comp.props.list"
        | "comp.props.describe"
        | "comp.windows.remembered"
        | "comp.rules.list"
        | "comp.windows.list"
        | "comp.workspaces.list"
        | "comp.tiles.get"
        | "comp.debug"
        | "comp.debug.recent"
        | "comp.ping"
        | "comp.props.watch"
        | "comp.pointer.watch"
        | "comp.window.wait"
        | "comp.window.stats"
        | "comp.callers" => Read,
        "comp.record.status" => Read,
        "comp.capture.frame" | "comp.record.start" | "comp.record.marker" | "comp.record.stop" => {
            Capture
        }
        "comp.debug.set" => Debug,
        "comp.input.sequence"
        | "comp.input.pointer.off"
        | "comp.input.pointer.move"
        | "comp.input.pointer.button"
        | "comp.input.pointer.scroll"
        | "comp.input.key"
        | "comp.input.release_all" => Input,
        "comp.props.set"
        | "comp.display.blank"
        | "comp.region.select"
        | "comp.motion.run"
        | "comp.panel.focus"
        | "comp.launch.token"
        | "comp.panel.hold"
        | "comp.panel.mode"
        | "comp.windows.snapshot"
        | "comp.windows.forget"
        | "comp.window.expect"
        | "comp.window.place_as"
        | "comp.window.tile_key"
        | "comp.tiles.split"
        | "comp.window.maximize"
        | "comp.window.unmaximize"
        | "comp.window.fullscreen"
        | "comp.window.unfullscreen"
        | "comp.window.exit_fullscreen"
        | "comp.window.minimize"
        | "comp.window.restore"
        | "comp.window.focus"
        | "comp.window.raise"
        | "comp.window.lower"
        | "comp.window.placement_menu"
        | "comp.window.keep_above"
        | "comp.window.all_workspaces"
        | "comp.window.close"
        | "comp.window.menu"
        | "comp.window.decorations"
        | "comp.window.action"
        | "comp.window.place"
        | "comp.window.stats.reset"
        | "comp.workspace.switch"
        | "comp.window.send_to_workspace"
        | "comp.workspaces.set_count"
        | "comp.workspace.rename" => Window,
        _ => return None,
    })
}

/// Registry queries, including commands that wait, capture or observe rather
/// than reading the current snapshot. This is discovery metadata, not routing.
pub fn read_only(command: &str) -> bool {
    command == "comp.actions"
        || command == "comp.rules.list"
        || command == "comp.record.status"
        || command == "comp.callers"
        || READ_COMMANDS.contains(&command)
        || matches!(
            command,
            "comp.capture.frame"
                | "comp.debug"
                | "comp.debug.recent"
                | "comp.ping"
                | "comp.props.watch"
                | "comp.pointer.watch"
                | "comp.window.wait"
                | "comp.window.stats"
                | "comp.tiles.get"
        )
}

/// The commands the port exposes directly (not a window or input
/// family member).
pub const DIRECT_COMMANDS: &[&str] = &[
    "comp.actions",
    "comp.callers",
    "comp.tiles.get",
    "comp.tiles.split",
    "comp.debug",
    "comp.debug.recent",
    "comp.debug.set",
    "comp.capture.frame",
    "comp.record.start",
    "comp.record.marker",
    "comp.record.status",
    "comp.record.stop",
    "comp.ping",
    "comp.props.watch",
    "comp.pointer.watch",
    "comp.props.set",
    "comp.region.select",
    "comp.input.sequence",
    "comp.motion.run",
    "comp.panel.focus",
    "comp.launch.token",
    "comp.panel.hold",
    "comp.panel.mode",
    "comp.info",
    "comp.session.get",
    "comp.props.get",
    "comp.props.list",
    "comp.props.describe",
    "comp.windows.list",
    "comp.workspaces.list",
];

/// Window, workspace and placement commands handled on the compositor thread.
pub const WINDOW_COMMANDS: &[&str] = &[
    "comp.display.blank",
    "comp.windows.snapshot",
    "comp.windows.remembered",
    "comp.rules.list",
    "comp.windows.forget",
    "comp.window.expect",
    "comp.window.place_as",
    "comp.window.tile_key",
    "comp.window.maximize",
    "comp.window.unmaximize",
    "comp.window.fullscreen",
    "comp.window.unfullscreen",
    "comp.window.exit_fullscreen",
    "comp.window.minimize",
    "comp.window.restore",
    "comp.window.focus",
    "comp.window.raise",
    "comp.window.lower",
    "comp.window.placement_menu",
    "comp.window.keep_above",
    "comp.window.all_workspaces",
    "comp.window.close",
    "comp.window.menu",
    "comp.window.decorations",
    "comp.window.action",
    "comp.window.place",
    "comp.window.wait",
    "comp.window.stats",
    "comp.window.stats.reset",
    "comp.workspace.switch",
    "comp.window.send_to_workspace",
    "comp.workspaces.set_count",
    "comp.workspace.rename",
];

/// The 6 single-step input commands (also the only commands a sequence step may
/// name).
pub const INPUT_COMMANDS: &[&str] = &[
    "comp.input.pointer.off",
    "comp.input.pointer.move",
    "comp.input.pointer.button",
    "comp.input.pointer.scroll",
    "comp.input.key",
    "comp.input.release_all",
];

/// Native discovery derived from the command catalogue. Older commands retain
/// their pending schema; pointer.off has a closed, agent-only argument object.
pub fn actions() -> serde_json::Value {
    use serde_json::json;
    json!({"actions": all_commands().map(|name| json!({
        "id": name,
        "label": name,
        "enabled": true,
        "class": if read_only(name) { "query" } else if command_class(name) == Some(CommandClass::Input) { "input" } else { "intent" },
        "schema": if name == "comp.input.pointer.off" {
            serde_json::to_value(schemars::schema_for!(crate::request::PointerOffArgs)).expect("JSON schema")
        } else if name == "comp.tiles.split" {
            json!({"type":"object","additionalProperties":false,"required":["spec"],
                "properties":{"output":{"type":"string"},"workspace":{"type":"integer","minimum":1},
                    "spec":{"type":"object","description":crate::tiling::SPLIT_FORMS}},
                "description":"Set the tile split for an output and workspace. A fraction sets the left share. Omit output or workspace to use the current target."})
        } else if matches!(name, "comp.window.keep_above" | "comp.window.all_workspaces") {
            json!({"type":"object","additionalProperties":false,"required":["id"],
                "properties":{"id":{"type":"integer","minimum":1},"on":{"type":"boolean"}},
                "description": if name == "comp.window.keep_above" {
                    "Keep this window above ordinary windows; omit on to toggle. Returns both placement flags."
                } else {
                    "Show this window on all workspaces of its output; omit on to toggle. A workspace move clears it. Returns both placement flags."
                }})
        } else if name == "comp.rules.list" {
            json!({"type":"object","additionalProperties":false,"properties":{},
                "description":"List active window rules and skipped entries."})
        } else if name == "comp.window.placement_menu" {
            json!({"type":"object","additionalProperties":false,"required":["id"],
                "properties":{"id":{"type":"integer","minimum":1}},
                "description":"Request the Mix window menu through window.menu.changed."})
        } else if name == "comp.window.decorations" {
            json!({"type":"object","additionalProperties":false,"required":["id","generation","show"],
                "properties":{"id":{"type":"integer","minimum":1},"generation":{"type":"integer","minimum":1},
                    "show":{"type":"boolean"},"remember":{"type":"boolean"}},
                "description":"Show or hide the title bar. Wayland clients drawing their own bar follow the window row. With remember, update the default for this app."})
        } else { serde_json::Value::Null }
    })).collect::<Vec<_>>()})
}

/// Which family a command belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CommandFamily {
    Direct,
    Window,
    Input,
}

/// The family of a known `comp.*` command; `None` is `unknown_command`.
pub fn command_family(command: &str) -> Option<CommandFamily> {
    if DIRECT_COMMANDS.contains(&command) {
        Some(CommandFamily::Direct)
    } else if WINDOW_COMMANDS.contains(&command) {
        Some(CommandFamily::Window)
    } else if INPUT_COMMANDS.contains(&command) {
        Some(CommandFamily::Input)
    } else {
        None
    }
}

/// Every command, direct first.
pub fn all_commands() -> impl Iterator<Item = &'static str> {
    DIRECT_COMMANDS
        .iter()
        .chain(WINDOW_COMMANDS)
        .chain(INPUT_COMMANDS)
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_has_an_audit_class() {
        let mut counts = std::collections::BTreeMap::new();
        for command in all_commands() {
            let class =
                command_class(command).unwrap_or_else(|| panic!("missing class: {command}"));
            *counts.entry(class.as_str()).or_insert(0) += 1;
        }
        assert_eq!(
            counts,
            std::collections::BTreeMap::from([
                ("read", 20),
                ("window", 37),
                ("input", 7),
                ("capture", 4),
                ("debug", 1)
            ])
        );
        assert_eq!(command_class("comp.unknown"), None);
    }

    #[test]
    fn the_surface_is_69_commands_and_14_base_topics() {
        assert_eq!(DIRECT_COMMANDS.len(), 30);
        assert_eq!(WINDOW_COMMANDS.len(), 33);
        assert_eq!(INPUT_COMMANDS.len(), 6);
        let commands = all_commands().collect::<std::collections::BTreeSet<_>>();
        assert_eq!(commands.len(), 69, "no command is in two families");
        assert!(commands.iter().all(|command| command.starts_with("comp.")));
        assert!(
            READ_COMMANDS
                .iter()
                .all(|command| DIRECT_COMMANDS.contains(command))
        );
        assert_eq!(TOPIC_SUFFIXES.len(), 14);
        assert_eq!(
            TOPIC_SUFFIXES
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            14
        );
        assert_eq!(
            command_family("comp.window.focus"),
            Some(CommandFamily::Window)
        );
        assert_eq!(command_family("comp.input.key"), Some(CommandFamily::Input));
        assert_eq!(command_family("comp.ping"), Some(CommandFamily::Direct));
        assert_eq!(
            command_family("comp.window.action"),
            Some(CommandFamily::Window)
        );
        assert_eq!(
            command_family("comp.window.place_as"),
            Some(CommandFamily::Window)
        );
        assert_eq!(
            command_family("comp.window.tile_key"),
            Some(CommandFamily::Window)
        );
        assert_eq!(
            command_family("comp.tiles.get"),
            Some(CommandFamily::Direct)
        );
        assert_eq!(
            command_family("comp.session.get"),
            Some(CommandFamily::Direct)
        );
        assert_eq!(command_family("comp-nested.panel.hold"), None);
        assert_eq!(
            topic_name(NESTED_SERVICE, FOCUS_TOPIC_SUFFIX),
            "comp-nested.focus.changed"
        );
        assert_eq!(
            topic_name(SERVICE, PROPS_TOPIC_SUFFIX),
            "comp.props.changed"
        );
    }
}
