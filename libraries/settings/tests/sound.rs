// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::json;
use settings::registry::{Values, apply, effective};

#[test]
fn sound_preferences_do_not_own_live_levels() {
    let empty = Values::new();
    for (key, value) in [
        (
            "sound.preferred_output",
            json!("alsa_output.pci-0000_00.analog-stereo"),
        ),
        ("sound.test_enabled", json!(false)),
        ("sound.alerts_enabled", json!(false)),
        ("sound.test_sound", json!("chime")),
    ] {
        let values = apply(&empty, &Values::from([(key.into(), value.clone())]), &[]).unwrap();
        assert_eq!(effective(&values, key), Some(value));
        assert!(apply(&empty, &Values::from([(key.into(), json!(123))]), &[]).is_err());
    }
    for key in ["sound.output.volume", "sound.output.mute"] {
        assert!(apply(&empty, &Values::from([(key.into(), json!(0))]), &[]).is_err());
    }
    assert_eq!(
        effective(&empty, "sound.preferred_output"),
        Some(json!(null))
    );
    assert_eq!(effective(&empty, "sound.test_enabled"), Some(json!(true)));
    assert_eq!(effective(&empty, "sound.alerts_enabled"), Some(json!(true)));
    assert!(
        apply(
            &empty,
            &Values::from([("sound.test_sound".into(), json!("../file"))]),
            &[]
        )
        .is_err()
    );
}
