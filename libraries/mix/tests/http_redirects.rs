#![cfg(feature = "http")]

use mix::evaluator::{Evaluator, IncomingEvent, SharedBuf};
use mix::lexer::Lexer;
use mix::parser::Parser;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

struct Fixture {
    url: String,
    stop: Arc<AtomicBool>,
    task: Option<thread::JoinHandle<()>>,
}

impl Fixture {
    fn new(target: String) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let task = thread::spawn(move || {
            'connections: while !flag.load(Ordering::Relaxed) {
                let (mut stream, _) = match listener.accept() {
                    Ok(pair) => pair,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(e) => panic!("accept: {e}"),
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut bytes = Vec::new();
                let (head, body) = loop {
                    let mut buf = [0; 4096];
                    let n = match stream.read(&mut buf) {
                        Ok(0) | Err(_) => continue 'connections,
                        Ok(n) => n,
                    };
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (key, value) = line.split_once(':')?;
                                key.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + 4 + length {
                            break (
                                head,
                                String::from_utf8(bytes[end + 4..end + 4 + length].to_vec())
                                    .unwrap(),
                            );
                        }
                    }
                };
                let mut words = head.lines().next().unwrap().split_whitespace();
                let method = words.next().unwrap();
                let path = words.next().unwrap();
                if path == "/gzip-head" {
                    assert_eq!(method, "HEAD");
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 64\r\nConnection: close\r\n\r\n");
                    continue;
                }
                if path == "/badstatus" {
                    let _ = stream.write_all(b"not HTTP\r\n\r\n");
                    continue;
                }
                if path == "/cut" {
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\na",
                    );
                    continue;
                }
                if path == "/delay" {
                    thread::sleep(Duration::from_millis(1200));
                }
                if path == "/drip" {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\na");
                    for byte in *b"bc" {
                        thread::sleep(Duration::from_millis(200));
                        if stream.write_all(&[byte]).is_err() {
                            break;
                        }
                    }
                    continue;
                }
                let (status, location) = if path == "/noloc" {
                    (301, None)
                } else if path == "/notmodified" {
                    (304, None)
                } else if let Some(code) = path.strip_prefix("/r") {
                    (code.parse::<u16>().unwrap(), Some("end".to_string()))
                } else if let Some(hops) = path.strip_prefix("/chain") {
                    let hops: u32 = hops.parse().unwrap();
                    (
                        301,
                        Some(if hops == 1 {
                            "/end".into()
                        } else {
                            format!("/chain{}", hops - 1)
                        }),
                    )
                } else if path == "/target" {
                    (302, Some(target.clone()))
                } else {
                    (200, None)
                };
                let auth = head
                    .lines()
                    .any(|line| line.to_ascii_lowercase().starts_with("authorization:"));
                let body = format!("{method}|{body}|{auth}");
                let location = location
                    .map(|s| format!("Location: {s}\r\n"))
                    .unwrap_or_default();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} Fixture\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            url,
            stop,
            task: Some(task),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(task) = self.task.take() {
            let result = task.join();
            if !thread::panicking() {
                result.expect("fixture thread failed");
            }
        }
    }
}

async fn run(source: &str) -> String {
    let tokens = Lexer::new(source).tokenize().unwrap();
    let statements = Parser::new(tokens, source).parse_program().unwrap();
    let out = SharedBuf::new();
    let mut eval = Evaluator::with_output(Box::new(out.clone()), Box::new(SharedBuf::new()));
    eval.execute(&statements).await.unwrap();
    out.to_string_lossy()
}

fn event(command: &str) -> IncomingEvent {
    IncomingEvent {
        caller: None,
        generation: 0,
        command: command.into(),
        headers: Default::default(),
        body: String::new(),
    }
}

async fn execute(eval: &mut Evaluator, source: &str) {
    let statements = Parser::new(Lexer::new(source).tokenize().unwrap(), source)
        .parse_program()
        .unwrap();
    eval.execute(&statements).await.unwrap();
}

