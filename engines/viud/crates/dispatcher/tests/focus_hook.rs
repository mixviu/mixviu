// SPDX-License-Identifier: MIT OR Apache-2.0
//! Production keyboard focus must retain compositor recency bookkeeping.
#[test]
fn production_keyboard_focus_uses_the_hook() {
    fn scan(root: &std::path::Path, path: &std::path::Path, hooks: &mut usize) {
        for entry in std::fs::read_dir(path).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap();
            // Isolated tests/testkit control their own seat. Production modules
            // must never be placed under these exempt directory components.
            if relative.components().any(|part| {
                part.as_os_str() == "tests"
                    || part.as_os_str() == "testkit"
                    || part.as_os_str() == "target"
            }) {
                continue;
            }
            if path.is_dir() {
                scan(root, &path, hooks);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                let source = std::fs::read_to_string(&path).unwrap();
                for (index, line) in source.lines().enumerate() {
                    let line = line.trim();
                    if line.starts_with("//")
                        || !(line.contains(".set_focus(")
                            || (line.contains("KeyboardHandle") && line.contains("::set_focus(")))
                    {
                        continue;
                    }
                    if relative == std::path::Path::new("crates/dispatcher/src/state.rs")
                        && line == "keyboard.set_focus(self, focus, serial);"
                    {
                        *hooks += 1;
                    } else if relative
                        == std::path::Path::new("crates/dispatcher/src/wire/tablet.rs")
                        && line.contains("pad.set_focus(")
                    {
                        // Tablet-pad focus is not keyboard focus.
                    } else if relative
                        == std::path::Path::new("crates/world/src/comp/placement_menu.rs")
                        && line == "handle.set_focus(data, focus, serial);"
                    {
                        // The window menu's keyboard grab passes on a focus
                        // change that the hook already made.
                    } else {
                        panic!(
                            "keyboard focus bypasses hook: {}:{}: {line}",
                            relative.display(),
                            index + 1
                        );
                    }
                }
            }
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut hooks = 0;
    scan(&root, &root, &mut hooks);
    assert_eq!(hooks, 1, "expected exactly one native keyboard focus hook");
}
