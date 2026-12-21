// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use mix::value::Value;

const TRY_SCRIPT: &str = include_str!("../../../share/quickstart/try-mixviu.mix");
const INSTALL_SCRIPT: &str = concat!(
    "-- version-flag: script\n$quickstart_library = true\n",
    include_str!("../../../share/quickstart/try-mixviu.mix"),
    "\n",
    include_str!("../../../share/quickstart/install-mixviu.mix"),
);
const INSTALL_GUEST: &str = concat!(
    "$quickstart_library = true\n",
    include_str!("../../../share/quickstart/try-mixviu.mix"),
    "\n",
    include_str!("../../../share/quickstart/install-guest.mix"),
);
const ALLOWED_SIGNERS: &str = include_str!("../../../etc/release/allowed_signers");

pub(super) fn run(entry: &str, args: &[String], no_prelude: bool) -> i32 {
    let (script, file, label) = match entry {
        "try" => (TRY_SCRIPT, "try-mixviu.mix", "<mixit try>"),
        "install" => (INSTALL_SCRIPT, "install-mixviu.mix", "<mixit install>"),
        _ => unreachable!("quickstart entry is checked by the caller"),
    };
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("mix {entry}: cannot locate the bootstrap executable: {error}");
            return 1;
        }
    };
    let provenance = super::script_meta::provenance(Some(file), script.as_bytes(), None);
    super::warn_trailing_flag_args(args, mix::parse_script_header(script).version_flag_script);
    super::run_source(
        script,
        Some(label),
        args,
        no_prelude,
        Some(provenance),
        &[
            (
                "quickstart_exe",
                Value::String(exe.to_string_lossy().into_owned()),
            ),
            (
                "quickstart_allowed_signers",
                Value::String(ALLOWED_SIGNERS.into()),
            ),
            (
                "quickstart_guest_source",
                if entry == "install" {
                    Value::String(INSTALL_GUEST.into())
                } else {
                    Value::Nil
                },
            ),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_assets_match_the_checkout() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert_eq!(
            TRY_SCRIPT,
            std::fs::read_to_string(root.join("share/quickstart/try-mixviu.mix")).unwrap()
        );
        assert_eq!(
            ALLOWED_SIGNERS,
            std::fs::read_to_string(root.join("etc/release/allowed_signers")).unwrap()
        );
    }
}