async fn run_class_c(source: &str) -> String {
    tokio::task::LocalSet::new()
        .run_until(async {
            let out = SharedBuf::new();
            let err = SharedBuf::new();
            let mut eval = Evaluator::with_output(Box::new(out.clone()), Box::new(err.clone()));
            execute(&mut eval, &format!("on probe async\n{source}\nend\n")).await;
            eval.dispatch_event(event("probe")).await.unwrap();
            let outcome = eval
                .drain_class_c_for_shutdown(Duration::from_secs(5), false)
                .await;
            assert_eq!(outcome.drained_clean, 1, "{}", err.to_string_lossy());
            assert_eq!(outcome.aborted, 0);
            assert!(
                err.to_string_lossy().is_empty(),
                "{}",
                err.to_string_lossy()
            );
            out.to_string_lossy()
        })
        .await
}

#[tokio::test]
async fn buffered_redirect_limit_matches_main_in_serial_and_class_c() {
    let server = Fixture::new(String::new());
    let source = format!(
        "$r = http_get(\"{}/chain2\", {{max_redirects: 1}})\n\
         print($r.status)\nprint(json_encode($r.headers))\nprint($r.final_url)\n\
         print($r.error_details.location)\nprint($r.error_code)\n\
         print($r.failed_url)\nprint($r.bytes_received)\n\
         print(contains(keys($r), \"body\"))\n",
        server.url
    );
    // Main (8573db306): http_dispatch_explicit captures the 3xx metadata,
    // then http_explicit_outcome clears headers for status-zero failures
    // and sets both URLs to the attempted hop. No redirect body is read.
    let expected = format!(
        "0\n{{}}\n{}/chain1\n/end\nHTTP_TOO_MANY_REDIRECTS\n{}/chain1\n0\nfalse\n",
        server.url, server.url
    );
    assert_eq!(run(&source).await, expected);
    assert_eq!(run_class_c(&source).await, expected);
}

#[tokio::test]
async fn class_c_lowercase_head_and_nil_body_match_serial() {
    let server = Fixture::new(String::new());
    for call in [
        format!(
            "http_request(\"head\", \"{}/gzip-head\", {{timeout: 2}})",
            server.url
        ),
        format!(
            "http_request(\"get\", \"{}/end\", nil, {{}}, {{timeout: 2}})",
            server.url
        ),
    ] {
        let source =
            format!("$r = {call}\nprint($r.status)\nprint($r.body)\nprint($r.error_code)\n");
        let serial = run(&source).await;
        assert_eq!(
            serial,
            if call.contains("gzip-head") {
                "200\n\nnil\n"
            } else {
                "200\nGET||false\nnil\n"
            }
        );
        assert_eq!(run_class_c(&source).await, serial, "{call}");
    }
}

