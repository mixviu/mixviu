// SPDX-License-Identifier: MIT OR Apache-2.0
//! Lab CPU chain/shape oracle. No pixels or native correctness claims.
use cosmic_text::{Attrs, Buffer, Family, Metrics, Shaping};
use egui::{Color32, Context, FontDefinitions, FontFamily, FontId, RawInput};
use font_discovery_lab::*;
use std::{collections::BTreeMap, sync::Arc, time::Instant};
use unicode_script::{Script, UnicodeScript};
use unicode_segmentation::UnicodeSegmentation;

fn supports(face: &LoadedFace, c: char) -> bool {
    ttf_parser::Face::parse(face.data.bytes(), face.data.index)
        .unwrap()
        .glyph_index(c)
        .is_some()
}
fn oracle(cat: &Catalogue, mono: bool, cluster: &str) -> String {
    let c = cluster.chars().next().unwrap();
    if cluster.contains('\u{fe0f}') || (c as u32 >= 0x1f000 && !cluster.contains('\u{fe0e}')) {
        return "Noto Color Emoji".into();
    }
    let primary = if mono {
        &cat.policy.mono
    } else {
        &cat.policy.primary
    };
    let mut chain: Vec<&str> = vec![primary];
    let script = if matches!(c as u32, 0x3000..=0x303f | 0xff01..=0xff60 | 0xffe0..=0xffe6) {
        Script::Han
    } else {
        c.script()
    };
    // Independent expected table from the ruling, not Policy::families:
    // otherwise a wrong language table would validate itself.
    let han = match cat.policy.language.as_str() {
        "ja" | "ja-jp" => "Noto Sans CJK JP",
        "ko" | "ko-kr" => "Noto Sans CJK KR",
        "zh-hant" | "zh-hant-cn" | "zh-tw" | "zh-tw-u-co-hans" => "Noto Sans CJK TC",
        "zh-hk" | "zh-mo" if cat.faces.iter().any(|f| f.family == "Noto Sans CJK HK") => {
            "Noto Sans CJK HK"
        }
        "zh-hk" | "zh-mo" => "Noto Sans CJK TC",
        _ => "Noto Sans CJK SC",
    };
    chain.push(match script {
        Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul | Script::Bopomofo => {
            han
        }
        Script::Devanagari => "Noto Sans Devanagari",
        Script::Thai => "Noto Sans Thai",
        Script::Arabic => "Noto Sans Arabic",
        _ if mono => "Noto Sans Mono",
        _ => "Noto Sans",
    });
    chain.extend([
        "Noto Sans Mono",
        han,
        "Noto Sans Devanagari",
        "Noto Sans Thai",
        "Noto Sans Arabic",
        "Noto Sans",
        "Noto Color Emoji",
    ]);
    chain
        .into_iter()
        .find(|n| cat.faces.iter().any(|f| f.family == *n && supports(f, c)))
        .unwrap_or(primary)
        .into()
}
fn main() {
    println!(
        "build_sha={} argv={:?}",
        env!("FONT_LAB_SHA"),
        std::env::args().collect::<Vec<_>>()
    );
    let language = std::env::args().nth(1).unwrap_or("ja".into());
    let primary = std::env::args().nth(2).unwrap_or("Noto Sans".into());
    let eager = std::env::args().nth(3).as_deref() == Some("eager");
    let mut cat = Arc::new(
        discover(
            1,
            directories(None),
            Policy {
                role: Role::Ui,
                language: language.clone(),
                primary: primary.clone(),
                mono: "Noto Sans Mono".into(),
                eager,
            },
            Caps::default(),
        )
        .recv()
        .unwrap(),
    );
    if std::env::args().nth(4).as_deref() == Some("without-hk") {
        Arc::get_mut(&mut cat)
            .unwrap()
            .faces
            .retain(|f| f.family != "Noto Sans CJK HK");
        println!("fixture_without_hk=true");
    }
    assert!(
        cat.faces.iter().any(|f| f.family == primary),
        "missing primary"
    );
    assert!(cat.han().is_some(), "missing Han fixture");
    let worker = cat.clone();
    let (mut cosmic, micros) = std::thread::spawn(move || {
        let start = Instant::now();
        let fonts = worker.cosmic();
        (fonts, start.elapsed().as_micros())
    })
    .join()
    .unwrap();
    println!("cosmic_worker_us={micros} refused={:?}", cat.refused);
    let mut samples: Vec<_> = include_str!("../../samples.tsv")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .map(|l| l.split_once('\t').unwrap())
        .collect();
    samples.extend([
        ("hangul", "한국어 한글"),
        ("traditional", "繁體中文 骨直令"),
        ("mono", "Mono 骨 한"),
        ("text", "©\u{fe0e}"),
        ("presentation", "©\u{fe0f}"),
        ("other-policy", "।"),
    ]);
    let mut orders = Vec::new();
    let mut failures = 0;
    for reverse in [false, true] {
        let ctx = Context::default();
        ctx.set_fonts(FontDefinitions::empty());
        ctx.add_font_provider(Arc::new(Provider(cat.clone())));
        // Reset cosmic per order as well, not just its buffers.
        if reverse {
            let c = cat.clone();
            cosmic = std::thread::spawn(move || c.cosmic()).join().unwrap();
        }
        let mut list = samples.clone();
        if reverse {
            list.reverse();
        }
        let mut history = BTreeMap::new();
        for (name, text) in list {
            let mono = name == "mono";
            let family = if mono {
                FontFamily::Monospace
            } else {
                FontFamily::Proportional
            };
            let _output = ctx.run_ui(RawInput::default(), |ui| {
                ui.fonts_mut(|f| {
                    f.layout_no_wrap(
                        text.into(),
                        FontId::new(14.667, family.clone()),
                        Color32::WHITE,
                    );
                });
            });
            let egui_faces = ctx.fonts_mut(|f| {
                let chars = f.characters(&family);
                text.grapheme_indices(true)
                    .filter(|(_, g)| !g.chars().all(char::is_whitespace))
                    .map(|(i, g)| {
                        (
                            i,
                            chars
                                .get(&g.chars().next().unwrap())
                                .and_then(|v| v.first())
                                .map(|s| s.splitn(3, ':').nth(2).unwrap_or(s).to_owned())
                                .unwrap_or_else(|| {
                                    if mono {
                                        cat.policy.mono.clone()
                                    } else {
                                        primary.clone()
                                    }
                                }),
                        )
                    })
                    .collect::<BTreeMap<_, _>>()
            });
            let mut buffer = Buffer::new(&mut cosmic, Metrics::new(14.667, 20.0));
            buffer.set_text(
                text,
                &Attrs::new().family(if mono {
                    Family::Monospace
                } else {
                    Family::SansSerif
                }),
                Shaping::Advanced,
                None,
            );
            buffer.shape_until_scroll(&mut cosmic, false);
            let mut cosmic_faces: BTreeMap<usize, Vec<String>> = BTreeMap::new();
            for glyph in buffer.layout_runs().flat_map(|r| r.glyphs) {
                let face = cosmic.db().face(glyph.font_id).unwrap();
                let family = face.families[0].0.clone();
                let cluster = text
                    .grapheme_indices(true)
                    .find(|(i, g)| *i <= glyph.start && glyph.start < i + g.len())
                    .unwrap()
                    .0;
                cosmic_faces
                    .entry(cluster)
                    .or_default()
                    .push(family.clone());
                println!(
                    "glyph sample={name} reverse={reverse} start={} end={} id={} face={family:?} index={}",
                    glyph.start, glyph.end, glyph.glyph_id, face.index
                );
            }
            for (i, cluster) in text
                .grapheme_indices(true)
                .filter(|(_, g)| !g.chars().all(char::is_whitespace))
            {
                let expected = oracle(&cat, mono, cluster);
                let eg = &egui_faces[&i];
                let co = cosmic_faces.get(&i).cloned().unwrap_or_default();
                let emoji = matches!(name, "emoji" | "presentation" | "text");
                let eg_ok = *eg == expected;
                let co_ok = !co.is_empty() && co.iter().all(|f| *f == expected);
                let agree = !co.is_empty() && co.iter().all(|f| f == eg);
                println!(
                    "cell language={language} primary={primary:?} eager={eager} reverse={reverse} sample={name} byte={i} cluster={cluster:?} expected={expected:?} egui={eg:?} cosmic={co:?} P1_P2={} P4={} P5={}",
                    if emoji {
                        "NOT RUN"
                    } else if eg_ok && co_ok {
                        "pass"
                    } else {
                        "fail"
                    },
                    if !emoji {
                        "NOT RUN"
                    } else if eg_ok && co_ok {
                        "pass"
                    } else {
                        "fail"
                    },
                    if agree { "pass" } else { "fail" }
                );
                // P4 is explicitly a recorded non-blocking engine limit in §1.
                if !emoji && (!eg_ok || !co_ok || !agree) {
                    failures += 1;
                }
                history.insert((name, i), (eg.clone(), co));
            }
        }
        orders.push(history);
    }
    let order_ok = orders[0] == orders[1];
    println!(
        "P3={} contract_candidates={failures}",
        if order_ok { "pass" } else { "fail" }
    );
    if !order_ok || failures > 0 {
        std::process::exit(2);
    }
}
