use super::*;

async fn request(c: &VerifiedConnection, verb: &str, body: Value) -> Value {
    tokio::time::timeout(Duration::from_secs(3), call(c, verb, body))
        .await.unwrap().unwrap()
}

async fn until(c: &VerifiedConnection, id: usize, predicate: impl Fn(&Value) -> bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(35);
    loop {
        let snapshot = request(c, "rel.state", json!({})).await;
        let row = &snapshot[id.to_string()];
        if predicate(row) {
            return row.clone();
        }
        assert!(Instant::now() < deadline, "worker {id} did not reach expected state: {row}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn remoted_host_probe() {
    let shell = Path::new(env!("CARGO_BIN_EXE_mix"));
    let absence = Command::new(shell).args(["--no-prelude", "-c", "print(lab_worker(\"start\"))"])
        .output().unwrap();
    let diagnostic = String::from_utf8_lossy(&absence.stderr);
    assert!(!absence.status.success() && diagnostic.contains("lab_worker"), "{diagnostic}");
    println!("shell_absent={diagnostic}");

    let dir = Dir::new("remoted-host");
    let mut broker = Broker::start();
    let script = dir.write("service.mix", include_str!("service.mix"));
    let config = dir.write("node.conf.mix", &node_conf_text(&broker));
    let mut citizen = Citizen::spawn_as(&shell.with_file_name("mixd"), "serve", &dir, &config, &script);
    let c = connect(&broker).await;
    wait_service(&c, &dir, HARD).await;

    let start = Instant::now();
    assert_eq!(request(&c, "lab.start", json!({})).await["id"].as_u64(), Some(0));
    println!("start_ms={:.3}", start.elapsed().as_secs_f64() * 1000.0);
    until(&c, 0, |row| row["tick"].as_u64().is_some_and(|t| t > 0)).await;
    let ping = Instant::now();
    let state = request(&c, "rel.state", json!({})).await;
    let latency = ping.elapsed().as_secs_f64() * 1000.0;
    assert!(state["0"]["terminal"].is_null() && state["0"]["tick"].as_u64().unwrap() > 0);
    println!("concurrent_bus_ms={latency:.3} state={}", state["0"]);

    let done = until(&c, 0, |row| row["terminal"]["outcome"] == "done").await;
    assert_eq!(done["seen"], 120);
    assert_eq!(done["tick"], 120);
    println!("normal={done}");

    for (id, action, terminal) in [(1, "cancel", "cancelled"), (2, "crash", "died")] {
        assert_eq!(request(&c, "lab.start", json!({})).await["id"].as_u64(), Some(id as u64));
        until(&c, id, |row| row["seen"].as_u64().is_some_and(|n| n > 0)).await;
        let start = Instant::now();
        let reply = request(&c, "lab.control", json!({"action": action, "id": id})).await;
        assert_eq!(reply["sent"], true);
        let row = until(&c, id, |row| row["terminal"]["outcome"] == terminal).await;
        println!("{action}_observed_ms={:.3} row={row}", start.elapsed().as_secs_f64() * 1000.0);
    }

    assert_eq!(request(&c, "lab.start", json!({})).await["id"].as_u64(), Some(3));
    until(&c, 3, |row| row["tick"].as_u64().is_some_and(|t| t > 0)).await;
    let stop = Instant::now();
    citizen.sigterm();
    let status = citizen.wait_exit(HARD);
    let receipt = dir.read("state");
    assert!(receipt.starts_with("3 stopped after "), "{receipt}");
    println!("service_stop_ms={:.3} status={status} worker={}", stop.elapsed().as_secs_f64() * 1000.0, receipt.trim());
    assert_eq!(status.code(), Some(0), "{}", dir.read("citizen.stderr"));
    broker.stop();
}