#[tokio::test]
async fn cancelled_class_c_http_leaves_dispatch_usable() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    tokio::task::LocalSet::new().run_until(async {
        for mode in ["get", "post", "request", "idle", "stream"] {
            for headers_sent in [false, true] {
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}/", listener.local_addr().unwrap());
                let (ready, waiting) = tokio::sync::oneshot::channel();
                let (release, released) = tokio::sync::oneshot::channel();
                let buffered = !matches!(mode, "idle" | "stream");
                let server = tokio::spawn(async move {
                    let (mut socket, _) = listener.accept().await.unwrap();
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        head.push(socket.read_u8().await.unwrap());
                    }
                    if headers_sent {
                        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n").await.unwrap();
                    }
                    ready.send(()).unwrap();
                    if buffered {
                        // Blocking workers survive cancellation. Finish their
                        // wire exchange only after serial dispatch has passed.
                        released.await.unwrap();
                        if !headers_sent {
                            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\n").await.unwrap();
                        }
                        socket.write_all(b"x").await.unwrap();
                    }
                    let mut byte = [0];
                    assert_eq!(socket.read(&mut byte).await.unwrap(), 0);
                });
                let call = match mode {
                    "get" => format!("http_get(\"{url}\", {{timeout: 2}})"),
                    "post" => format!("http_post(\"{url}\", \"\", {{timeout: 2}})"),
                    "request" => format!("http_request(\"GET\", \"{url}\", {{timeout: 2}})"),
                    "idle" => format!("http_get(\"{url}\", {{idle_timeout: 2}})"),
                    _ => format!("http_stream(\"GET\", \"{url}\", fn($line) = true)"),
                };
                let mut eval = Evaluator::new();
                execute(&mut eval, &format!("$completed = false\n$pings = 0\non slow async\n{call}\n$completed = true\nend\non ping\n$pings = $pings + 1\nend\n")).await;
                eval.dispatch_event(event("slow")).await.unwrap();
                tokio::time::timeout(Duration::from_secs(3), waiting).await.unwrap().unwrap();
                // Let the ready response reach the body-read await too.
                tokio::task::yield_now().await;
                let outcome = tokio::time::timeout(Duration::from_secs(1), eval.drain_class_c_for_shutdown(Duration::ZERO, false)).await.unwrap();
                assert_eq!(outcome.aborted, 1, "{mode}, headers={headers_sent}");
                assert_eq!(eval.class_c_task_count(), 0);
                tokio::time::timeout(Duration::from_secs(1), eval.dispatch_event(event("ping"))).await.unwrap().unwrap();
                assert_eq!(eval.get_global("pings"), Some(mix::value::Value::Number(1.0)));
                assert_eq!(eval.get_global("completed"), Some(mix::value::Value::Bool(false)));
                if buffered {
                    release.send(()).unwrap();
                }
                tokio::time::timeout(Duration::from_secs(3), server).await.unwrap().unwrap();
                assert_eq!(eval.get_global("completed"), Some(mix::value::Value::Bool(false)));
            }
        }
    }).await;
}

// 0: synchronous ureq; 1: async buffered; 2: async callback stream.
fn request(kind: u8, method: &str, url: &str, options: &str) -> String {
    let options = if kind == 1 {
        format!("{options}, idle_timeout: 0.05")
    } else {
        options.to_string()
    };
    if kind == 2 {
        format!("http_stream(\"{method}\", \"{url}\", fn($line) = true, nil, nil, {{{options}}})")
    } else {
        format!("http_request(\"{method}\", \"{url}\", nil, nil, {{{options}}})")
    }
}

async fn assert_failure(call: &str, code: &str, hop: &str, received: usize) {
    assert_eq!(run(&format!("$r = {call}\nprint($r.status)\nprint($r.error_code)\nprint($r.failed_url)\nprint($r.final_url)\nprint(length(keys($r.headers)))\nprint($r.bytes_received)\n")).await,
        format!("0\n{code}\n{hop}\n{hop}\n0\n{received}\n"), "{call}");
}

#[tokio::test]
async fn stream_explicit_no_follow_exhaustion_and_success() {
    let server = Fixture::new(String::new());
    let url = format!("{}/chain2", server.url);
    let call = format!(
        "http_stream(\"GET\", \"{url}\", fn($line); print($line); return true; end, nil, nil, {{max_redirects: 0}})"
    );
    assert_eq!(run(&format!("$r = {call}\nprint($r.status)\nprint($r.headers.location[0])\nprint($r.final_url)\nprint(contains(keys($r), \"failed_url\"))\n")).await,
        format!("GET||false\n301\n/chain1\n{url}\nfalse\n"));
    let call = request(2, "GET", &url, "max_redirects: 1");
    assert_failure(
        &call,
        "HTTP_TOO_MANY_REDIRECTS",
        &format!("{}/chain1", server.url),
        0,
    )
    .await;
    assert_eq!(
        run(&format!("$r = {call}\nprint($r.error_details.location)\n")).await,
        "/end\n"
    );
    for options in ["max_redirects: 2", "timeout: 2"] {
        let call = request(2, "GET", &url, options);
        assert_eq!(
            run(&format!(
                "$r = {call}\nprint($r.status)\nprint(contains(keys($r), \"failed_url\"))\n"
            ))
            .await,
            "200\nfalse\n"
        );
    }
    // A callback stopping early is also a successful outcome.
    let call = format!(
        "http_stream(\"GET\", \"{url}\", fn($line) = false, nil, nil, {{max_redirects: 2}})"
    );
    assert_eq!(
        run(&format!(
            "$r = {call}\nprint($r.stopped)\nprint(contains(keys($r), \"failed_url\"))\n"
        ))
        .await,
        "true\nfalse\n"
    );
}

