#[path = "../../test_support/hammer.rs"]
mod hammer;

#[test]
fn opus_packet_parser_hammer() {
    for seed in [
        &[0xf8, 0xff, 0xfe][..],
        &[0xfb, 2, 0xff, 0xfe, 0xff, 0xfe][..],
    ] {
        assert!(opus_pure::packet::samples_48k(seed).is_ok());
        hammer::hammer("Opus packet", seed, |bytes| {
            let _ = opus_pure::packet::frame_count(bytes);
            let _ = opus_pure::packet::samples_48k(bytes);
            let _ = opus_pure::packet::channels(bytes);
            let _ = opus_pure::packet::mode(bytes);
            let _ = opus_pure::packet::bandwidth(bytes);
        });
    }
}
