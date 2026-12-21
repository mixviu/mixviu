// SPDX-License-Identifier: MIT OR Apache-2.0
use super::*;
use bus::native_client::VerifiedConnection;
use std::collections::BTreeMap;
use std::time::Instant;

const TARGET: &str = "labsvc.beta.bus";
const CALL_LIMIT: Duration = Duration::from_secs(3);
const SAMPLES: usize = 256;

fn lab_file(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("lab/bus-2c")
        .join(file)
}

#[test]
#[ignore = "spawned as the Mix CLI by the lab process fixture"]
fn mix_child() {
    let args: Vec<String> =
        serde_json::from_str(&std::env::var("BUS_2C_MIX_ARGV").unwrap()).unwrap();
    let code = mix_shell::main_with_args(args.into_iter().map(Into::into).collect());
    assert_eq!(code, std::process::ExitCode::SUCCESS);
}

fn mix(root: &Path, account: &str, args: &[&str]) -> Command {
    let mut argv = vec!["mix"];
    argv.extend_from_slice(args);
    let mut command = fixture_command(std::env::current_exe().unwrap(), root);
    command
        .args(["--exact", "bus_2c::mix_child", "--ignored", "--nocapture"])
        .env("BUS_2C_MIX_ARGV", json!(argv).to_string())
        .env("MIX_BROKER_ACCOUNT", account);
    command
}

