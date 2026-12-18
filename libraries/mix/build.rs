// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
fn main() {
    #[cfg(feature = "manual")]
    pack_manual();
    // Read the host's registration sites without linking the widget toolkit
    // into the shell. Conditional services are part of the host vocabulary.
    // Read the manifest dir at run time: env! is frozen when the build script
    // is compiled, and a cached build-script binary from another checkout
    // (shared target dir or sccache) then points at a tree that may be gone,
    // which silently yields an empty vocabulary.
    let manifest = std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let path = std::path::Path::new(&manifest).join("../viu/src/runtime.rs");
    println!("cargo:rerun-if-changed={}", path.display());
    let standalone = !path.is_file();
    let source = if !standalone {
        std::fs::read_to_string(path).expect("viu registration source")
    } else {
        // A standalone lib-mix build has no widget host. Keep the shell
        // buildable, but do not pretend to know that host's vocabulary.
        println!(
            "cargo:warning=viu sources absent; host: viu lint vocabulary unavailable in this standalone build"
        );
        String::new()
    };
    let mut names = std::collections::BTreeSet::new();
    for tail in source.split("eval.register(").skip(1) {
        let tail = tail.trim_start();
        let name = tail
            .strip_prefix('"')
            .expect("literal host builtin name")
            .split('"')
            .next()
            .unwrap();
        assert!(name.starts_with("viu_"), "unexpected host builtin {name}");
        names.insert(name);
    }
    assert!(standalone || !names.is_empty(), "missing viu registrations");
    let output = format!(
        "pub const VIU_EXTENSIONS: &[&str] = &{:?};",
        names.into_iter().collect::<Vec<_>>()
    );
    std::fs::write(
        std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("viu_extensions.rs"),
        output,
    )
    .unwrap();
}

/// Pack `docs/mix/*.md` into one zstd frame for `src/manual.rs`, so a binary
/// copied alone still has `mix man`. The layout is, per page in name order,
/// `u32 LE name length, name, u32 LE body length, body`.
#[cfg(feature = "manual")]
fn pack_manual() {
    use std::path::{Path, PathBuf};

    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../docs/mix");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".md"))
        .collect();
    names.sort();
    let mut packed = Vec::new();
    for name in &names {
        let path = dir.join(name);
        println!("cargo:rerun-if-changed={}", path.display());
        let body = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        packed.extend_from_slice(&(name.len() as u32).to_le_bytes());
        packed.extend_from_slice(name.as_bytes());
        packed.extend_from_slice(&(body.len() as u32).to_le_bytes());
        packed.extend_from_slice(&body);
    }
    let compressed = structured_zstd::encoding::compress_slice_to_vec(
        &packed,
        structured_zstd::encoding::CompressionLevel::Best,
    );
    let out = Path::new(&std::env::var("OUT_DIR").unwrap()).join("manual.zst");
    std::fs::write(&out, compressed).unwrap_or_else(|e| panic!("write {}: {e}", out.display()));
}
