use media_play::Source;
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    process::Command,
};

const WEBM: &[u8] = include_bytes!("../../../libraries/media/webm/tests/fixtures/rav1e.webm");

struct CountedFile<'a> {
    file: File,
    bytes_read: &'a mut usize,
}

impl Read for CountedFile<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.file.read(buf)?;
        *self.bytes_read += count;
        Ok(count)
    }
}

impl Seek for CountedFile<'_> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.file.seek(pos)
    }
}

#[test]
fn decode_sparse_webm_over_256_mib() {
    let dir = tempfile::tempdir().unwrap();
    let small = dir.path().join("small.webm");
    fs::write(&small, WEBM).unwrap();
    let large = dir.path().join("large.dat");
    let mut file = File::create(&large).unwrap();
    let segment_size = WEBM
        .windows(4)
        .position(|b| b == [0x18, 0x53, 0x80, 0x67])
        .unwrap()
        + 4;
    // Make the Segment size unknown so top-level Void elements can follow
    // the fixture's Cues without changing any relative offsets.
    assert_eq!(WEBM[segment_size], 1);
    file.write_all(&WEBM[..segment_size]).unwrap();
    file.write_all(&[1, 255, 255, 255, 255, 255, 255, 255])
        .unwrap();
    file.write_all(&WEBM[segment_size + 8..]).unwrap();
    for _ in 0..5 {
        let gap: u64 = 60 * 1024 * 1024;
        file.write_all(&[0xec]).unwrap();
        file.write_all(&((1 << 56) | gap).to_be_bytes()).unwrap();
        file.seek(SeekFrom::Current(gap as i64)).unwrap();
    }
    let len = file.stream_position().unwrap();
    file.set_len(len).unwrap();
    assert!(file.metadata().unwrap().len() > 256 * 1024 * 1024);
    drop(file);

    let mut bytes_read = 0;
    let mut source = Source::from_reader(CountedFile {
        file: File::open(&large).unwrap(),
        bytes_read: &mut bytes_read,
    })
    .unwrap();
    let mut decoder = source.video_decoder(1).unwrap();
    let mut pictures = 0;
    let mut emit = |_| {
        pictures += 1;
        Ok(())
    };
    while let Some(packet) = source.next_packet().unwrap() {
        decoder.submit(packet.as_packet(), &mut emit).unwrap();
    }
    decoder.finish(emit).unwrap();
    assert_eq!(pictures, 10);
    drop(source);
    assert!(bytes_read < 64 * 1024, "read {bytes_read} bytes");

    let decode = |input: &std::path::Path, output: &str| {
        let output = dir.path().join(output);
        let run = Command::new(env!("CARGO_BIN_EXE_av"))
            .arg("decode")
            .arg(input)
            .arg("--framemd5")
            .arg(&output)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
        fs::read(output).unwrap()
    };
    assert_eq!(decode(&small, "small.md5"), decode(&large, "large.md5"));
}

#[test]
fn truncated_webm_leaves_no_output_file() {
    let dir = tempfile::tempdir().unwrap();
    let cut = dir.path().join("cut.webm");
    let first_cluster = WEBM
        .windows(4)
        .position(|b| b == [0x1f, 0x43, 0xb6, 0x75])
        .unwrap();
    fs::write(
        &cut,
        &WEBM[..first_cluster + (WEBM.len() - first_cluster) / 2],
    )
    .unwrap();
    let y4m = dir.path().join("out.y4m");
    let md5 = dir.path().join("out.md5");
    let run = Command::new(env!("CARGO_BIN_EXE_av"))
        .arg("decode")
        .arg(&cut)
        .arg("--y4m")
        .arg(&y4m)
        .arg("--framemd5")
        .arg(&md5)
        .output()
        .unwrap();
    assert!(
        !run.status.success(),
        "truncated WebM unexpectedly succeeded"
    );
    assert!(!y4m.exists());
    assert!(!md5.exists());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}
