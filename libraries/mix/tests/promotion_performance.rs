// SPDX-License-Identifier: MIT OR Apache-2.0
//! Manual, same-worker comparison; not a timing assertion in CI.
use mix::{
    evaluator::{Evaluator, IncomingEvent},
    lexer::Lexer,
    parser::Parser,
};
use std::{collections::BTreeMap, time::Instant};

fn report(name: &str, mut samples: Vec<f64>) {
    samples.sort_by(f64::total_cmp);
    println!(
        "PROMOTION_BENCH {name} median_us={:.3} p95_us={:.3} samples={}",
        samples[samples.len() / 2],
        samples[(samples.len() * 95).div_ceil(100) - 1],
        samples.len()
    );
}

#[test]
#[ignore = "manual same-worker benchmark"]
fn evaluation_dispatch_and_non_spawning_loop() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .unwrap();
    tokio::task::LocalSet::new().block_on(&rt, async {
        for (name, source, rounds) in [
            ("evaluation", "$n = 1 + 2 * 3\n$s = to_string($n)", 200),
            (
                "hot_loop",
                "$sum = 0\nfor $i = 1 to 100000\n $sum = $sum + $i * 2 - 1\nend",
                1,
            ),
        ] {
            let stmts = Parser::new(Lexer::new(source).tokenize().unwrap(), source)
                .parse_program()
                .unwrap();
            let mut eval = Evaluator::new();
            let mut samples = Vec::new();
            for sample in 0..34 {
                let start = Instant::now();
                for _ in 0..rounds {
                    eval.execute(&stmts).await.unwrap();
                }
                if sample >= 3 {
                    samples.push(start.elapsed().as_secs_f64() * 1e6 / rounds as f64);
                }
            }
            report(name, samples);
        }
        let source = "$state = {n:0}\non tick\n $state.n = $state.n + 1\nend";
        let stmts = Parser::new(Lexer::new(source).tokenize().unwrap(), source)
            .parse_program()
            .unwrap();
        let mut eval = Evaluator::new();
        eval.execute(&stmts).await.unwrap();
        let mut samples = Vec::new();
        for sample in 0..34 {
            let start = Instant::now();
            for _ in 0..200 {
                eval.dispatch_event(IncomingEvent {
                    generation: 0,
                    command: "tick".into(),
                    headers: BTreeMap::new(),
                    body: "{}".into(),
                })
                .await
                .unwrap();
            }
            if sample >= 3 {
                samples.push(start.elapsed().as_secs_f64() * 1e6 / 200.0);
            }
        }
        report("dispatch", samples);
        if let Ok(binary) = std::env::var("PROMOTION_CLI") {
            let mut samples = Vec::new();
            for sample in 0..34 {
                let start = Instant::now();
                assert!(
                    std::process::Command::new(&binary)
                        .args(["-c", "$n = 1 + 2"])
                        .status()
                        .unwrap()
                        .success()
                );
                if sample >= 3 {
                    samples.push(start.elapsed().as_secs_f64() * 1e6);
                }
            }
            report("cli_one_liner", samples);
        }
    });
}
