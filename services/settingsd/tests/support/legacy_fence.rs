// SPDX-License-Identifier: MIT OR Apache-2.0
//! Legacy compatibility cases become no-write refusal cases after the bridge.
pub fn refused(texts: &[&str]) -> bool {
    if design::INTERPRETATION_REVISION <= 1 {
        return false;
    }
    for text in texts {
        let root = tempfile::tempdir().unwrap();
        let primary = root.path().join("desktop.conf.mix");
        let backup = root.path().join("desktop.previous.conf.mix");
        std::fs::write(&primary, text).unwrap();
        std::fs::write(&backup, text).unwrap();
        let error = settingsd::store::Store::open(root.path(), &settings::Binding {
            instance: "example".into(), profile: "default".into(),
        }).err().expect("legacy open must refuse").to_string();
        assert!(error.contains(settingsd::store::BRIDGE_RELEASE), "{error}");
        assert!(error.contains("format"), "{error}");
        assert_eq!(std::fs::read(&primary).unwrap(), text.as_bytes());
        assert_eq!(std::fs::read(&backup).unwrap(), text.as_bytes());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 2,
                   "refusal must precede locks and evidence");
    }
    true
}
