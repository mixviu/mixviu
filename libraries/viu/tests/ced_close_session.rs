// SPDX-License-Identifier: MIT OR Apache-2.0
// Reuse the real Ced runtime/Bus fixture, in an isolated process we can SIGTERM.
include!("ced_bus.rs");

#[test]
fn close_session_child() {
    let Ok(root) = std::env::var("CED_CLOSE_TEST_ROOT") else {
        return;
    };
    let path = PathBuf::from(&root).join("session.json");
    let mut app = App::new();
    app.runtime
        .load(viu::runtime::Program {
            source: format!(
                r#"+$session=require("session.mix")
on test.session
  $state.session_loaded=true;$state.session_path={}
  $state.session_seen=nil
  $state=$session.session_changed($state)
end
on test.restore
  $state.tabs=[]
  $state=$session.restore_session($state,{{path:{},value:json_parse(read_file({}))}})
  reply(0,json_encode($state.queue))
end
"#,
                json!(path), json!(path), json!(path)
            ),
            path: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/ced/test.mix"),
            scene: "ced-close-session".into(),
            citizen: "ced".into(),
        })
        .unwrap();
    app.ready.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(app.runtime.try_completion().unwrap().error.is_none());
    if std::env::var("CED_CLOSE_RESTORE").is_ok() {
        let (rc, jobs) = app.answered("test.restore", json!({}));
        assert_eq!(rc, 0);
        assert!(jobs.as_array().unwrap().iter().all(|j| j["kind"] != "open"));
        return;
    }
    app.answered("test.session", json!({}));
    let mut close = app.command("ced.execute", json!({"id":"file.close","params":{"args":{"force":true}}}));
    let (_, state) = app.answered("ced.specimen", json!({}));
    let job = state["running"].as_object().unwrap().values().find(|j| j["kind"] == "close").unwrap();
    app.answered("viu.job.completed", json!({"tag":{"owner":job},"rc":0,"body":{}}));
    assert_eq!(close.try_recv().expect("close answers after completion").0, 0);
    std::fs::write(PathBuf::from(root).join("answered"), "ready").unwrap();
    // No timer dispatch or orderly runtime teardown before the parent kills us.
    loop {
        std::thread::park();
    }
}

#[test]
fn close_answer_survives_immediate_sigterm_and_relaunch() {
    use std::os::unix::process::ExitStatusExt;
    let root = tempfile::tempdir().unwrap();
    // The old saved session must contain the tab, so failure cannot look like
    // a successful empty first launch.
    std::fs::write(root.path().join("session.json"), r#"{"version":1,"active":0,"tabs":[{"path":"/tmp/contract.rs","caret":0,"first_line":1}],"recent":[]}"#).unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "close_session_child", "--nocapture"])
        .env("CED_CLOSE_TEST_ROOT", root.path())
        .spawn().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !root.path().join("answered").exists() {
        assert!(child.try_wait().unwrap().is_none(), "child failed before close answered");
        if std::time::Instant::now() >= deadline {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("close did not answer");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(std::process::Command::new("kill").args(["-TERM", &child.id().to_string()]).status().unwrap().success());
    assert_eq!(child.wait().unwrap().signal(), Some(15));
    let session: Value = serde_json::from_str(&std::fs::read_to_string(root.path().join("session.json")).unwrap()).unwrap();
    assert_eq!(session["tabs"], json!([]), "close must be durable before its answer");
    assert!(std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "close_session_child", "--nocapture"])
        .env("CED_CLOSE_TEST_ROOT", root.path())
        .env("CED_CLOSE_RESTORE", "1")
        .status().unwrap().success());
}
