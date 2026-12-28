// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Process tests for the service evaluator, with workers linked only here.
use ::bus::native_client::{NodedClient, UnixConnectOutcome, VerifiedConnection};
use mix::{
    error::MixError,
    evaluator::{Evaluator, sync_ext},
    value::Value,
};
use serde_json::{Value as Json, json};
use std::{
    io::Error,
    path::PathBuf,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const SERVICE: &str = "worker-proof";
const CALL_LIMIT: Duration = Duration::from_secs(2);
const START_LIMIT: Duration = Duration::from_secs(15);

pub(super) fn register(eval: &mut Evaluator) {
    let registrar = eval.worker_registrar().expect("service profile");
    eval.register(
        "proof_worker",
        sync_ext(move |args| {
            let [Value::String(mode)] = args.as_slice() else {
                return Err(MixError::structured("PROOF_ARGS", "expected worker mode"));
            };
            let worker = registrar.register()?;
            let id = worker.id();
            let mode = mode.clone();
            let burst = mode == "flood";
            let thread = thread::spawn(move || {
                if mode == "flood" {
                    for tick in 0..4096 {
                        assert!(worker.progress(json!({"mode": mode, "tick": tick})));
                    }
                    assert!(worker.finish(json!({"mode": mode})));
                    return;
                }
                assert!(worker.progress(json!({"mode": mode, "tick": 0})));
                if mode == "early" {
                    assert!(worker.finish(json!({"mode": mode})));
                    return;
                }
                while !worker.is_cancelled() {
                    thread::sleep(Duration::from_millis(5));
                }
                if mode == "ignore" {
                    thread::sleep(Duration::from_secs(6));
                    let accepted = worker.finish(json!({"mode": mode}));
                    std::fs::write("late", accepted.to_string()).unwrap();
                } else if mode == "stall" {
                    std::fs::write("cancelling", "stall").unwrap();
                    thread::sleep(Duration::from_secs(60));
                } else {
                    thread::sleep(Duration::from_millis(100));
                    assert!(worker.finish(json!({"mode": mode})));
                }
            });
            if burst {
                // The pump sees a full slot and a waiting terminal together.
                thread.join().unwrap();
            }
            Ok(Value::String(id))
        }),
    );
}

const SOURCE: &str = r#"
$generation = "boot"
on proof.start
  reply(0, json_encode({worker: proof_worker($event.args.mode)}))
end
on proof.ping
  append_file("pings", $generation .. chr(10))
  reply(0, json_encode({generation: $generation}))
end
on proof.inflight async
  append_file("trace", "inflight" .. chr(10))
  while not is_file("release-inflight")
    sleep(0.02)
  end
  reply(0, json_encode({generation: $generation}))
end
on worker.progress
  append_file("progress", $generation .. ":" .. $event.args.data.mode .. ":" .. $event.args.data.tick .. chr(10))
end
on worker.terminal async
  if $event.args.data.mode == "fence" or $event.args.data.mode == "early" then
    append_file("terminal-sleep", $generation .. chr(10))
    while not is_file("release-terminal")
      sleep(0.02)
    end
  else
    sleep(0.02)
  end
  append_file("terminal", $generation .. ":" .. $event.args.data.mode .. chr(10))
end
on lifecycle.commit
  $generation = "reloaded"
  append_file("trace", "committed" .. chr(10))
end
"#;

#[test]
fn citizen() {
    if std::env::var_os("WORKER_PROOF_CHILD").is_some() {
        std::process::exit(super::run_serve("service.mix", SERVICE, true));
    }
}

struct Fixture {
    child: Child,
    dir: tempfile::TempDir,
    connection: VerifiedConnection,
    _broker: test_broker::Broker,
}

impl Fixture {
    async fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let broker = test_broker::Broker::start();
        let config = dir.path().join("node.conf.mix");
        std::fs::write(
            &config,
            format!("noded: {{ unix_socket: {:?} }}\n", broker.endpoint),
        )
        .unwrap();
        let UnixConnectOutcome::VerifiedUnix(connection) =
            NodedClient::connect_unix("", &broker.url, &broker.options(), None)
                .await
                .unwrap()
        else {
            panic!("the test requires a verified local Bus");
        };
        std::fs::write(dir.path().join("service.mix"), SOURCE).unwrap();
        let stderr = std::fs::File::create(dir.path().join("stderr")).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "serve_workers_test::citizen", "--nocapture"])
            .current_dir(dir.path())
            .env("WORKER_PROOF_CHILD", "1")
            .env("MIX_NODE_CONFIG", config)
            .env("MIX_ETC", dir.path())
            .env("MIX_STATS", "off")
            .env_remove("MIX_SESSION_FD")
            .env_remove("MIX_NODED_URL")
            .env_remove("MIX_BUS_SOCKET")
            .env_remove("MIX_SIGTERM_BACKSTOP_SECS")
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr))
            .spawn()
            .unwrap();
        let fixture = Self {
            child,
            dir,
            connection,
            _broker: broker,
        };
        let deadline = Instant::now() + START_LIMIT;
        loop {
            if fixture.call("proof.ping", json!({})).await.is_ok() {
                return fixture;
            }
            assert!(Instant::now() < deadline, "{}", fixture.read("stderr"));
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn call(&self, command: &str, args: Json) -> Result<Json, String> {
        tokio::time::timeout(
            CALL_LIMIT,
            self.connection.client().call(SERVICE, command, args),
        )
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
    }

    async fn worker(&self, mode: &str) {
        self.call("proof.start", json!({"mode": mode}))
            .await
            .unwrap();
        self.until("progress", &format!(":{mode}:")).await;
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }

    fn read(&self, file: &str) -> String {
        std::fs::read_to_string(self.path(file)).unwrap_or_default()
    }

    async fn until(&self, file: &str, marker: &str) {
        let deadline = Instant::now() + START_LIMIT;
        loop {
            let data = self.read(file);
            if data.contains(marker) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{file} missing {marker:?}: {data:?}\n{}",
                self.read("stderr")
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn signal(&self, signal: libc::c_int) -> Instant {
        let start = Instant::now();
        assert_eq!(
            unsafe { libc::kill(self.child.id() as libc::pid_t, signal) },
            0,
            "{}",
            Error::last_os_error()
        );
        start
    }

    async fn exited(&mut self, start: Instant, limit: Duration) -> Duration {
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                assert!(status.success(), "{status}\n{}", self.read("stderr"));
                return start.elapsed();
            }
            assert!(start.elapsed() < limit, "{}", self.read("stderr"));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn bus_answers_while_worker_runs() {
    let mut fixture = Fixture::start().await;
    fixture.worker("transfer").await;
    let start = Instant::now();
    assert!(fixture.call("proof.ping", json!({})).await.is_ok());
    println!("concurrent Bus call: {:?}", start.elapsed());
    assert!(fixture.read("terminal").is_empty());
    let stop = fixture.signal(libc::SIGTERM);
    fixture.exited(stop, CALL_LIMIT).await;
}

#[tokio::test]
async fn signals_deliver_both_terminal_records_before_exit() {
    for signal in [libc::SIGTERM, libc::SIGQUIT] {
        let mut fixture = Fixture::start().await;
        fixture.worker("transfer").await;
        fixture.worker("publication").await;
        let stop = fixture.signal(signal);
        let elapsed = fixture.exited(stop, CALL_LIMIT).await;
        let records = fixture.read("terminal");
        assert!(
            records.contains("boot:transfer\n") && records.contains("boot:publication\n"),
            "{records:?}"
        );
        assert_eq!(records.lines().count(), 2);
        println!("signal {signal}, two workers: {elapsed:?}");
    }
}

#[tokio::test]
async fn uncooperative_worker_cannot_extend_stop() {
    let mut fixture = Fixture::start().await;
    fixture.worker("stall").await;
    let before = fixture.read("pings");
    let stop = fixture.signal(libc::SIGTERM);
    fixture.until("cancelling", "stall").await;
    assert!(fixture.call("proof.ping", json!({})).await.is_err());
    assert_eq!(fixture.read("pings"), before);
    let elapsed = fixture.exited(stop, Duration::from_secs(7)).await;
    assert!(elapsed >= Duration::from_secs(5), "{elapsed:?}");
    assert!(fixture.read("terminal").is_empty());
    println!("uncooperative worker stop: {elapsed:?}");
}

#[tokio::test]
async fn reload_drains_old_generation_and_fences_late_records() {
    let mut fixture = Fixture::start().await;
    fixture.worker("transfer").await;
    fixture.worker("ignore").await;
    // The sleep is a Bus dispatch point during ordinary script execution.
    // Exercise the admission fence while the candidate is still preparing.
    let candidate = format!(
        r#"
{SOURCE}
try
  proof_worker("candidate")
  raise("PROOF_FAILURE", "candidate was allowed to start a worker")
catch $message, $error
  if $error.code != "WORKER_RELOAD_CANDIDATE" then raise("PROOF_FAILURE", $message) end
end
append_file("trace", "preparing" .. chr(10))
sleep(0.5)
"#
    );
    std::fs::write(fixture.path("service.mix"), candidate).unwrap();
    let start = Instant::now();
    fixture.call("RELOAD", json!({})).await.unwrap();
    fixture.until("trace", "preparing").await;
    let before = fixture.read("pings");
    assert!(fixture.call("proof.ping", json!({})).await.is_err());
    assert_eq!(fixture.read("pings"), before);
    fixture.until("terminal", "boot:transfer").await;
    fixture.until("trace", "committed").await;
    println!(
        "reload with one worker exceeding the drain deadline: {:?}",
        start.elapsed()
    );
    fixture.worker("publication").await;
    fixture.until("progress", "reloaded:publication").await;
    fixture.until("late", "false").await;
    assert_eq!(fixture.read("terminal"), "boot:transfer\n");
    let stop = fixture.signal(libc::SIGTERM);
    fixture.exited(stop, CALL_LIMIT).await;
    assert_eq!(
        fixture.read("terminal"),
        "boot:transfer\nreloaded:publication\n"
    );
}

#[tokio::test]
async fn requests_during_terminal_sleep_on_stop_time_out() {
    for signal in [libc::SIGTERM, libc::SIGQUIT] {
        let mut fixture = Fixture::start().await;
        fixture.worker("fence").await;
        let before = fixture.read("pings");
        let stop = fixture.signal(signal);
        fixture.until("terminal-sleep", "boot").await;
        let reply = tokio::time::timeout(
            Duration::from_millis(100),
            fixture
                .connection
                .client()
                .call(SERVICE, "proof.ping", json!({})),
        )
        .await;
        assert!(reply.is_err(), "queued request got a reply: {reply:?}");
        std::fs::write(fixture.path("release-terminal"), "").unwrap();
        fixture.exited(stop, START_LIMIT).await;
        assert_eq!(fixture.read("pings"), before);
        assert_eq!(fixture.read("terminal"), "boot:fence\n");
        let error = fixture.call("proof.ping", json!({})).await.unwrap_err();
        assert!(error.contains("not found"), "{error}");
    }
}

#[tokio::test]
async fn reload_answers_requests_queued_during_prep_and_terminal_sleep() {
    let mut fixture = Fixture::start().await;
    fixture.worker("fence").await;
    let candidate =
        format!("{SOURCE}\nappend_file(\"trace\", \"preparing\" .. chr(10))\nsleep(0.25)\n");
    std::fs::write(fixture.path("service.mix"), candidate).unwrap();
    let before = fixture.read("pings");
    fixture.call("RELOAD", json!({})).await.unwrap();
    fixture.until("trace", "preparing").await;
    let during_terminal = async {
        fixture.until("terminal-sleep", "boot").await;
        let request = fixture.call("proof.ping", json!({}));
        tokio::pin!(request);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), &mut request)
                .await
                .is_err()
        );
        std::fs::write(fixture.path("release-terminal"), "").unwrap();
        request.await
    };
    let (preparing, draining) =
        tokio::join!(fixture.call("proof.ping", json!({})), during_terminal,);
    for reply in [preparing, draining] {
        assert_eq!(reply.unwrap(), json!({"generation": "reloaded"}));
    }
    assert_eq!(fixture.read("pings"), before + "reloaded\nreloaded\n");
    assert_eq!(fixture.read("terminal"), "boot:fence\n");
    let stop = fixture.signal(libc::SIGTERM);
    fixture.exited(stop, CALL_LIMIT).await;
}

