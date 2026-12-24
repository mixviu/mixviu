use motion::{
    Property,
    scene::{Entrance, MENU_PRESET},
};

#[test]
fn menu_is_visible_immediately_and_opaque_by_eighty_ms() {
    let menu = Entrance::Name(MENU_PRESET.into());
    menu.validate().unwrap();
    let p = menu.playback(0., 0, false);
    assert_eq!(p.timing.delay, 0.);
    assert!(p.sample(0.).get(Property::Opacity) > 0.);
    assert!(
        p.sample(0.040).get(Property::Opacity) > 0.6,
        "quick ease-out"
    );
    assert_eq!(p.sample(0.080).get(Property::Opacity), 1.);
    let exit = menu.playback(0., 0, true);
    assert_eq!(exit.timing.duration, 0.080);
    assert_eq!(exit.sample(0.).get(Property::Opacity), 1.);
    assert!(
        exit.sample(0.040).get(Property::Opacity) > 0.5,
        "quick ease-in exit"
    );
    assert_eq!(exit.sample(0.080).get(Property::Opacity), 0.);
    assert_eq!(
        motion::scene::sample(Some(&p), 0., true).get(Property::Opacity),
        1.
    );
    assert_eq!(
        Entrance::Name("fade".into())
            .playback(0., 0, false)
            .timing
            .duration,
        1.
    );
}
