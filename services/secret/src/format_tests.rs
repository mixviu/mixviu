// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
use super::{Error, codec::*, crypto::*, format::*, items, tests::*};

#[test]
fn wrap_and_body_known_answers() {
    // AES-256-GCM with zero key and nonce. Pin the full 32-byte
    // wrap ciphertext and the authenticated empty and one-block bodies.
    for (n, answer) in [
        (0, "530f8afbc74536b9a963b4f1c4cb738b"),
        (
            16,
            "cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919",
        ),
        (
            32,
            "cea7403d4d606b6e074ec5d3baf39d18726003ca37a62a74d1a2f58e7506358ed1d3084c99aa8a9fdabb3e83eb28c15d",
        ),
    ] {
        let mut out = vec![0; n];
        seal(&Key::default(), [0; 12], &[], &mut out).unwrap();
        assert_eq!(hex::encode(&out), answer);
        assert!(open(&Key::default(), [0; 12], &[], &out).unwrap().len() == n);
    }
}
fn table(ids: &[&[u8]], keys: &[&[u8]], value: &[u8]) -> Vec<u8> {
    let mut t = vec![];
    size(&mut t, ids.len());
    for id in ids {
        field(&mut t, id);
        size(&mut t, keys.len());
        for k in keys {
            field(&mut t, k);
            field(&mut t, value)
        }
    }
    t
}
#[test]
fn canonical_table_and_body_bounds() {
    let a = &[b'a'; 32][..];
    let b = &[b'b'; 32][..];
    for ids in [
        vec![a, a],
        vec![b, a],
        vec![&a[..31]],
        vec![&[b'X'; 32]],
        vec![&[255; 32]],
    ] {
        assert!(read_table(&table(&ids, &[], b"")).is_err())
    }
    for keys in [
        vec![b"a".as_slice(), b"a"],
        vec![b"b", b"a"],
        vec![&[255]],
        vec![&[0; 1025]],
        vec![b"x"; 65],
    ] {
        assert!(read_table(&table(&[a], &keys, b"")).is_err())
    }
    for value in [&[255][..], &[0; 1025]] {
        assert!(read_table(&table(&[a], &[b"a"], value)).is_err())
    }
    let mut t = table(&[a, b], &[b"x"], &[0; 1024]);
    let attrs = read_table(&t).unwrap();
    for n in 0..t.len() {
        assert!(read_table(&t[..n]).is_err())
    }
    t.push(0);
    assert!(read_table(&t).is_err());
    assert!(read_table(&4097u32.to_le_bytes()).is_err());
    let mut body = vec![];
    for id in [a, b] {
        field(&mut body, id);
        for _ in 0..3 {
            field(&mut body, b"x")
        }
        body.extend([0; 16]);
    }
    assert!(read_body(&body, &attrs).is_ok());
    for n in 0..body.len() {
        assert!(read_body(&body[..n], &attrs).is_err())
    }
    for (index, value) in [(4, b'b'), (40, 255), (45, 255)] {
        let mut bad = body.clone();
        bad[index] = value;
        assert!(read_body(&bad, &attrs).is_err())
    }
    body.push(0);
    assert!(read_body(&body, &attrs).is_err());
}
#[test]
fn header_limits_edits_truncation_and_generation_swap() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = load(temp.path());
    let id = create(&mut store);
    let old = store.image.as_ref().unwrap().bytes.clone();
    let old_body = old.len()
        - 16
        - (64 + "text/plain".len() + "sentinel-label".len() + "synthetic".len())
        - 16;
    for n in 0..old.len() {
        assert!(matches!(
            Image::parse(old[..n].to_vec()),
            Err(Error::Tampered)
        ))
    }
    for (at, value) in [
        (11, 99_999u32),
        (11, 10_000_001),
        (115, 1_048_577),
        (old_body + 12, 16_777_217),
        (old_body + 12, 15),
    ] {
        let mut bad = old.clone();
        bad[at..at + 4].copy_from_slice(&value.to_le_bytes());
        assert!(Image::parse(bad).is_err())
    }
    for at in [0, 8, 10] {
        let mut bad = old.clone();
        bad[at] = 255;
        assert!(Image::parse(bad).is_err())
    }
    let mut bad = old.clone();
    bad.push(0);
    assert!(Image::parse(bad).is_err());
    let mut key = Key::default();
    key.copy_from_slice(&std::fs::read(temp.path().join("keys/login.key")).unwrap());
    for at in [old_body - 1, old_body, old_body + 16, old.len() - 1, 107] {
        let mut bad = old.clone();
        bad[at] ^= 2;
        assert!(matches!(
            Image::parse(bad).unwrap().unlock(&key),
            Err(Error::Tampered)
        ))
    }
    items::mutate(
        &mut store,
        "secret.item.set",
        &serde_json::json!({"id":id,"label":"edited"}),
    )
    .unwrap();
    let mut bad = store.image.as_ref().unwrap().bytes[..old_body].to_vec();
    bad.extend(&old[old_body..]);
    assert!(matches!(
        Image::parse(bad).unwrap().unlock(&key),
        Err(Error::Tampered)
    ));
}
