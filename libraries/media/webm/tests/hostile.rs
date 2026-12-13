#[path = "../../test_support/hammer.rs"]
mod hammer;
use media_webm::{Demuxer, Reader};
use std::io::Cursor;

#[test]
fn webm_parser_hammer() {
    for (name, seed) in [
        ("AV1", include_bytes!("fixtures/rav1e.webm").as_slice()),
        ("Opus", include_bytes!("fixtures/sine.webm").as_slice()),
    ] {
        assert!(Demuxer::new(seed).is_ok());
        hammer::hammer(name, seed, |bytes| {
            if let Ok(mut d) = Demuxer::new(bytes) {
                while d.next_packet().is_some() {}
                let _ = d.seek(100);
            }
            if let Ok(mut r) = Reader::open(Cursor::new(bytes)) {
                while matches!(r.next_packet(), Ok(Some(_))) {}
                let _ = r.seek(100);
            }
            let _ = media_webm::av1_config(bytes);
        });
    }
}