fn mix_output(mut command: Command) -> Value {
    let output = command.output().unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        output.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout
        .lines()
        .find_map(|line| serde_json::from_str(line).ok())
        .unwrap_or_else(|| {
            panic!(
                "Mix result missing: {stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            )
        })
}

fn operator(root: &Path, account: &str, operation: &str, args: &str) -> Value {
    mix_output(mix(
        root,
        account,
        &[lab_file("operator.mix").to_str().unwrap(), operation, args],
    ))
}

fn grant(
    root: &Path,
    operator_account: &str,
    caller: &str,
    command: &str,
    agent: &str,
    ids: Value,
    seconds: u64,
) -> String {
    operator(
        root,
        operator_account,
        "grant",
        &json!({
            "node":"alpha", "account":caller, "agent":agent, "service":"labsvc",
            "commands":[command], "transport":"ws-d2", "ids":ids, "seconds":seconds,
        })
        .to_string(),
    )["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn raw(
    client: &NodedClient,
    target: &str,
    command: &str,
    headers: BTreeMap<String, String>,
    body: Value,
) -> (u8, Value) {
    let (rc, body, _) = client
        .call_with_headers_raw_within(target, command, &headers, &body.to_string(), CALL_LIMIT)
        .await
        .unwrap_or_else(|error| panic!("{command}: {error}"));
    let value = serde_json::from_str(&body)
        .unwrap_or_else(|_| panic!("{command} returned rc {rc}: {body}"));
    (rc, value)
}

async fn lab_call(client: &NodedClient, command: &str, body: Value) -> (u8, Value) {
    raw(client, TARGET, command, BTreeMap::new(), body).await
}

fn expect_refusal(reply: &(u8, Value), kind: &str, command: &str) {
    assert_eq!(reply.0, 10, "{reply:?}");
    assert_eq!(reply.1["error"], "remote_not_allowed", "{reply:?}");
    assert_eq!(reply.1["kind"], kind);
    let hint = reply.1["hint"]["command"].as_str().unwrap();
    assert!(
        hint.contains("operator.mix grant") && hint.contains(command),
        "{hint}"
    );
}

fn collect(frames: &mut Vec<Value>, step: &str, reply: (u8, Value)) {
    frames.push(json!({"step": step, "rc": reply.0, "body": reply.1}));
    eprintln!("BUS_2C_PASS {step}");
}

fn history(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

async fn history_ready(path: &Path, check: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        let rows = history(path);
        if check(&rows) {
            return rows;
        }
        assert!(
            Instant::now() < deadline,
            "missing history evidence at {} ({} rows)",
            path.display(),
            rows.len()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn start_citizen(
    fixture: &mut Fixture,
    root: &Path,
    local: &NodedClient,
    account: &str,
) -> usize {
    let log = fs::File::create(root.join("labsvc.log")).unwrap();
    let child = mix(
        root,
        account,
        &[
            "--serve",
            lab_file("labsvc.mix").to_str().unwrap(),
            "--name",
            "labsvc",
            "--no-prelude",
        ],
    )
    .env("MIX_BUS_LAB_REMOTE_PRINCIPAL", "1")
    .stdout(Stdio::from(log.try_clone().unwrap()))
    .stderr(Stdio::from(log))
    .spawn()
    .unwrap();
    let index = fixture.children.len();
    fixture.children.push(child);
    let deadline = Instant::now() + CALL_LIMIT;
    loop {
        assert!(
            fixture.children[index].try_wait().unwrap().is_none(),
            "labsvc exited: {}",
            fs::read_to_string(root.join("labsvc.log")).unwrap()
        );
        let services = local.call("noded", "noded.list", json!({})).await.unwrap();
        if services
            .as_array()
            .unwrap()
            .iter()
            .any(|svc| svc["name"] == "labsvc")
        {
            let (rc, reply) = raw(
                local,
                "labsvc",
                "labsvc.install",
                BTreeMap::new(),
                json!({}),
            )
            .await;
            assert_eq!(rc, 0, "{reply}");
            assert_eq!(reply["rc"], 0, "{reply}");
            return index;
        }
        assert!(Instant::now() < deadline, "labsvc did not register");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn account_name() -> String {
    // One lookup, before starting any Mix child. The broker independently
    // resolves the client's kernel UID on its Unix connection.
    let uid = unsafe { libc::geteuid() };
    let mut buffer = [0u8; 16_384];
    let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut result = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            entry.as_mut_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    assert_eq!(rc, 0);
    assert!(!result.is_null());
    unsafe { std::ffi::CStr::from_ptr((*result).pw_name) }
        .to_str()
        .unwrap()
        .to_owned()
}

async fn legacy_refuses(caller: &NodedClient, legacy: VerifiedConnection) {
    let (rc, _, _) = legacy
        .client()
        .call_with_headers_raw(
            "noded",
            "noded.commands.set",
            &BTreeMap::new(),
            r#"[{"name":"legacy.read","kind":"query"}]"#,
        )
        .await
        .unwrap();
    assert_eq!(rc, 0);
    let headers = BTreeMap::new();
    let (reply, received) = tokio::join!(
        caller.call_with_headers_raw_within(
            "legacy-reader.beta.bus",
            "legacy.read",
            &headers,
            "{}",
            Duration::from_millis(700),
        ),
        tokio::time::timeout(Duration::from_millis(500), legacy.recv_shared()),
    );
    assert!(
        matches!(received, Ok(None)),
        "v1 reader must close without yielding a delivery"
    );
    assert!(
        !matches!(reply, Ok((0, _, _))),
        "v1 reader must not answer successfully"
    );
}

async fn measure(caller: &NodedClient, path: &Path, mode: &str) -> (u128, u128, usize) {
    for _ in 0..8 {
        assert_eq!(lab_call(caller, "labsvc.poke", json!({})).await.0, 0);
    }
    // Use a per-call frame grouping at A from the existing MeshOut request
    // and MeshIn response observations. The warm-up calls are outside timing.
    let before = history_ready(path, |rows| {
        rows.iter().any(|row| row["direction"] == "mesh_in")
    })
    .await;
    let after_seq = before
        .last()
        .and_then(|row| row["seq"].as_u64())
        .unwrap_or(0);
    let mut micros = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let started = Instant::now();
        assert_eq!(lab_call(caller, "labsvc.poke", json!({})).await.0, 0);
        micros.push(started.elapsed().as_micros());
    }
    let rows = history_ready(path, |rows| {
        rows.iter()
            .filter(|row| {
                row["seq"].as_u64().is_some_and(|seq| seq > after_seq)
                    && row["direction"] == "mesh_in"
            })
            .count()
            >= SAMPLES
    })
    .await;
    let mut per_call = BTreeMap::<String, (usize, usize)>::new();
    for row in rows
        .iter()
        .filter(|row| row["seq"].as_u64().is_some_and(|seq| seq > after_seq))
    {
        if let Some(id) = row["correlation_id"].as_str() {
            match (row["direction"].as_str(), row["message_type"].as_str()) {
                (Some("mesh_out"), Some("request")) => {
                    per_call.entry(id.into()).or_default().0 += 1
                }
                (Some("mesh_in"), Some("response")) => {
                    per_call.entry(id.into()).or_default().1 += 1
                }
                _ => {}
            }
        }
    }
    let complete = per_call.values().filter(|pair| **pair == (1, 1)).count();
    assert!(
        complete >= SAMPLES,
        "{mode}: only {complete} complete frame pairs"
    );
    assert!(
        per_call
            .values()
            .all(|(sent, received)| *sent <= 1 && *received <= 1)
    );
    micros.sort_unstable();
    let p50 = micros[(SAMPLES * 50).div_ceil(100) - 1];
    let p99 = micros[(SAMPLES * 99).div_ceil(100) - 1];
    eprintln!("BUS_2C_LATENCY {mode} p50_us={p50} p99_us={p99} frames_per_call=2 n={SAMPLES}");
    (p50, p99, 2)
}

async fn restart_b(
    fixture: &mut Fixture,
    roots: &[PathBuf],
    urls: &[String],
    citizen: usize,
    mode: &str,
) -> VerifiedConnection {
    for index in [citizen, 1] {
        if fixture.children[index].try_wait().unwrap().is_none() {
            fixture.children[index].kill().unwrap();
        }
        fixture.children[index].wait().unwrap();
    }
    let config_path = roots[1].join("etc/node.conf.mix");
    let mut config: Value = serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
    config["noded"]["remote_policy"] = json!(mode);
    write(&config_path, &config);
    fixture.children[1] = start_broker(&roots[1], Some(mode));
    connect(
        &roots[1],
        "local-checker",
        &urls[1],
        &mut fixture.children[1],
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_query_free_intent_needs_allow() {
    tokio::time::timeout(Duration::from_secs(45), run_remote_policy())
        .await
        .expect("Bus 2c lab deadline");
}

async fn run_remote_policy() {
    let (mut fixture, roots, urls) = mesh_fixture(1, 1, "enforce", "enforce", true);
    let account = account_name();
    let a = connect(&roots[0], "caller-one", &urls[0], &mut fixture.children[0]).await;
    let agent = connect(
        &roots[0],
        "mcp-s-lab-agent-1",
        &urls[0],
        &mut fixture.children[0],
    )
    .await;
    let b = connect(
        &roots[1],
        "local-checker",
        &urls[1],
        &mut fixture.children[1],
    )
    .await;
    let a_history = roots[0].join("history/alpha/bus.jsonl");
    let b_history = roots[1].join("history/beta/bus.jsonl");
    for path in [&a_history, &b_history] {
        history_ready(path, |rows| !rows.is_empty()).await;
    }
    let citizen = start_citizen(&mut fixture, &roots[1], b.client(), &account).await;
    let mut frames = Vec::new();
    let query = lab_call(a.client(), "labsvc.peek", json!({})).await;
    assert_eq!(query.0, 0, "{query:?}");
    assert_eq!(query.1["principal"]["version"], 2);
    assert_eq!(query.1["principal"]["assurance"], "peer-admitted");
    assert_eq!(query.1["principal"]["node"], "alpha");
    assert_eq!(query.1["principal"]["account"]["name"], account);
    assert_eq!(query.1["principal"]["account"]["uid"], unsafe {
        libc::geteuid()
    });
    assert_eq!(query.1["principal"]["service"], "caller-one");
    assert_eq!(query.1["principal"]["kind"], "query");
    assert!(query.1["principal"]["agent"].is_null());
    assert!(query.1["principal"].get("unix_uid").is_none());
    assert_eq!(query.1["deliveries"], 1);
    collect(&mut frames, "free query", query);
    for (command, kind) in [
        ("labsvc.poke", "intent"),
        ("labsvc.diary", "private"),
        ("labsvc.mystery", "intent"),
        ("labsvc.execute", "intent"),
    ] {
        let refusal = lab_call(a.client(), command, json!({"id":"a"})).await;
        expect_refusal(&refusal, kind, command);
        collect(&mut frames, command, refusal);
    }
    let count = b
        .client()
        .call("labsvc", "labsvc.counter", json!({}))
        .await
        .unwrap();
    assert_eq!(
        count["deliveries"], 1,
        "refused deliveries must not reach the citizen"
    );
    let wrong = if account == "u2" { "u1" } else { "u2" };
    let wrong_grant = grant(
        &roots[1],
        &account,
        wrong,
        "labsvc.poke",
        "deny",
        Value::Null,
        60,
    );
    let wrong_reply = lab_call(a.client(), "labsvc.poke", json!({})).await;
    expect_refusal(&wrong_reply, "intent", "labsvc.poke");
    collect(&mut frames, "non-matching account", wrong_reply);
    assert_eq!(
        operator(&roots[1], &account, "revoke", &wrong_grant)["id"],
        wrong_grant
    );

    let allow = grant(
        &roots[1],
        &account,
        &account,
        "labsvc.poke",
        "deny",
        Value::Null,
        60,
    );
    let poke = lab_call(a.client(), "labsvc.poke", json!({})).await;
    assert_eq!(poke.0, 0);
    assert_eq!(poke.1["principal"]["allow"], allow);
    collect(&mut frames, "60 s grant", poke);
    let refused_agent = lab_call(agent.client(), "labsvc.poke", json!({})).await;
    expect_refusal(&refused_agent, "intent", "labsvc.poke");
    collect(&mut frames, "unbound agent refused", refused_agent);
    let agent_allow = grant(
        &roots[1],
        &account,
        &account,
        "labsvc.poke",
        "allow",
        Value::Null,
        60,
    );
    let accepted_agent = lab_call(agent.client(), "labsvc.poke", json!({})).await;
    assert_eq!(accepted_agent.0, 0);
    assert_eq!(
        accepted_agent.1["principal"]["agent"],
        json!({"id":"lab-agent","issuer":null,"bound":false})
    );
    assert_eq!(accepted_agent.1["principal"]["allow"], agent_allow);
    collect(&mut frames, "unbound agent allowed", accepted_agent);

    let selected = grant(
        &roots[1],
        &account,
        &account,
        "labsvc.execute",
        "deny",
        json!(["a"]),
        60,
    );
    let allowed_id = lab_call(a.client(), "labsvc.execute", json!({"id":"a"})).await;
    assert_eq!(allowed_id.0, 0);
    assert_eq!(allowed_id.1["principal"]["allow"], selected);
    collect(&mut frames, "selector a allowed", allowed_id);
    for body in [json!({"id":"b"}), json!({"id":12})] {
        let denied = lab_call(a.client(), "labsvc.execute", body).await;
        expect_refusal(&denied, "intent", "labsvc.execute");
        collect(&mut frames, "selector refused", denied);
    }
    for id in [&allow, &agent_allow, &selected] {
        assert_eq!(operator(&roots[1], &account, "revoke", id)["id"], *id);
    }
    let revoked = lab_call(a.client(), "labsvc.poke", json!({})).await;
    expect_refusal(&revoked, "intent", "labsvc.poke");
    collect(&mut frames, "revoked", revoked);
    let expires = grant(
        &roots[1],
        &account,
        &account,
        "labsvc.poke",
        "deny",
        Value::Null,
        1,
    );
    let live = lab_call(a.client(), "labsvc.poke", json!({})).await;
    assert_eq!(live.1["principal"]["allow"], expires);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let expired = lab_call(a.client(), "labsvc.poke", json!({})).await;
    expect_refusal(&expired, "intent", "labsvc.poke");
    collect(&mut frames, "expired", expired);
    assert_eq!(operator(&roots[1], &account, "list", ""), json!([]));

    let stamped = raw(
        a.client(),
        TARGET,
        "labsvc.peek",
        BTreeMap::from([
            (
                "Broker_Principal".into(),
                json!({"version":2,"account":{"name":"fixture-marker","uid":0}}).to_string(),
            ),
            (
                "Broker_Account".into(),
                json!({"account":{"name":"fixture-marker","uid":0}}).to_string(),
            ),
        ]),
        json!({}),
    )
    .await;
    assert_eq!(stamped.0, 0);
    assert_eq!(stamped.1["principal"]["account"]["name"], account);
    assert!(!stamped.1.to_string().contains("fixture-marker"));
    collect(&mut frames, "client identity claims replaced", stamped);

    let legacy = connect(
        &roots[1],
        "legacy-reader",
        &urls[1],
        &mut fixture.children[1],
    )
    .await;
    legacy_refuses(a.client(), legacy).await;
    eprintln!("BUS_2C_PASS v1 reader closed");
    grant(
        &roots[1],
        &account,
        &account,
        "labsvc.poke",
        "deny",
        Value::Null,
        60,
    );
    let enforce = measure(a.client(), &a_history, "enforce").await;

    let b = restart_b(&mut fixture, &roots, &urls, citizen, "observe").await;
    let observed_history = roots[1].join("observe/beta/bus.jsonl");
    history_ready(&observed_history, |rows| !rows.is_empty()).await;
    let citizen = start_citizen(&mut fixture, &roots[1], b.client(), &account).await;
    let observe_call = lab_call(a.client(), "labsvc.poke", json!({})).await;
    assert_eq!(observe_call.0, 0, "{observe_call:?}");
    assert!(observe_call.1["principal"].is_null());
    assert_eq!(observe_call.1["deliveries"], 1);
    collect(&mut frames, "observe delivers anonymously", observe_call);
    history_ready(&observed_history, |rows| {
        rows.iter()
            .any(|row| row["caller"]["decision"] == "would-refuse")
    })
    .await;

    let capture = fixture.root.join("frames.json");
    write(&capture, &frames);
    let oracle = fixture.root.join("oracle.json");
    let summary = mix_output(mix(
        &roots[1],
        &account,
        &[
            lab_file("oracle.mix").to_str().unwrap(),
            capture.to_str().unwrap(),
            a_history.to_str().unwrap(),
            b_history.to_str().unwrap(),
            observed_history.to_str().unwrap(),
            oracle.to_str().unwrap(),
        ],
    ));
    let recorded: Value = serde_json::from_slice(&fs::read(oracle).unwrap()).unwrap();
    for node in ["A", "B"] {
        let rows = recorded[node].as_array().unwrap();
        for (decision, id) in [
            ("free", None),
            ("refused", None),
            ("allowed", Some(allow.as_str())),
        ] {
            assert!(
                rows.iter().any(|row| row["privacy"] == "operator"
                    && row["caller"]["node"] == "alpha"
                    && row["caller"]["account"] == format!("{account}@alpha")
                    && row["caller"]["decision"] == decision
                    && row["caller"]["allow"].as_str() == id),
                "{node} lacks {decision}"
            );
        }
        assert!(rows.iter().any(|row| {
            row["caller"]["allow"] == agent_allow
                && row["caller"]["agent"].as_str().is_some_and(|value| {
                    value.starts_with("agent-")
                        && value.trim_start_matches("agent-").parse::<u64>().is_ok()
                })
        }));
        assert!(!recorded[node].to_string().contains("lab-agent"));
    }
    assert!(
        recorded["B_observe"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["caller"]["decision"] == "would-refuse"
                && row["caller"]["assurance"].is_null())
    );
    eprintln!("BUS_2C_PASS caller history {}", summary["counts"]);
    eprintln!("BUS_2C_FIXTURE {}", summary["fixture"]);

    let b = restart_b(&mut fixture, &roots, &urls, citizen, "off").await;
    start_citizen(&mut fixture, &roots[1], b.client(), &account).await;
    let off = measure(a.client(), &a_history, "off").await;
    assert_eq!(enforce.2, off.2);
}