#[tokio::test]
async fn redirect_edge_cases_and_failure_shapes() {
    let destination = Fixture::new(String::new());
    let relative = Fixture::new(format!(
        "{}/end",
        destination.url.strip_prefix("http:").unwrap()
    ));
    for kind in 0..=2 {
        for (path, status) in [("noloc", 301), ("notmodified", 304)] {
            let url = format!("{}/{path}", destination.url);
            let call = request(kind, "GET", &url, "max_redirects: 1");
            assert_eq!(run(&format!("$r = {call}\nprint($r.status)\nprint($r.final_url)\nprint(contains(keys($r), \"failed_url\"))\n")).await, format!("{status}\n{url}\nfalse\n"));
        }
        let call = request(
            kind,
            "GET",
            &format!("{}/target", relative.url),
            "max_redirects: 1",
        );
        assert_eq!(run(&format!("$r = {call}\nprint($r.status)\nprint($r.final_url)\nprint(contains(keys($r), \"failed_url\"))\n")).await, format!("200\n{}/end\nfalse\n", destination.url));
        for location in ["http://[", "file:///etc/passwd", "ftp://example.com/file"] {
            let server = Fixture::new(location.into());
            let hop = format!("{}/target", server.url);
            assert_failure(
                &request(kind, "GET", &hop, "max_redirects: 1"),
                "HTTP_PROTOCOL",
                &hop,
                0,
            )
            .await;
        }
        for hop in [
            format!("{}/badstatus", destination.url),
            "ftp://example.com/file".into(),
        ] {
            assert_failure(
                &request(kind, "GET", &hop, "max_redirects: 1"),
                "HTTP_PROTOCOL",
                &hop,
                0,
            )
            .await;
        }
        let hop = format!("{}/chain1", destination.url);
        assert_failure(
            &request(
                kind,
                "GET",
                &format!("{}/chain2", destination.url),
                "max_redirects: 1",
            ),
            "HTTP_TOO_MANY_REDIRECTS",
            &hop,
            0,
        )
        .await;
        let hop = format!("{}/end", destination.url);
        assert_failure(
            &request(kind, "BAD METHOD", &hop, "max_redirects: 1"),
            "HTTP_PROTOCOL",
            &hop,
            0,
        )
        .await;
    }
}

#[tokio::test]
async fn explicit_whole_call_timeouts_name_the_current_hop() {
    for kind in 0..=2 {
        let server = Fixture::new(String::new());
        let hop = format!("{}/delay", server.url);
        // The idle budget must exceed the whole-call cap for kind 1.
        let call = if kind == 1 {
            format!(
                "http_request(\"GET\", \"{hop}\", nil, nil, {{max_redirects: 1, timeout: 1, idle_timeout: 2}})"
            )
        } else {
            request(kind, "GET", &hop, "max_redirects: 1, timeout: 1")
        };
        assert_failure(&call, "HTTP_TIMEOUT", &hop, 0).await;
    }
}

#[tokio::test]
async fn explicit_idle_timeout_still_fires_after_a_redirect() {
    for kind in [1, 2] {
        let destination = Fixture::new(String::new());
        let hop = format!("{}/drip", destination.url);
        let server = Fixture::new(hop.clone());
        let options = if kind == 2 {
            "max_redirects: 1, timeout: 2, idle_timeout: 0.05"
        } else {
            "max_redirects: 1, timeout: 2"
        };
        assert_failure(
            &request(kind, "GET", &format!("{}/target", server.url), options),
            "HTTP_IDLE_TIMEOUT",
            &hop,
            1,
        )
        .await;
    }
}

