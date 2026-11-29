#![cfg(feature = "http")]

use mix::evaluator::{Evaluator, SharedBuf};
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
            while !flag.load(Ordering::Relaxed) {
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
                    let n = stream.read(&mut buf).unwrap();
                    assert_ne!(n, 0);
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
                let (status, location) = if let Some(code) = path.strip_prefix("/r") {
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
                write!(stream, "HTTP/1.1 {status} Fixture\r\n{location}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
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
        self.task.take().unwrap().join().unwrap();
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

#[tokio::test]
async fn explicit_limits_and_default_budget() {
    let server = Fixture::new(String::new());
    for idle in ["", ", idle_timeout: 1"] {
        let opts = format!("{{max_redirects: 0{idle}}}");
        assert_eq!(run(&format!("$r = http_get(\"{}/chain2\", {opts})\nprint($r.status)\nprint($r.headers.location[0])\nprint($r.final_url)\n", server.url)).await,
            format!("301\n/chain1\n{}/chain2\n", server.url));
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
    for value in ["-1", "0.5", "true", "\"1\""] {
        assert_eq!(run(&format!("try\n $r = http_get(\"{}/end\", {{max_redirects: {value}}})\n print(\"accepted\")\ncatch $m\n print(\"refused\")\nend\n", server.url)).await, "refused\n");
    }
}

#[cfg(feature = "ws")]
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
    for (opts, explicit) in [
        ("{timeout: 2}", false),
        ("{max_redirects: 1}", true),
        ("{idle_timeout: 1}", false),
        ("{max_redirects: 1, idle_timeout: 1}", true),
    ] {
        for url in [&refused, &format!("{}/target", server.url)] {
            let expected = if explicit { refused.as_str() } else { "nil" };
            assert_eq!(run(&format!("$r = http_get(\"{url}\", {opts})\nprint($r.status)\nprint($r.os_errno)\nprint($r.failed_url)\nprint(contains(keys($r), \"failed_url\"))\n")).await, format!("0\n111\n{expected}\n{explicit}\n"));
        }
    }
}
