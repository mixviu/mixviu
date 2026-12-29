// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

async fn measure(a: &Node, reader: &Node, address: &str) -> Result<()> {
    let mut samples = Vec::new();
    // Stay inside the same 60/min limit as a normal client, including
    // the first lookup and Chat/lines in the measured interval.
    for i in 0..1000 {
        // Start a fresh minute in the receiver's node budget halfway through
        // the run. This also keeps every author below 60 lines per minute.
        if i == 500 && a.name != reader.name {
            fs::write(reader.root.join("clock"), "61000")?;
        }
        let writer = format!("writer{}", i % 20);
        let message = start(address, &format!("sample {i}"));
        let begin = Instant::now();
        let sent = a.send(&writer, &message).await?;
        loop {
            let page = reader
                .api(
                    "b",
                    "Chat/lines",
                    json!({"chatId":sent["chatId"],"limit":1}),
                )
                .await?;
            if page["lines"][0]["text"] == message["text"] {
                break;
            }
            anyhow::ensure!(
                begin.elapsed() < Duration::from_secs(5),
                "unreadable {sent}"
            );
            sleep(Duration::from_millis(1)).await;
        }
        samples.push(begin.elapsed().as_micros());
    }
    samples.sort_unstable();
    println!(
        "{} n=1000 p50={}us p95={}us p99={}us",
        address, samples[499], samples[949], samples[989]
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "optimised two-broker timing"]
async fn remote_latency() -> Result<()> {
    let (a, b, _root) = pair().await?;
    measure(&a, &b, B).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "optimised two-broker timing"]
async fn local_latency() -> Result<()> {
    let (a, mut b, _root) = pair().await?;
    a.send("a", &start(B, "first")).await?;
    b.mail.stop();
    b.broker.stop();
    a.send("a", &start(B, "queued")).await?;
    measure(&a, &a, "b@alpha.example.com").await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "two loopback brokers"]
async fn hour_away() -> Result<()> {
    let (mut a, mut b, _root) = pair().await?;
    let first = a.send("a", &start(B, "first")).await?;
    b.mail.stop();
    b.broker.stop();
    for i in 1..=100 {
        fs::write(a.root.join("clock"), (i * 36000).to_string())?;
        let sent = a.send("a", &start(B, &i.to_string())).await?;
        assert_eq!(sent["state"], "waiting");
    }
    let status = a.nodes().await?;
    assert_eq!(status["waiting"], 100);
    assert_eq!(status["reasons"], json!({"away":100}));
    assert!(status["awaySince"].is_number());
    fs::write(b.root.join("clock"), "3600000")?;
    // Hold the link down until beta's first hello has actually failed.
    a.broker.stop();
    b.broker().await?;
    b.start("").await?;
    let until = Instant::now() + Duration::from_secs(10);
    while b.nodes().await?["awaySince"].is_null() {
        anyhow::ensure!(Instant::now() < until, "no hello before link returned");
        sleep(Duration::from_millis(20)).await;
    }
    let begin = Instant::now();
    a.broker().await?;
    loop {
        let lines = b.lines("b", &first["chatId"]).await?;
        if lines.as_array().unwrap().len() > 1 {
            break;
        }
        anyhow::ensure!(begin.elapsed() < Duration::from_secs(5), "return too slow");
        sleep(Duration::from_millis(20)).await;
    }
    println!("first after return {:?}", begin.elapsed());
    assert!(begin.elapsed() < Duration::from_secs(5));
    // Move the receiver's rate window once the first burst has arrived.
    while b
        .lines("b", &first["chatId"])
        .await?
        .as_array()
        .unwrap()
        .len()
        < 61
    {
        anyhow::ensure!(begin.elapsed() < Duration::from_secs(15), "burst stalled");
        sleep(Duration::from_millis(30)).await;
    }
    fs::write(b.root.join("clock"), "3661000")?;
    a.drained().await?;
    let lines = b.lines("b", &first["chatId"]).await?;
    assert_eq!(lines.as_array().unwrap().len(), 101);
    for i in 1..=100 {
        assert_eq!(lines[i]["text"], i.to_string());
    }
    Ok(())
}