#[tokio::test]
async fn default_mid_body_failures_never_name_a_failed_hop() {
    let server = Fixture::new(String::new());
    for (kind, path, code) in [
        (0, "cut", "HTTP_BODY"),
        (1, "drip", "HTTP_IDLE_TIMEOUT"),
        (2, "cut", "HTTP_STREAM_CUT"),
    ] {
        let call = request(kind, "GET", &format!("{}/{path}", server.url), "timeout: 2");
        assert_eq!(run(&format!("$r = {call}\nprint($r.status)\nprint($r.error_code)\nprint(contains(keys($r), \"failed_url\"))\n")).await, format!("0\n{code}\nfalse\n"));
    }
}

#[tokio::test]
async fn buffered_success_omits_bytes_received_on_both_paths() {
    let server = Fixture::new(String::new());
    for kind in [0, 1] {
        for options in ["timeout: 2", "max_redirects: 1"] {
            let call = request(kind, "GET", &format!("{}/end", server.url), options);
            assert_eq!(
                run(&format!(
                    "$r = {call}\nprint($r.status)\nprint(contains(keys($r), \"bytes_received\"))\n"
                ))
                .await,
                "200\nfalse\n"
            );
        }
    }
}

#[tokio::test]
async fn explicit_limits_and_default_budget() {
    let server = Fixture::new(String::new());
    for idle in ["", ", idle_timeout: 1"] {
        let opts = format!("{{max_redirects: 0{idle}}}");
        assert_eq!(run(&format!("$r = http_get(\"{}/chain2\", {opts})\nprint($r.status)\nprint($r.headers.location[0])\nprint($r.final_url)\nprint($r.body)\n", server.url)).await,
            format!("301\n/chain1\n{}/chain2\nGET||false\n", server.url));
        assert_eq!(run(&format!("$r = http_get(\"{}/chain2\", {{max_redirects: 1{idle}}})\nprint($r.status)\nprint($r.error_code)\nprint($r.error_details.location)\n", server.url)).await,
            "0\nHTTP_TOO_MANY_REDIRECTS\n/end\n");
        assert_eq!(
            run(&format!(
                "$r = http_get(\"{}/chain2\", {{max_redirects: 2{idle}}})\nprint($r.body)\n",
                server.url
            ))
            .await,
            "GET||false\n"
        );
    }
    // The omitted option keeps ureq's status/body/headers/URL and error text.
    for idle in ["", ", idle_timeout: 1"] {
        assert_eq!(run(&format!("$r = http_get(\"{}/chain2\", {{timeout: 2{idle}}})\nprint($r.status)\nprint($r.body)\nprint($r.final_url)\nprint($r.error)\nprint($r.error_code)\n", server.url)).await,
            format!("200\nGET||false\n{}/end\nnil\nnil\n", server.url));
        let result = run(&format!("$r = http_get(\"{}/chain5\", {{timeout: 2{idle}}})\nprint($r.status)\nprint($r.error_code)\nprint($r.error)\n", server.url)).await;
        assert!(result.starts_with("0\nHTTP_REDIRECT\n"), "{result}");
        assert!(result.contains("reached max redirects (5)"), "{result}");
    }
}

#[tokio::test]
async fn methods_relative_locations_and_cross_origin_auth() {
    let other = Fixture::new(String::new());
    let server = Fixture::new(format!("{}/end", other.url));
    for idle in ["", ", idle_timeout: 1"] {
        for (status, expected) in [
            (301, "GET||true"),
            (302, "GET||true"),
            (303, "GET||true"),
            (307, "POST|payload|true"),
            (308, "POST|payload|true"),
        ] {
            let result = run(&format!("$r = http_request(\"POST\", \"{}/r{status}\", \"payload\", {{authorization: \"secret\"}}, {{max_redirects: 1{idle}}})\nprint($r.body)\nprint($r.final_url)\n", server.url)).await;
            assert_eq!(result, format!("{expected}\n{}/end\n", server.url));
        }
        assert_eq!(run(&format!("$r = http_get(\"{}/target\", {{authorization: \"secret\"}}, {{max_redirects: 1{idle}}})\nprint($r.body)\n", server.url)).await, "GET||false\n");
    }
}

