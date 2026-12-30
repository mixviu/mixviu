// SPDX-License-Identifier: MIT OR Apache-2.0
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    path::PathBuf,
    sync::{Arc, mpsc},
    time::Duration,
};
use viu::runtime::{Program, Runtime};
fn probe(reply: Value, call: &str) -> (u8, Value) {
    probe_sequence(vec![reply], call)
}
fn probe_sequence(replies: Vec<Value>, call: &str) -> (u8, Value) {
    probe_module(replies, call, "mail.mix", Vec::new())
}
fn probe_module(
    replies: Vec<Value>,
    call: &str,
    module: &str,
    auth: Vec<&'static str>,
) -> (u8, Value) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let bodies: Vec<_> = replies
        .iter()
        .map(|r| {
            (
                r["_status"].as_u64().unwrap_or(200),
                r.get("_body")
                    .unwrap_or(r)
                    .to_string()
                    .replace("ORIGIN", &url),
            )
        })
        .collect();
    let server = std::thread::spawn(move || {
        for (index, (status, body)) in bodies.into_iter().enumerate() {
            let until = std::time::Instant::now() + Duration::from_secs(60);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < until =>
                    {
                        std::thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("client did not deliver expected request {index}: {e}"),
                }
            };
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buf = [0; 4096];
            loop {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0, "request ended before its headers/body");
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&bytes[..end]);
                    let length = header
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|s| s.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            assert!(
                String::from_utf8_lossy(&bytes)
                    .contains(auth.get(index).copied().unwrap_or("Basic dXNlcjpzZWNyZXQ="))
            );
            write!(
                socket,
                "HTTP/1.1 {status} Reply\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    let scratch = tempfile::tempdir().unwrap();
    let password = scratch.path().join("password");
    std::fs::write(&password, "secret\n").unwrap();
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime
        .load(Program {
            path: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email/probe.mix"),
            source: format!(
                r#"
$m=require("{module}")
$email_protocol_transport={{tokens:{{}},ambiguous:true}}
on probe
  try
    $e=$event.args.entry
    $r={call}
    reply(0,json_encode($r))
  catch $message, $err
    reply(10,json_encode({{code:$err.code,message:$message}}))
  end
end
"#
            ),
            scene: "email".into(),
            citizen: "email".into(),
        })
        .unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(runtime.try_completion().unwrap().error.is_none());
    runtime
        .event(
            "probe".into(),
            json!({"entry":{"url":url,"user":"user","password_file":password}}),
        )
        .unwrap();
    rx.recv_timeout(Duration::from_secs(15)).unwrap();
    let done = runtime.try_completion().unwrap();
    assert!(done.error.is_none(), "{:?}", done.error);
    let reply = done.reply.unwrap();
    server
        .join()
        .unwrap_or_else(|_| panic!("HTTP fixture failed: rc={} body={}", reply.rc, reply.body));
    (reply.rc, reply.body)
}

/// The worker tells Email to connect again only when the server gave no answer
/// or may be back: a refusal asked for again and again could lock the account.
#[test]
fn a_failed_connect_asks_for_another_try_only_when_the_server_may_be_back() {
    let scratch = tempfile::tempdir().unwrap();
    let password = scratch.path().join("password");
    std::fs::write(&password, "secret\n").unwrap();
    let job = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../apps/email/wire-job.mix");
    let (tx, rx) = mpsc::channel();
    let mut runtime = Runtime::new(
        8,
        Arc::new(move || {
            let _ = tx.send(());
        }),
        None,
    );
    runtime
        .load(Program {
            source: std::fs::read_to_string(&job).unwrap(),
            path: job,
            scene: "email".into(),
            citizen: "email".into(),
        })
        .unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(runtime.try_completion().unwrap().error.is_none());
    for (status, command, retry) in [
        (None, "email.account.connect", true),
        (Some(503), "email.account.connect", true),
        (Some(401), "email.account.connect", false),
        (None, "email.mailboxes", false),
    ] {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        // Without a status the port is closed again: the server is down.
        let server = status.map(|status| {
            std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                let (mut bytes, mut buf) = (Vec::new(), [0; 4096]);
                while !String::from_utf8_lossy(&bytes).contains("mix-email") {
                    let n = socket.read(&mut buf).unwrap();
                    assert!(n > 0, "the request ended before its body");
                    bytes.extend_from_slice(&buf[..n]);
                }
                write!(
                    socket,
                    "HTTP/1.1 {status} Reply\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
            })
        });
        runtime
            .event(
                "job.run".into(),
                json!({"command":command,"args":{"id":"a"},"session":null,"binding":{},
                    "entry":{"id":"a","url":url,"user":"user","password_file":password}}),
            )
            .unwrap();
        rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let done = runtime.try_completion().unwrap();
        assert!(done.error.is_none(), "{:?}", done.error);
        let answer = done.reply.unwrap().body;
        assert_eq!(answer["rc"], 10, "{answer}");
        assert_eq!(answer["body"]["error_code"], "SERVER", "{answer}");
        assert_eq!(answer["body"]["retry"] == true, retry, "{answer}");
        if let Some(server) = server {
            server.join().unwrap();
        }
    }
}

