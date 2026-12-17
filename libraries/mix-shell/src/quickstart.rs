// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>

use mix::value::Value;

const SCRIPT: &str = include_str!("../../../share/quickstart/try-mixviu.mix");
const ALLOWED_SIGNERS: &str = include_str!("../../../etc/release/allowed_signers");

pub(super) fn run(args: &[String], no_prelude: bool) -> i32 {
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(error) => {
            eprintln!("mix try: cannot locate the bootstrap executable: {error}");
            return 1;
        }
    };
    let provenance =
        super::script_meta::provenance(Some("try-mixviu.mix"), SCRIPT.as_bytes(), None);
    super::warn_trailing_flag_args(args, mix::parse_script_header(SCRIPT).version_flag_script);
    super::run_source(
        SCRIPT,
        Some("<mix-static try>"),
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
            SCRIPT,
            std::fs::read_to_string(root.join("share/quickstart/try-mixviu.mix")).unwrap()
        );
        assert_eq!(
            ALLOWED_SIGNERS,
            std::fs::read_to_string(root.join("etc/release/allowed_signers")).unwrap()
        );
    }
}