#[tokio::test]
async fn post_and_multipart_accept_limits_and_bad_limits_refuse() {
    let server = Fixture::new(String::new());
    for call in [
        format!(
            "http_post(\"{}/r303\", \"payload\", {{max_redirects: 0}})",
            server.url
        ),
        format!(
            "http_post_multipart(\"{}/r303\", {{a: \"b\"}}, {{}}, {{max_redirects: 0}})",
            server.url
        ),
    ] {
        assert_eq!(
            run(&format!("$r = {call}\nprint($r.status)\n")).await,
            "303\n"
        );
    }
    for value in ["-1", "0.5", "true", "\"1\"", "101", "1e30"] {
        assert_eq!(run(&format!("try\n $r = http_get(\"{}/end\", {{max_redirects: {value}}})\n print(\"accepted\")\ncatch $m\n print(\"refused\")\nend\n", server.url)).await, "refused\n");
    }
    assert_eq!(run(&format!("try\n $r = http_get(\"{}/end\", {{max_redirects: 101}})\ncatch $m\n print(contains($m, \"0..=100\"))\nend\n", server.url)).await, "true\n");
    for kind in 0..=2 {
        let call = request(
            kind,
            "GET",
            &format!("{}/end", server.url),
            "max_redirects: 100",
        );
        assert_eq!(
            run(&format!("$r = {call}\nprint($r.status)\n")).await,
            "200\n"
        );
    }
}

#[tokio::test]
async fn transport_failures_name_hop_and_errno() {
    // Bound but not listening: reserves the port without allowing a race for it.
    let reserved =
        socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None).unwrap();
    reserved
        .bind(
            &"127.0.0.1:0"
                .parse::<std::net::SocketAddr>()
                .unwrap()
                .into(),
        )
        .unwrap();
    let refused = format!(
        "http://{}/end",
        reserved.local_addr().unwrap().as_socket().unwrap()
    );
    let server = Fixture::new(refused.clone());
    for kind in [0, 1] {
        let call = request(
            kind,
            "GET",
            &format!("{}/target", server.url),
            "max_redirects: 1",
        );
        assert_failure(&call, "HTTP_CONNECT", &refused, 0).await;
        assert_eq!(
            run(&format!("$r = {call}\nprint($r.os_errno)\n")).await,
            format!("{}\n", libc::ECONNREFUSED)
        );
    }
    for url in [&refused, &format!("{}/target", server.url)] {
        let call = request(2, "GET", url, "max_redirects: 1");
        assert_failure(&call, "HTTP_CONNECT", &refused, 0).await;
        assert_eq!(
            run(&format!("$r = {call}\nprint($r.os_errno)\n")).await,
            format!("{}\n", libc::ECONNREFUSED)
        );
    }
    for (opts, explicit) in [
        ("{timeout: 2}", false),
        ("{max_redirects: 1}", true),
        ("{idle_timeout: 1}", false),
        ("{max_redirects: 1, idle_timeout: 1}", true),
    ] {
        for url in [&refused, &format!("{}/target", server.url)] {
            let expected = if explicit { refused.as_str() } else { "nil" };
            assert_eq!(run(&format!("$r = http_get(\"{url}\", {opts})\nprint($r.status)\nprint($r.os_errno)\nprint($r.failed_url)\nprint(contains(keys($r), \"failed_url\"))\n")).await, format!("0\n{}\n{expected}\n{explicit}\n", libc::ECONNREFUSED));
        }
    }
}