#[test]
fn expired_bearer_reexchanges_once_and_explicit_submission_refusal_is_unambiguous() {
    let call =
        r#"$m.call($e,{account:"a",api:$e.url,token:"expired",using:[]},"EmailSubmission/set",{})"#;
    let (rc, body) = probe_module(
        vec![
            json!({"_status":401,"_body":{}}),
            json!({"token":"fresh"}),
            json!({"methodResponses":[["EmailSubmission/set",{"created":{"x":{"id":"s"}}},"c0"]]}),
        ],
        call,
        "protocol.mix",
        vec!["Bearer expired", "Basic dXNlcjpzZWNyZXQ=", "Bearer fresh"],
    );
    assert_eq!(rc, 0, "{body}");
    assert_eq!(body["created"]["x"]["id"], "s");
    let (rc, body) = probe_module(
        vec![json!({"methodResponses":[["error",{"type":"forbiddenToSend"},"c0"]]})],
        &format!("nil\ntry\n{call}\ncatch $message\nnil\nend\n$r=$m.ambiguous()"),
        "protocol.mix",
        vec!["Bearer expired"],
    );
    assert_eq!(rc, 0, "{body}");
    assert_eq!(body, false);
    let (rc, body) = probe_module(
        vec![
            json!({"_status":401,"_body":{}}),
            json!({"token":"fresh"}),
            json!({"_status":401,"_body":{}}),
        ],
        call,
        "protocol.mix",
        vec!["Bearer expired", "Basic dXNlcjpzZWNyZXQ=", "Bearer fresh"],
    );
    assert_eq!(rc, 10);
    assert_eq!(body["code"], "SERVER");
}

#[test]
fn account_urls_refuse_credentials_before_reaching_settings_and_keep_path_at_signs() {
    for (url, accepted) in [
        ("https://example.test/", true),
        ("https://example.test/path@name", true),
        ("http://example.test/", false),
        ("https://user:secret@example.test/", false),
        ("https://user@example.test/", false),
        ("https://example.test/#fragment", false),
    ] {
        let entry = json!({"name":"Example","url":url,"email":"user@example.test","enabled":true,"signature":"","identities":[],"ca_path":null});
        let (rc, body) = probe_module(
            vec![],
            &format!(
                "$m.validate_entry(json_parse({}))",
                json!(entry.to_string())
            ),
            "accounts.mix",
            vec![],
        );
        assert_eq!(rc == 0, accepted, "{url}: {body}");
        if !accepted {
            assert_eq!(body["code"], "INVALID_ARGUMENT");
        }
    }
}

#[test]
fn settings_call_names_an_unreachable_settingsd_instead_of_failing_on_nil() {
    // No settingsd is registered in the probe runtime, so the send never
    // reaches it and leaves no reply map.
    let (rc, body) = probe_module(
        vec![],
        r#"$m.settings_call("settings.get",{view:"values"})"#,
        "accounts.mix",
        vec![],
    );
    assert_eq!(rc, 10, "{body}");
    assert_eq!(body["code"], "UNAVAILABLE", "{body}");
    let message = body["message"].as_str().unwrap_or_default();
    assert!(message.starts_with("settingsd unavailable"), "{body}");
    assert!(!message.contains("on nil"), "{body}");
}