#[tokio::test]
async fn sleeping_old_handler_replies_but_takes_no_request_during_preparation() {
    let mut fixture = Fixture::start().await;
    let candidate = format!(
        "{SOURCE}\nappend_file(\"trace\", \"preparing\" .. chr(10))\nwhile not is_file(\"release-candidate\")\n  sleep(0.02)\nend\n"
    );
    std::fs::write(fixture.path("service.mix"), candidate).unwrap();
    let reload = async {
        fixture.until("trace", "inflight").await;
        fixture.call("RELOAD", json!({})).await.unwrap();
        fixture.until("trace", "preparing").await;
        let before = fixture.read("pings");
        let request = fixture.call("proof.ping", json!({}));
        tokio::pin!(request);
        // The old handler sleeps several times while this request waits.
        // Its sleeps are plain timers and leave the request in the queue.
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut request)
                .await
                .is_err()
        );
        assert_eq!(fixture.read("pings"), before);
        std::fs::write(fixture.path("release-inflight"), "").unwrap();
        assert_eq!(request.await.unwrap(), json!({"generation": "reloaded"}));
        assert_eq!(fixture.read("pings"), before + "reloaded\n");
    };
    let inflight = async {
        let reply = fixture.call("proof.inflight", json!({})).await.unwrap();
        assert_eq!(reply, json!({"generation": "boot"}));
        assert!(!fixture.read("trace").contains("committed"));
        std::fs::write(fixture.path("release-candidate"), "").unwrap();
    };
    tokio::join!(inflight, reload);
    fixture.until("trace", "committed").await;
    let stop = fixture.signal(libc::SIGTERM);
    fixture.exited(stop, CALL_LIMIT).await;
}

