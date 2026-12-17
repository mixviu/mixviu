#[path = "../../test_support/hammer.rs"]
mod hammer;

#[test]
fn vfl_parser_hammer() {
    use media_vfl::{
        Frame, Pixels, Writer,
        reader::{Markers, Reader},
    };
    let root = std::env::temp_dir().join(format!(
        "vfl-hammer-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut w = Writer::new(root.clone(), 2, 2, 30).unwrap();
    w.origin(0).unwrap();
    w.frame(Frame {
        slot: 0,
        pixels: Pixels::Bgra(vec![1; 16].into()),
    })
    .unwrap();
    w.frame(Frame {
        slot: 1,
        pixels: Pixels::Marker(
            serde_json::json!({"seq":0,"t_us":0,"frame":0,"label":"seed","data":null}),
        ),
    })
    .unwrap();
    w.finish(1, 0, 0, None, true).unwrap();
    drop(w);
    assert!(Reader::open(&root).unwrap().read().unwrap().is_some());
    for file in [
        "manifest.json",
        "chunk-000000.bin",
        "frames.jsonl",
        "markers.jsonl",
        "complete.json",
        "chunk-000000.json",
    ] {
        let path = root.join(file);
        let original = std::fs::read(&path).unwrap();
        let dir = root.clone();
        let target = path.clone();
        hammer::hammer(file, &original, move |bytes| {
            std::fs::write(&target, bytes).unwrap();
            if let Ok(mut r) = Reader::open(&dir) {
                while matches!(r.read(), Ok(Some(_))) {}
                let _ = r.seek(0);
            }
            if let Ok(mut m) = Markers::open(&dir) {
                while matches!(m.read(), Ok(Some(_))) {}
            }
        });
        std::fs::write(path, original).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}