#[test]
fn reply_quotes_strip_signatures_preserve_nesting_and_skip_active_html() {
    for (call, expected) in [
        (r#"$m.unsigned("Lunch?\r\n-- \r\nAnn")"#, "Lunch?"),
        (
            r#"$m.quoted("hi\n> earlier\n\nend")"#,
            "> hi\n>> earlier\n>\n> end",
        ),
        (
            r#"$m.arrange("","On today, Ann wrote:\n> Lunch?","-- \nBob\n","above")"#,
            "\n\n-- \nBob\n\nOn today, Ann wrote:\n> Lunch?\n",
        ),
        (
            r#"$m.html_text("<head><style>p{x}</style></head><p>Hi &amp; bye</p><script>alert(1)</script><div>&lt;tag&gt;</div>")"#,
            "Hi & bye\n\n<tag>",
        ),
    ] {
        let (rc, body) = probe_module(vec![], call, "quoting.mix", vec![]);
        assert_eq!(rc, 0, "{body}");
        assert_eq!(body, expected);
    }
}

#[test]
fn request_refusals_keep_gold_validation_order_without_server_effects() {
    for (command, args, expected) in [
        ("email.get", json!({}), "id is required"),
        ("email.mark", json!({}), "read or flagged is required"),
        ("email.junk", json!({}), "junk must be true or false"),
        ("email.send", json!({}), "to is required"),
        (
            "email.account.password.set",
            json!({}),
            "password is required",
        ),
        (
            "email.event.create",
            json!({"calendar":"c"}),
            "start is required",
        ),
        ("email.event.update", json!({}), "nothing to change"),
        ("email.contact.update", json!({}), "nothing to change"),
    ] {
        let call = format!(
            "$m.check_request({},json_parse({}))",
            json!(command),
            json!(args.to_string())
        );
        let (rc, body) = probe_module(vec![], &call, "request.mix", vec![]);
        assert_ne!(rc, 0, "{command}: {body}");
        assert_eq!(body["code"], "INVALID_ARGUMENT", "{command}: {body}");
        assert_eq!(body["message"], expected, "{command}: {body}");
    }
}

#[test]
fn gold_writes_accept_missing_error_maps_and_preserve_partial_failures() {
    let session = r#"{account:"1",api:$e.url,token:nil,using:[]}"#;
    let (rc, body) = probe_module(
        vec![json!({"methodResponses":[["Email/set",{"updated":{"a":null}},"c0"]]})],
        &format!(r#"$m.batch($e,{session},"email.mark",{{ids:["a"],read:true}})"#),
        "protocol.mix",
        vec![],
    );
    assert_eq!(rc, 0, "{body}");
    assert_eq!(body["done"], json!(["a"]));
    assert_eq!(body["partial"], false);
    let (rc, body) = probe_module(
        vec![
            json!({"methodResponses":[["Email/set",{"updated":{"a":null},"notUpdated":{"missing":{"type":"notFound"}}},"c0"]]}),
        ],
        &format!(r#"$m.batch($e,{session},"email.mark",{{ids:["a","missing"],read:false}})"#),
        "protocol.mix",
        vec![],
    );
    assert_eq!(rc, 0, "{body}");
    assert_eq!(body["done"], json!(["a"]));
    assert_eq!(
        body["failed"],
        json!([{"id":"missing","reason":"notFound"}])
    );
    assert_eq!(body["partial"], true);
}
#[test]
fn an_answer_under_another_session_state_reads_the_session_again() {
    let (rc, body) = probe_module(
        vec![
            json!({"sessionState":"two","methodResponses":[["Mailbox/get",{"list":[]},"c0"]]}),
            json!({"state":"two","apiUrl":"ORIGIN/api","uploadUrl":"ORIGIN/up","downloadUrl":"ORIGIN/down","accounts":{"1":{"name":"One"}},"primaryAccounts":{"urn:ietf:params:jmap:mail":"1"},"capabilities":{"urn:example:new":{}}}),
        ],
        r#"if true then $s={account:"1",api:$e.url,token:"held",using:[],raw:{state:"one"}};$m.call($e,$s,"Mailbox/get",{});$m.receipt($e,$s) end"#,
        "protocol.mix",
        vec!["Bearer held", "Bearer held"],
    );
    assert_eq!(rc, 0, "{body}");
    assert_eq!(body["using"], json!(["urn:example:new"]));
    assert_eq!(body["raw"]["state"], "two");
    assert_eq!(body["token"], "held");
}

/// Over the host's own HTTP: a script's `viu_http` does not replace it inside a module.
#[test]
fn a_chat_read_reads_a_changed_session_again_and_a_chat_write_does_not_wait() {
    let answer =
        json!({"sessionState":"two","methodResponses":[["Chat/set",{"accountId":"1"},"chat-0"]]});
    let page = json!({"state":"two","apiUrl":"ORIGIN/api","uploadUrl":"ORIGIN/up","downloadUrl":"ORIGIN/down","accounts":{},"primaryAccounts":{"urn:ietf:params:jmap:mail":"1"},"capabilities":{}});
    for (write, replies) in [(true, vec![answer.clone()]), (false, vec![answer, page])] {
        // The second request is the session page, at the address JMAP gives it.
        let expected = ["Bearer held", "GET /.well-known/jmap HTTP/1.1"][..replies.len()].to_vec();
        let call = format!(
            r#"if true then $p=require("protocol.mix");$s={{account:"1",api:$e.url,token:"held",using:[],raw:{{state:"one"}}}};$m.exchange($e,$s,[["Chat/set",{{}}]],{write},1024,nil);$p.receipt($e,$s) end"#
        );
        let (rc, body) = probe_module(replies, &call, "chat-wire.mix", expected);
        assert_eq!(rc, 0, "{body}");
        assert_eq!(body["raw"]["state"], if write { "one" } else { "two" });
        // A page that was asked for in vain would leave a time for the next try.
        assert!(body["retry_at"].is_null(), "{body}");
    }
}

#[test]
fn gold_token_session_and_query_preserve_bearer_auth_and_query_order() {
    let session = json!({"apiUrl":"ORIGIN/api/mail","uploadUrl":"ORIGIN/blob/upload/{accountId}","downloadUrl":"ORIGIN/blob/{blobId}","accounts":{"1":{"name":"One"}},"primaryAccounts":{"urn:ietf:params:jmap:mail":"1"},"capabilities":{"urn:ietf:params:jmap:core":{},"urn:ietf:params:jmap:mail":{}}});
    let (rc, body) = probe_module(
        vec![
            json!({"token":"test-token","accountId":"1"}),
            session,
            json!({"methodResponses":[["Email/query",{"ids":["a","b"],"total":2},"c0"]]}),
            json!({"methodResponses":[["Email/get",{"list":[{"id":"b","subject":"Second"},{"id":"a","subject":"First","hasAttachment":false}]},"c0"]]}),
        ],
        r#"if true then $s=$m.connect($e);$m.list($e,$s,{mailbox:"inbox",limit:100}) end"#,
        "protocol.mix",
        vec![
            "Basic dXNlcjpzZWNyZXQ=",
            "Bearer test-token",
            "Bearer test-token",
            "Bearer test-token",
        ],
    );
    assert_eq!(rc, 0, "{body}");
    assert_eq!(body["emails"][0]["id"], "a");
    assert_eq!(body["emails"][1]["id"], "b");
    assert!(body["emails"][0].get("bodyValues").is_some());
    assert_eq!(body["emails"][0]["bodyValues"], Value::Null);
    assert_eq!(body["emails"][0]["hasAttachment"], false);
    let (rc, body) = probe_module(
        vec![
            json!({"token":"test-token","accountId":"1"}),
            json!({"apiUrl":"https://example.test/leak","accounts":{"1":{}},"capabilities":{}}),
        ],
        "$m.connect($e)",
        "protocol.mix",
        vec!["Basic dXNlcjpzZWNyZXQ=", "Bearer test-token"],
    );
    assert_eq!(rc, 10);
    assert_eq!(body["code"], "SERVER");
}
#[test]
fn query_order_is_preserved_and_different_get_identities_are_refused() {
    let query = json!({"methodResponses":[["Email/query",{"ids":["a","b"],"total":2},"c0"]]});
    let get = json!({"methodResponses":[["Email/get",{"list":[{"id":"b","subject":"Second"},{"id":"a","subject":"First"}]},"c0"]]});
    let (rc, body) = probe_sequence(vec![query.clone(), get], "$m.page($e,\"1\",\"inbox\",0)");
    assert_eq!(rc, 0, "{body}");
    assert_eq!(body["messages"][0]["id"], "a");
    assert_eq!(body["messages"][1]["id"], "b");
    let (rc, body) = probe_sequence(
        vec![
            query,
            json!({"methodResponses":[["Email/get",{"list":[{"id":"a"},{"id":"other"}]},"c0"]]}),
        ],
        "$m.page($e,\"1\",\"inbox\",0)",
    );
    assert_eq!(rc, 10);
    assert_eq!(body["code"], "SNAPSHOT");
}
#[test]
fn embedded_jmap_session_uses_io_and_refuses_off_origin_endpoints() {
    let session = json!({"apiUrl":"ORIGIN/jmap","accounts":{"1":{"name":"One"}},"primaryAccounts":{"urn:ietf:params:jmap:mail":"1"}});
    let (rc, reply) = probe(session, "$m.session($e)");
    assert_eq!(rc, 0);
    assert_eq!(reply["account"], "1");
    let (rc, reply) = probe(
        json!({"apiUrl":"https://example.test/jmap"}),
        "$m.session($e)",
    );
    assert_eq!(rc, 10);
    assert_eq!(reply["code"], "ORIGIN");
}
#[test]
fn embedded_jmap_refuses_unmatched_methods_and_partial_message_bodies() {
    let (rc, _) = probe(
        json!({"methodResponses":[["Wrong/get",{},"c0"]]}),
        "$m.call($e,\"Mailbox/get\",{accountId:\"1\"})",
    );
    assert_eq!(rc, 10);
    let (rc, reply) = probe(
        json!({"methodResponses":[["Email/get",{"list":[{"id":"x","textBody":[{"partId":"p"}],"bodyValues":{"p":{"value":"partial","isTruncated":true}}}]},"c0"]]}),
        "$m.message($e,\"1\",\"x\")",
    );
    assert_eq!(rc, 10);
    assert_eq!(reply["code"], "BODY");
}