#[tokio::test]
async fn sleeping_terminal_handler_takes_no_request_during_preparation() {
    let mut fixture = Fixture::start().await;
    fixture.worker("early").await;
    fixture.until("terminal-sleep", "boot").await;
    let candidate = format!(
        "{SOURCE}\nappend_file(\"trace\", \"preparing\" .. chr(10))\nwhile not is_file(\"release-candidate\")\n  sleep(0.02)\nend\n"
    );
    std::fs::write(fixture.path("service.mix"), candidate).unwrap();
    let before = fixture.read("pings");
    fixture.call("RELOAD", json!({})).await.unwrap();
    fixture.until("trace", "preparing").await;
    {
        let request = fixture.call("proof.ping", json!({}));
        tokio::pin!(request);
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut request)
                .await
                .is_err()
        );
        assert_eq!(fixture.read("pings"), before);
        assert_eq!(fixture.read("terminal"), "");
        std::fs::write(fixture.path("release-terminal"), "").unwrap();
        std::fs::write(fixture.path("release-candidate"), "").unwrap();
        assert_eq!(request.await.unwrap(), json!({"generation": "reloaded"}));
    }
    assert_eq!(fixture.read("pings"), before + "reloaded\n");
    assert_eq!(fixture.read("terminal"), "boot:early\n");
    let stop = fixture.signal(libc::SIGTERM);
    fixture.exited(stop, CALL_LIMIT).await;
}

#[tokio::test]
async fn full_progress_slot_preserves_terminal_and_pump() {
    let mut fixture = Fixture::start().await;
    fixture.worker("flood").await;
    fixture.until("terminal", "boot:flood").await;
    assert_eq!(fixture.read("progress"), "boot:flood:4095\n");
    assert_eq!(fixture.read("terminal"), "boot:flood\n");
    assert!(fixture.call("proof.ping", json!({})).await.is_ok());
    let stop = fixture.signal(libc::SIGTERM);
    fixture.exited(stop, CALL_LIMIT).await;
}

#[tokio::test]
async fn no_workers_stop_immediately() {
    let mut fixture = Fixture::start().await;
    let stop = fixture.signal(libc::SIGTERM);
    let elapsed = fixture.exited(stop, Duration::from_secs(1)).await;
    println!("no worker stop: {elapsed:?}");
}
