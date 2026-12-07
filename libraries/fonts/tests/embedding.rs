// SPDX-License-Identifier: MIT OR Apache-2.0
//! Regression check for the duplicate consumer embeddings removed in slice 1.
#[test]
fn consumers_share_the_catalogue_instead_of_embedding_fonts() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for file in [
        "libraries/theme/src/fonts.rs",
        "libraries/toolkit/src/fonts.rs",
        "libraries/toolkit/src/fonts/optional.rs",
        "libraries/viu/src/fonts.rs",
        "libraries/viu/src/annotation/paint.rs",
        "libraries/viu/src/annotation/mod.rs",
        "libraries/assets/src/mix.rs",
        "engines/viud/crates/decor/src/text.rs",
    ] {
        let text = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(
            !text.contains("include_bytes!"),
            "duplicate embedding in {file}"
        );
    }
    let mut files = std::collections::BTreeSet::new();
    for face in fonts::EMBEDDED {
        assert!(files.insert(face.name));
        let name = format!("{}.ttf", face.name);
        let original = root.join("libraries/toolkit/assets/fonts").join(&name);
        assert_eq!(face.bytes, std::fs::read(original).unwrap());
        assert!(!root.join("libraries/viu/assets/fonts").join(name).exists());
    }
}
