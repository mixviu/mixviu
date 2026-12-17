// Adapted from craft-libs crates/testkit/src/hostile.rs @2d21b372f
// Copyright (c) 2026 ArtCraft Team and the craft-libs contributors (MIT OR Apache-2.0)
use std::fmt::Write as _;
const EXTREMES: [u64; 8] = [0, 1, 0x7f, 0x80, 0xff, 0xffff, 0x8000_0000, u64::MAX];
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rng(pub u64);

impl Rng {
    /// The next value.
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// A value below `n`, or 0 when `n` is 0.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
}

/// One damaged copy of a seed, from [`mutations`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mutation {
    /// The damaged bytes.
    pub bytes: Vec<u8>,
    /// The edits made, in order, separated by spaces, such as `flip[3].5 del[7..9]`.
    pub label: String,
}

/// `rounds` damaged copies of `seed`, in a sequence fixed by the seed's length and `rounds`.
///
/// An empty seed yields no copies, since there is no byte to edit.
///
pub fn mutations(seed: &[u8], rounds: usize) -> Mutations<'_> {
    Mutations {
        seed,
        rng: Rng((0x5EED_F00D ^ seed.len() as u64) | 1),
        remaining: if seed.is_empty() { 0 } else { rounds },
    }
}

/// The iterator [`mutations`] returns.
#[derive(Clone, Debug)]
pub struct Mutations<'a> {
    seed: &'a [u8],
    rng: Rng,
    remaining: usize,
}

impl Iterator for Mutations<'_> {
    type Item = Mutation;

    fn next(&mut self) -> Option<Mutation> {
        if self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let rng = &mut self.rng;
        let mut d = self.seed.to_vec();
        let mut label = String::new();
        for _ in 0..1 + rng.below(4) {
            if d.is_empty() {
                break;
            }
            if !label.is_empty() {
                label.push(' ');
            }
            let pos = rng.below(d.len());
            match rng.below(7) {
                0 => {
                    let b = rng.below(8);
                    if let Some(byte) = d.get_mut(pos) {
                        *byte ^= 1 << b;
                    }
                    let _ = write!(label, "flip[{pos}].{b}");
                }
                1 => {
                    let value = rng.next_u64() as u8;
                    if let Some(byte) = d.get_mut(pos) {
                        *byte = value;
                    }
                    let _ = write!(label, "set[{pos}]={value:#x}");
                }
                2..=4 => {
                    let w = [1usize, 2, 4, 8][rng.below(4)];
                    let v = EXTREMES[rng.below(EXTREMES.len())];
                    let be = rng.below(2) == 0;
                    let all = if be { v.to_be_bytes() } else { v.to_le_bytes() };
                    let bytes = if be { &all[8 - w..] } else { &all[..w] };
                    let end = (pos + w).min(d.len());
                    if let (Some(target), Some(source)) =
                        (d.get_mut(pos..end), bytes.get(..end - pos))
                    {
                        target.copy_from_slice(source);
                    }
                    let _ = write!(
                        label,
                        "put{w}{}[{pos}]={v:#x}",
                        if be { "be" } else { "le" }
                    );
                }
                5 => {
                    let n = 1 + rng.below(16);
                    let end = (pos + n).min(d.len());
                    d.drain(pos..end);
                    let _ = write!(label, "del[{pos}..{end}]");
                }
                _ => {
                    d.truncate(pos);
                    let _ = write!(label, "trunc{pos}");
                }
            }
        }
        Some(Mutation { bytes: d, label })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for Mutations<'_> {}

/// Test-only sweep: seed, every strict prefix, then 2,000 reproducible edits.
/// Replay by running the named test; seed name, round and edit label identify
/// the exact bytes. A single worker avoids a thread per input.
pub fn hammer(name: &str, seed: &[u8], mut parse: impl FnMut(&[u8]) + Send + 'static) {
    use std::{
        panic::{AssertUnwindSafe, catch_unwind},
        sync::mpsc,
        time::Duration,
    };
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let (done, results) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        while let Ok(bytes) = rx.recv() {
            let result = catch_unwind(AssertUnwindSafe(|| parse(&bytes))).map_err(|p| {
                p.downcast_ref::<String>()
                    .cloned()
                    .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "non-text panic".into())
            });
            if done.send(result).is_err() {
                break;
            }
        }
    });
    let cases = std::iter::once(Mutation {
        bytes: seed.to_vec(),
        label: "seed".into(),
    })
    .chain((0..seed.len()).map(|n| Mutation {
        bytes: seed[..n].to_vec(),
        label: format!("prefix[{n}]"),
    }))
    .chain(mutations(seed, 2_000).enumerate().map(|(n, mut m)| {
        m.label = format!("round[{n}] {}", m.label);
        m
    }));
    for case in cases {
        let label = format!("{name}: {} len={}", case.label, case.bytes.len());
        tx.send(case.bytes).expect("hammer worker");
        match results.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(panic)) => panic!("{label}: {panic}"),
            Err(error) => panic!("{label}: per-case deadline 5s: {error}"),
        }
    }
    drop(tx);
    worker.join().expect("hammer worker join");
}

#[test]
fn mutation_replay_matches_pinned_source() {
    let cases: Vec<_> = mutations(&[0, 1, 2, 3], 4).collect();
    assert_eq!(
        cases.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(),
        ["put1be[3]=0x0", "trunc2", "put4le[1]=0x1", "put4be[0]=0x1"]
    );
    assert_eq!(cases, mutations(&[0, 1, 2, 3], 4).collect::<Vec<_>>());
}

#[test]
#[should_panic(expected = "demo: prefix[2] len=2: parser boom")]
fn parser_panics_keep_the_replay_label_and_payload() {
    hammer("demo", b"123", |bytes| {
        assert!(bytes.len() != 2, "parser boom");
    });
}
