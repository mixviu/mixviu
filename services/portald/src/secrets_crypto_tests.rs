// SPDX-License-Identifier: MIT
// Vectors from oo7 0.7.3, client/src/key.rs and client/src/crypto/mod.rs.
// Copyright (c) 2022 Bilal Elmoussaoui, Sophie Herold, Maximiliano Sandoval, Dhanuka Warusadura

use super::*;

const PRIVATE: [u8; 128] = [
    41, 20, 63, 236, 246, 132, 109, 70, 172, 121, 45, 66, 129, 21, 247, 91, 96, 217, 56, 201, 205,
    56, 17, 178, 202, 81, 71, 104, 233, 89, 87, 32, 88, 146, 107, 224, 56, 103, 111, 74, 143, 80,
    170, 40, 5, 52, 48, 90, 75, 71, 193, 224, 222, 57, 91, 81, 66, 1, 6, 88, 137, 66, 102, 207, 55,
    95, 67, 92, 140, 227, 242, 153, 185, 195, 89, 236, 146, 242, 88, 215, 1, 7, 135, 254, 85, 165,
    236, 110, 22, 79, 107, 254, 149, 164, 243, 94, 129, 198, 45, 208, 132, 166, 0, 153, 243, 160,
    255, 188, 59, 216, 99, 221, 85, 162, 116, 210, 160, 117, 201, 39, 179, 123, 107, 8, 242, 139,
    207, 250,
];
const KEY: [u8; 16] = [
    132, 3, 113, 222, 81, 209, 49, 43, 81, 232, 243, 46, 1, 103, 184, 42,
];

#[test]
fn oakley_known_answers() {
    let peer = [
        50, 233, 76, 88, 47, 206, 235, 107, 9, 232, 98, 14, 188, 214, 209, 77, 35, 66, 109, 119,
        24, 191, 120, 90, 242, 198, 240, 115, 200, 66, 51, 180, 8, 164, 89, 9, 229, 31, 160, 31,
        156, 101, 169, 60, 63, 247, 37, 255, 75, 198, 62, 235, 50, 29, 221, 245, 29, 248, 140, 209,
        62, 215, 2, 137, 82, 77, 248, 242, 56, 176, 118, 183, 124, 74, 26, 133, 188, 47, 31, 141,
        232, 194, 92, 18, 69, 3, 56, 153, 42, 9, 143, 81, 197, 159, 200, 197, 221, 74, 186, 157,
        158, 36, 74, 125, 11, 234, 33, 2, 5, 36, 206, 248, 155, 157, 145, 159, 238, 19, 185, 194,
        134, 3, 195, 198, 60, 100, 159, 31,
    ];
    let expected = [
        9, 192, 210, 81, 212, 191, 74, 119, 22, 172, 81, 142, 124, 89, 17, 71, 118, 190, 81, 71,
        49, 149, 200, 204, 14, 47, 111, 165, 119, 103, 216, 102, 111, 93, 242, 64, 73, 224, 165,
        11, 127, 219, 197, 188, 168, 222, 254, 10, 104, 81, 8, 206, 237, 119, 225, 100, 78, 196,
        89, 163, 63, 169, 77, 236, 80, 241, 189, 49, 27, 40, 243, 229, 66, 53, 80, 86, 44, 213, 87,
        186, 68, 55, 216, 56, 236, 51, 229, 44, 174, 18, 87, 141, 85, 71, 185, 203, 208, 144, 190,
        117, 141, 255, 153, 106, 123, 28, 152, 200, 237, 189, 176, 20, 80, 211, 33, 158, 232, 194,
        145, 45, 194, 35, 108, 106, 214, 221, 159, 137,
    ];
    let private = U1024::from_be_slice(&PRIVATE);
    let (public, key) = derive(&private, peer_key(&peer).unwrap()).unwrap();
    assert!(public == expected);
    assert!(*key == KEY);

    // This short peer key yields a shared integer whose top byte is zero.
    let (_, key) = derive(&private, peer_key(&[125, 41]).unwrap()).unwrap();
    assert!(
        *key == [
            45, 9, 43, 36, 239, 251, 6, 77, 119, 146, 59, 198, 169, 6, 54, 11
        ]
    );
}

#[test]
fn aes_known_answer() {
    let iv = [
        78, 82, 67, 158, 214, 102, 48, 109, 84, 107, 94, 54, 225, 29, 186, 246,
    ];
    let value = b"some data";
    let cipher = encrypt(&KEY, &iv, value).unwrap();
    assert!(
        *cipher
            == [
                241, 233, 175, 173, 142, 44, 63, 240, 77, 154, 211, 233, 217, 170, 49, 142
            ]
    );
    assert!(*open(&KEY, &iv, cipher).unwrap() == value);
}

#[test]
fn random_exchange_and_iv_round_trip() {
    let private = U256::from(37u8);
    let (public, _) = derive(&private, U1024::from(2u8)).unwrap();
    let (peer, key) = exchange(&public).unwrap();
    let (_, other_key) = derive(&private, peer_key(&peer).unwrap()).unwrap();
    assert!(*key == *other_key);
    let (iv, cipher) = seal(&key, b"synthetic").unwrap();
    let (next_iv, _) = seal(&key, b"synthetic").unwrap();
    assert!(iv != next_iv);
    let mut bad_iv = iv;
    bad_iv[15] ^= 7; // The last PKCS#7 padding byte becomes zero.
    assert!(open(&key, &bad_iv, Zeroizing::new(cipher.to_vec())).is_err());
    assert!(*open(&key, &iv, cipher).unwrap() == b"synthetic");
    assert!(open(&key, &iv, Zeroizing::new(vec![0; 15])).is_err());
}

#[test]
fn rejects_peers_outside_group_bounds() {
    let p = Group::MODULUS.as_ref();
    for invalid in [
        &[][..],
        &[0],
        &[1],
        &p.to_be_bytes(),
        &p.wrapping_sub(&U1024::ONE).to_be_bytes(),
        &[1; 129],
    ] {
        assert!(exchange(invalid).is_err());
    }
}
