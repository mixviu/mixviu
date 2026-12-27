// SPDX-License-Identifier: MIT OR Apache-2.0

//! Files over a real socket, with a stand-in blobd.

use super::*;
use crate::mailstore::account_id_to_setid;
use crate::runtime::{BuiltMaild, RuntimeOpts, build_runtime};
use reqwest::{Client, Method, RequestBuilder, Response};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub(crate) struct Server {
    pub built: BuiltMaild,
    pub files: Arc<Files>,
    pub stand: Arc<Stand>,
    pub at: std::net::SocketAddr,
    pub http: Client,
    root: tempfile::TempDir,
}

impl Server {
    pub async fn new() -> Self {
        Self::at(tempfile::tempdir().unwrap(), Stand::new()).await
    }

    /// maild as its settings make it, without a Bus.
    async fn build(root: &std::path::Path, files: bool) -> BuiltMaild {
        let path = |name| root.join(name).to_str().unwrap().to_owned();
        let config = crate::config::Config {
            files,
            database_path: path("db"),
            blob_dir: path("blobs"),
            mds_dir: path("mds"),
            spam_db_dir: Some(path("spam")),
            rule_stats_dir: Some(path("rules")),
            smtp_inbound: None,
            ..Default::default()
        };
        let opts = RuntimeOpts {
            enable_bus: false,
            disable_outbound_delivery: true,
            ..Default::default()
        };
        build_runtime(&config, opts).await.unwrap()
    }

    async fn at(root: tempfile::TempDir, stand: Arc<Stand>) -> Self {
        let built = Self::build(root.path(), true).await;
        let state = &built.app_state;
        // The setting did this much. There is no Bus here, so the stand-in
        // takes over.
        assert!(state.mailstore.files().is_some());
        let (files, worker) = Files::new(
            state.mailstore.mds().clone(),
            state.db.conn.clone(),
            stand.clone(),
            root.path().join("stage"),
        );
        files.clear_stage().unwrap();
        worker.spawn();
        state.mailstore.set_files(Some(files.clone()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let router = built.router.clone();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self {
            built,
            files,
            stand,
            at,
            http: Client::builder().no_proxy().build().unwrap(),
            root,
        }
    }

    pub fn account(&self, address: &str) -> i32 {
        self.built
            .app_state
            .db
            .conn
            .lock()
            .unwrap()
            .query_row(
                "INSERT INTO accounts(email,password) VALUES(?1,?2) RETURNING id",
                rusqlite::params![address, bcrypt::hash("secret", 4).unwrap()],
                |row| row.get(0),
            )
            .unwrap()
    }

    pub fn owner(&self, account: i32) -> String {
        let db = self.built.app_state.db.conn.lock().unwrap();
        let key: String = db
            .query_row(
                "SELECT chat_key FROM accounts WHERE id=?1",
                [account],
                |row| row.get(0),
            )
            .unwrap();
        owner(&key)
    }

    pub fn request(&self, method: Method, address: &str, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("http://{}{path}", self.at))
            .basic_auth(address, Some("secret"))
    }

    pub async fn upload(&self, account: i32, address: &str, name: &str, bytes: &[u8]) -> Response {
        self.request(
            Method::POST,
            address,
            &format!("/jmap/files/{account}?name={name}"),
        )
        .body(bytes.to_vec())
        .send()
        .await
        .unwrap()
    }

    /// One JMAP call as this person, and its answer.
    async fn call(&self, account: i32, address: &str, method: &str, mut args: Value) -> Value {
        args["accountId"] = json!(account.to_string());
        let request = json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail", CHAT],
            "methodCalls": [[method, args, "0"]],
        });
        let sent = self
            .request(Method::POST, address, "/jmap")
            .json(&request)
            .send();
        let answer: Value = sent.await.unwrap().json().await.unwrap();
        assert_eq!(answer["methodResponses"][0][0], method, "{answer}");
        answer["methodResponses"][0][1].clone()
    }

    /// Send one file to someone, without text.
    async fn send(&self, account: i32, address: &str, to: &str, blob: &str) -> Value {
        let line = json!({
            "to": to, "lineId": uuid::Uuid::new_v4(), "text": "",
            "files": [{"blob": blob, "name": "a.pdf"}],
        });
        let args = json!({"create": {"line": {CHAT: line}}});
        let answer = self.call(account, address, "Email/set", args).await;
        assert_eq!(answer["created"]["line"]["state"], "delivered", "{answer}");
        answer["created"]["line"].clone()
    }

    async fn download(&self, account: i32, address: &str, blob: &str) -> Response {
        self.request(
            Method::GET,
            address,
            &format!("/jmap/files/{account}/{blob}?name=a.pdf"),
        )
        .send()
        .await
        .unwrap()
    }

    fn needed(&self, account: i32) -> Vec<String> {
        let set = account_id_to_setid(account);
        table::needed(&self.files.mds, &set, self.files.now()).unwrap()
    }

    fn staged(&self) -> usize {
        std::fs::read_dir(self.root.path().join("stage"))
            .unwrap()
            .count()
    }
}

const ALICE: &str = "alice@example.com";
const BOB: &str = "bob@example.com";
const CHAT: &str = "https://mixviu.ai/jmap/chat";

async fn refusal(answer: Response) -> (u16, String, String) {
    let status = answer.status().as_u16();
    let body: Value = answer.json().await.unwrap();
    let text = |name: &str| body[name].as_str().unwrap().to_owned();
    (status, text("type"), text("description"))
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_answers_with_its_hash_and_keeps_one_row() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let bytes: Vec<u8> = (0..3_000_000u32).map(|n| (n % 251) as u8).collect();
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let answer = s
        .request(
            Method::POST,
            ALICE,
            &format!("/jmap/files/{alice}?name=caf%C3%A9%20%2B1.pdf"),
        )
        .header("content-type", "application/pdf")
        .body(bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 201);
    let first: Value = answer.json().await.unwrap();
    assert_eq!(first["blob"], format!("b3:{hash}"));
    assert_eq!(first["name"], "café +1.pdf");
    assert_eq!(first["type"], "application/pdf");
    assert_eq!(first["size"], 3_000_000);
    assert_eq!(std::fs::read(s.stand.path(&hash)).unwrap(), bytes);
    assert_eq!(s.stand.pins(&s.owner(alice)), std::slice::from_ref(&hash));
    assert_eq!(s.staged(), 0);

    tokio::time::sleep(Duration::from_millis(5)).await;
    let answer = s.upload(alice, ALICE, "again", &bytes).await;
    assert_eq!(answer.status(), 201);
    let second: Value = answer.json().await.unwrap();
    assert_eq!(second["blob"], first["blob"]);
    assert_eq!(second["type"], "application/octet-stream");
    assert!(second["expires"].as_str() > first["expires"].as_str());
    assert_eq!(s.needed(alice), [hash]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_is_refused_before_its_first_byte() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let bob = s.account("bob@example.com");
    let bytes = vec![7; 100_000];
    let to = format!("/jmap/files/{alice}?name=a");

    let answer = s
        .http
        .post(format!("http://{}{to}", s.at))
        .body("a")
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 401);
    let answer = s.upload(bob, ALICE, "a", &bytes).await;
    assert_eq!(refusal(answer).await.0, 404);
    for name in ["", "a%2Fb", "a%0Ab", &"x".repeat(256)] {
        let answer = s.upload(alice, ALICE, name, &bytes).await;
        assert_eq!(refusal(answer).await.0, 400, "{name}");
    }
    let stream = tokio_stream::once(Ok::<_, std::io::Error>(bytes.clone()));
    let answer = s
        .request(Method::POST, ALICE, &to)
        .body(reqwest::Body::wrap_stream(stream))
        .send()
        .await
        .unwrap();
    assert_eq!(refusal(answer).await.0, 411);

    s.stand.state.lock().unwrap().share = 99_999;
    let (status, kind, share) = refusal(s.upload(alice, ALICE, "a", &bytes).await).await;
    assert_eq!((status, kind.as_str()), (413, "overQuota"));
    s.stand.state.lock().unwrap().share = 1 << 40;
    // Twice the upload has to fit beside the spare space.
    *s.files.testing.free.lock().unwrap() = Some(256 * 1024 * 1024 + 199_999);
    let (status, kind, space) = refusal(s.upload(alice, ALICE, "a", &bytes).await).await;
    assert_eq!((status, kind.as_str()), (413, "tooLarge"));
    assert_ne!(share, space);
    assert!(!format!("{share}{space}").contains(|c: char| c.is_ascii_digit()));
    *s.files.testing.free.lock().unwrap() = None;

    s.stand.state.lock().unwrap().lane = "192.0.2.1:9000".into();
    assert_eq!(
        refusal(s.upload(alice, ALICE, "a", &bytes).await).await.0,
        503
    );
    s.stand.state.lock().unwrap().lane = String::new();
    s.stand.state.lock().unwrap().down = true;
    assert_eq!(
        refusal(s.upload(alice, ALICE, "a", &bytes).await).await.0,
        503
    );
    s.stand.state.lock().unwrap().down = false;

    assert!(
        !s.stand
            .state
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|call| call == "blob.put")
    );
    assert_eq!(s.staged(), 0);
    assert!(s.needed(alice).is_empty());
    assert_eq!(s.upload(alice, ALICE, "a", &bytes).await.status(), 201);
}

fn head(s: &Server, account: i32, length: usize) -> String {
    use base64::Engine;
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{ALICE}:secret"));
    format!(
        "POST /jmap/files/{account}?name=a HTTP/1.1\r\nHost: {}\r\nAuthorization: Basic {auth}\r\n\
         Content-Length: {length}\r\nConnection: close\r\n\r\n",
        s.at
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_reads_after_its_last_byte_still_gets_the_reason() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    s.stand.state.lock().unwrap().share = 1;
    // Far more than the socket buffers hold.
    let bytes = vec![7; 40_000_000];
    let good = head(&s, alice, bytes.len());
    let length = format!("Content-Length: {}", bytes.len());
    let (chunk, last) = (format!("{:x}\r\n", bytes.len()), "\r\n0\r\n\r\n");
    for (head, before, after, status, reason) in [
        (good.clone(), "", "", 413, "your share"),
        (good.replace("Basic ", "Basic x"), "", "", 401, "Sign in"),
        (head(&s, alice + 1, bytes.len()), "", "", 404, "no longer"),
        (good.replace("name=a", "name="), "", "", 400, "a name"),
        (
            good.replace(&length, "Transfer-Encoding: chunked"),
            chunk.as_str(),
            last,
            411,
            "Content-Length",
        ),
    ] {
        let mut socket = TcpStream::connect(s.at).await.unwrap();
        for part in [head.as_bytes(), before.as_bytes(), &bytes, after.as_bytes()] {
            let sent = socket.write_all(part).await;
            sent.unwrap_or_else(|err| panic!("{status}: {err}"));
        }
        let mut answer = String::new();
        socket.read_to_string(&mut answer).await.unwrap();
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status}")),
            "{answer}"
        );
        assert!(answer.contains(reason), "{answer}");
    }
}

/// The real limit is a minute, so this server has a shorter one.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_sender_is_cut_off_in_the_end() {
    let refuse = |body: axum::body::Body| async move {
        let limits = crate::files::http::Drain {
            bytes: u64::MAX,
            time: Duration::from_millis(500),
        };
        let answer = axum::response::IntoResponse::into_response("no");
        crate::files::http::refuse_upload(answer, body.into_data_stream(), limits)
    };
    let router = axum::Router::new().route("/", axum::routing::post(refuse));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut socket = TcpStream::connect(at).await.unwrap();
    let head = "POST / HTTP/1.1\r\nHost: example.com\r\nContent-Length: 1000000\r\n\r\n";
    socket.write_all(head.as_bytes()).await.unwrap();
    let started = std::time::Instant::now();
    // A byte now and then keeps every single wait short.
    while started.elapsed() < Duration::from_secs(10) {
        if socket.write_all(b"x").await.is_err() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let lasted = started.elapsed();
    assert!(lasted >= Duration::from_millis(400), "{lasted:?}");
    assert!(lasted < Duration::from_secs(5), "{lasted:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stranger_can_not_send_without_end() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let head = head(&s, alice, 1 << 40).replace("Basic ", "Basic x");
    let mut socket = TcpStream::connect(s.at).await.unwrap();
    socket.write_all(head.as_bytes()).await.unwrap();
    let piece = vec![7; 1 << 20];
    let mut sent = 0;
    while sent < 256 && socket.write_all(&piece).await.is_ok() {
        sent += 1;
    }
    // The limit is 64 MiB, and the socket buffers hold some more.
    assert!((64..256).contains(&sent), "{sent} MiB");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_that_breaks_off_leaves_nothing() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let mut socket = TcpStream::connect(s.at).await.unwrap();
    socket
        .write_all(head(&s, alice, 5_000_000).as_bytes())
        .await
        .unwrap();
    socket.write_all(&vec![7; 3_000_000]).await.unwrap();
    let staged = |wanted: usize| {
        let s = &s;
        async move {
            tokio::time::timeout(Duration::from_secs(10), async {
                while s.staged() != wanted {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        }
    };
    staged(1).await;
    drop(socket);
    staged(0).await;
    // The space it had asked for is free again just after the file is gone.
    within_ten_seconds(|| s.files.coming() == (0, 0)).await;
    assert!(s.needed(alice).is_empty());
    assert!(s.stand.pins(&s.owner(alice)).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn an_account_has_at_most_four_uploads_in_progress() {
    let s = Server::new().await;
    let (alice, bob) = (s.account(ALICE), s.account(BOB));
    let mut sockets = Vec::new();
    for _ in 0..4 {
        let mut socket = TcpStream::connect(s.at).await.unwrap();
        socket
            .write_all(head(&s, alice, 1000).as_bytes())
            .await
            .unwrap();
        sockets.push(socket);
    }
    within_ten_seconds(|| s.staged() == 4).await;
    let (status, kind, text) = refusal(s.upload(alice, ALICE, "a", b"a").await).await;
    assert_eq!((status, kind.as_str()), (429, "rateLimit"));
    assert!(text.contains("4 uploads in progress"), "{text}");
    // Someone else has their own four.
    assert_eq!(s.upload(bob, BOB, "a", b"a").await.status(), 201);
    sockets.pop();
    within_ten_seconds(|| s.files.coming().0 == 3).await;
    assert_eq!(s.upload(alice, ALICE, "a", b"a").await.status(), 201);
}

#[test]
fn a_slow_upload_reads_like_one() {
    let answer = axum::response::IntoResponse::into_response(FileError::Slow);
    assert_eq!(answer.status(), 408);
}

fn header(answer: &Response, name: &str) -> String {
    let value = answer.headers().get(name);
    value.map_or("", |value| value.to_str().unwrap()).to_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_has_a_length_its_hash_and_ranges() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let bytes: Vec<u8> = (0..1_000_000u32).map(|n| (n % 251) as u8).collect();
    let hash = blake3::hash(&bytes).to_hex().to_string();
    let to = format!("/jmap/files/{alice}?name=x.html");
    let sent = s
        .request(Method::POST, ALICE, &to)
        .header("content-type", "text/html");
    assert_eq!(sent.body(bytes.clone()).send().await.unwrap().status(), 201);

    let path = format!("/jmap/files/{alice}/b3:{hash}?name=caf%C3%A9%22.html");
    for method in [Method::GET, Method::HEAD] {
        let answer = s
            .request(method.clone(), ALICE, &path)
            .send()
            .await
            .unwrap();
        assert_eq!(answer.status(), 200);
        assert_eq!(header(&answer, "content-length"), "1000000");
        assert_eq!(header(&answer, "etag"), format!("\"{hash}\""));
        assert_eq!(header(&answer, "accept-ranges"), "bytes");
        assert_eq!(header(&answer, "cache-control"), "private, no-store");
        assert_eq!(header(&answer, "content-type"), "text/html");
        assert_eq!(header(&answer, "x-content-type-options"), "nosniff");
        assert_eq!(
            header(&answer, "content-disposition"),
            "attachment; filename*=UTF-8''caf%C3%A9%22.html"
        );
        let body = answer.bytes().await.unwrap();
        assert!(if method == Method::GET {
            body == bytes
        } else {
            body.is_empty()
        });
    }
    let part = |asked: &'static str, half_of: Option<String>| {
        let mut request = s.request(Method::GET, ALICE, &path).header("range", asked);
        if let Some(etag) = half_of {
            request = request.header("if-range", etag);
        }
        async move { request.send().await.unwrap() }
    };
    for (asked, start, end) in [
        ("bytes=0-0", 0, 0),
        ("bytes=999990-", 999_990, 999_999),
        ("bytes=-5", 999_995, 999_999),
        ("Bytes=0-0", 0, 0),
        ("bytes=300000-700000", 300_000, 700_000),
        ("bytes=10-99999999999", 10, 999_999),
        ("bytes=-99999999999", 0, 999_999),
    ] {
        let answer = part(asked, None).await;
        assert_eq!(answer.status(), 206, "{asked}");
        assert_eq!(
            header(&answer, "content-range"),
            format!("bytes {start}-{end}/1000000")
        );
        assert_eq!(answer.bytes().await.unwrap(), bytes[start..=end], "{asked}");
    }
    for asked in [
        "bytes=5-2",
        "bytes=0-1,5-6",
        "lines=0-1",
        "bytes=a-",
        "bytes=-",
    ] {
        assert_eq!(part(asked, None).await.status(), 200, "{asked}");
    }
    for asked in ["bytes=1000000-", "bytes=-0"] {
        let answer = part(asked, None).await;
        assert_eq!(answer.status(), 416, "{asked}");
        assert_eq!(header(&answer, "content-range"), "bytes */1000000");
    }
    let same = part("bytes=0-9", Some(format!("\"{hash}\""))).await;
    assert_eq!(same.status(), 206);
    let other = part("bytes=0-9", Some("\"other\"".into())).await;
    assert_eq!(other.status(), 200);
}

/// The whole answer, without the time.
async fn whole(answer: Response) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let status = answer.status().as_u16();
    let mut headers: Vec<_> = answer
        .headers()
        .iter()
        .filter(|(name, _)| *name != "date")
        .map(|(name, value)| (name.to_string(), value.to_str().unwrap().to_owned()))
        .collect();
    headers.sort();
    (status, headers, answer.bytes().await.unwrap().to_vec())
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_is_not_yours_reads_like_one_that_does_not_exist() {
    let s = Server::new().await;
    let (alice, bob) = (s.account(ALICE), s.account(BOB));
    let file: Value = s
        .upload(bob, BOB, "a", b"secret")
        .await
        .json()
        .await
        .unwrap();
    let blob = file["blob"].as_str().unwrap();
    let absent = whole(s.download(alice, ALICE, &blob_id(&"0".repeat(64))).await).await;
    assert_eq!(absent.0, 404);
    assert_eq!(whole(s.download(alice, ALICE, blob).await).await, absent);
    assert_eq!(whole(s.download(bob, ALICE, blob).await).await, absent);
    assert_eq!(whole(s.download(alice, ALICE, "b3:x").await).await, absent);
    // Not even whether blobd is there.
    s.stand.state.lock().unwrap().down = true;
    assert_eq!(whole(s.download(alice, ALICE, blob).await).await, absent);
    assert_eq!(refusal(s.download(bob, BOB, blob).await).await.0, 503);
    s.stand.state.lock().unwrap().down = false;

    let line = s.send(bob, BOB, ALICE, blob).await;
    assert_eq!(
        s.download(alice, ALICE, blob).await.bytes().await.unwrap(),
        "secret"
    );
    let args = json!({"chatId": line["chatId"], "after": 0});
    let page = s.call(alice, ALICE, "Chat/lines", args).await;
    let copy = &page["lines"][0]["id"];
    let gone = s
        .call(alice, ALICE, "Email/set", json!({"destroy": [copy]}))
        .await;
    assert_eq!(gone["destroyed"], json!([copy]), "{gone}");
    assert_eq!(whole(s.download(alice, ALICE, blob).await).await, absent);
    // The other person still has it.
    s.files.tidy().await;
    assert_eq!(
        s.download(bob, BOB, blob).await.bytes().await.unwrap(),
        "secret"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_people_upload_the_same_bytes_and_one_deletes() {
    let s = Server::new().await;
    let (alice, bob) = (s.account(ALICE), s.account(BOB));
    s.account("carol@example.com");
    let mut lines = Vec::new();
    for (account, address) in [(alice, ALICE), (bob, BOB)] {
        let file: Value = s
            .upload(account, address, "a", b"same")
            .await
            .json()
            .await
            .unwrap();
        let blob = file["blob"].as_str().unwrap().to_owned();
        let line = s.send(account, address, "carol@example.com", &blob).await;
        lines.push((blob, line));
    }
    assert_eq!(lines[0].0, lines[1].0);
    let blob = &lines[0].0;
    let hers = json!({"destroy": [lines[0].1["id"]]});
    s.call(alice, ALICE, "Email/set", hers).await;
    s.files.testing.pass(DAY);
    s.files.tidy().await;
    assert!(s.stand.pins(&s.owner(alice)).is_empty());
    assert_eq!(s.download(alice, ALICE, blob).await.status(), 404);
    assert_eq!(
        s.download(bob, BOB, blob).await.bytes().await.unwrap(),
        "same"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_download_never_follows_a_link_or_another_size() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let file: Value = s
        .upload(alice, ALICE, "a", b"bytes")
        .await
        .json()
        .await
        .unwrap();
    let blob = file["blob"].as_str().unwrap();
    let path = s.stand.path(&blob[3..]);
    let elsewhere = s.root.path().join("elsewhere");
    std::fs::write(&elsewhere, "bytes").unwrap();
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
    assert_eq!(refusal(s.download(alice, ALICE, blob).await).await.0, 503);
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, "more bytes").unwrap();
    assert_eq!(refusal(s.download(alice, ALICE, blob).await).await.0, 503);
    std::fs::write(&path, "bytes").unwrap();
    assert_eq!(s.download(alice, ALICE, blob).await.status(), 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_that_blobd_lost_is_gone_but_a_silent_blobd_is_not() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let file: Value = s
        .upload(alice, ALICE, "a", b"bytes")
        .await
        .json()
        .await
        .unwrap();
    let blob = file["blob"].as_str().unwrap();
    let absent = whole(s.download(alice, ALICE, &blob_id(&"0".repeat(64))).await).await;
    std::fs::remove_file(s.stand.path(&blob[3..])).unwrap();
    assert_eq!(whole(s.download(alice, ALICE, blob).await).await, absent);
    s.stand.state.lock().unwrap().down = true;
    assert_eq!(refusal(s.download(alice, ALICE, blob).await).await.0, 503);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_account_without_a_chat_key_has_no_files() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let blob = blob_id(&"0".repeat(64));
    let absent = whole(s.download(alice, ALICE, &blob).await).await;
    s.built
        .app_state
        .db
        .conn
        .lock()
        .unwrap()
        .execute("UPDATE accounts SET chat_key=NULL", [])
        .unwrap();
    assert_eq!(whole(s.download(alice, ALICE, &blob).await).await, absent);
    assert_eq!(whole(s.upload(alice, ALICE, "a", b"a").await).await, absent);
}

/// The file is cut short while the client reads it.
#[tokio::test(flavor = "multi_thread")]
async fn a_download_that_fails_half_way_does_not_look_whole() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    // Far more than the socket buffers hold.
    let bytes = vec![7; 40_000_000];
    let sent = s.upload(alice, ALICE, "a", &bytes).await;
    let file: Value = sent.json().await.unwrap();
    let blob = file["blob"].as_str().unwrap();
    let mut answer = s.download(alice, ALICE, blob).await;
    assert_eq!(answer.status(), 200);
    answer.chunk().await.unwrap().unwrap();
    let path = s.stand.path(&blob[3..]);
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_len(0).unwrap();
    let broken = loop {
        match answer.chunk().await {
            Ok(Some(_)) => {}
            Ok(None) => break false,
            Err(_) => break true,
        }
    };
    assert!(broken);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_malformed_name_or_path_has_the_usual_answers() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let file = blob_id(&"0".repeat(64));
    let ask = |method: Method, path: String| {
        let sent = s.request(method, ALICE, &path).body("a").send();
        async move { sent.await.unwrap() }
    };
    let absent = whole(s.download(alice, ALICE, &file).await).await;
    let mut bad = Vec::new();
    for (method, path) in [
        (Method::POST, format!("/jmap/files/{alice}?name=a&name=b")),
        (
            Method::GET,
            format!("/jmap/files/{alice}/{file}?name=a&name=b"),
        ),
    ] {
        let (status, kind, text) = refusal(ask(method, path).await).await;
        assert_eq!((status, kind.as_str()), (400, "invalidArguments"));
        bad.push(text);
    }
    assert_eq!(bad[0], bad[1]);
    for (method, path) in [
        (Method::POST, "/jmap/files/%ff?name=a".to_owned()),
        (Method::GET, format!("/jmap/files/%ff/{file}?name=a")),
        (Method::GET, format!("/jmap/files/{alice}/%ff?name=a")),
        (Method::GET, format!("/jmap/files/{alice}/%zz?name=a")),
    ] {
        assert_eq!(
            whole(ask(method, path.clone()).await).await,
            absent,
            "{path}"
        );
    }
    // This is odd but it is a name.
    let odd = ask(Method::POST, format!("/jmap/files/{alice}?name=%zz")).await;
    assert_eq!(odd.status(), 201);
    assert_eq!(odd.json::<Value>().await.unwrap()["name"], "%zz");
    // Someone who isn't signed in learns nothing about the path.
    let stranger = s
        .http
        .get(format!("http://{}/jmap/files/%ff/x", s.at))
        .send();
    assert_eq!(refusal(stranger.await.unwrap()).await.0, 401);
}

fn memory() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find_map(|line| line.strip_prefix("VmRSS:"));
    let kilobytes = line.unwrap().trim().trim_end_matches(" kB");
    kilobytes.parse::<u64>().unwrap() * 1024
}

/// Client and server share this process, so the limit holds for both together.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "writes 5 GiB, twice where the file system has no reflinks"]
async fn five_gibibytes_go_up_and_come_down_in_little_memory() {
    const SIZE: u64 = 5 << 30;
    // The temporary directory may be in memory. The build's own is not.
    let beside = std::env::current_exe().unwrap();
    let place = || tempfile::tempdir_in(beside.parent().unwrap()).unwrap();
    let s = Server::at(place(), Stand::at(place())).await;
    let alice = s.account(ALICE);
    let source = s.root.path().join("sparse");
    let file = std::fs::File::create(&source).unwrap();
    file.set_len(SIZE).unwrap();
    std::os::unix::fs::FileExt::write_all_at(&file, b"the end", SIZE - 7).unwrap();
    drop(file);
    s.upload(alice, ALICE, "small", b"warm up").await;

    let before = memory();
    let peak = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let sampled = peak.clone();
    let sampler = tokio::spawn(async move {
        loop {
            sampled.fetch_max(memory(), Ordering::Relaxed);
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });
    let started = std::time::Instant::now();
    let mut file = tokio::fs::File::open(&source).await.unwrap();
    let mut left = SIZE;
    let body = async_stream::try_stream! {
        while left > 0 {
            let mut piece = vec![0; left.min(256 * 1024) as usize];
            file.read_exact(&mut piece).await?;
            left -= piece.len() as u64;
            yield piece;
        }
    };
    let body: std::pin::Pin<
        Box<dyn tokio_stream::Stream<Item = std::io::Result<Vec<u8>>> + Send + Sync>,
    > = Box::pin(body);
    let answer = s
        .request(
            Method::POST,
            ALICE,
            &format!("/jmap/files/{alice}?name=big"),
        )
        .header("content-length", SIZE)
        .body(reqwest::Body::wrap_stream(body))
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 201);
    let up = started.elapsed();
    let file: Value = answer.json().await.unwrap();
    assert_eq!(file["size"], SIZE);

    let blob = file["blob"].as_str().unwrap();
    let path = format!("/jmap/files/{alice}/{blob}?name=big");
    let get = |asked: &str| {
        s.request(Method::GET, ALICE, &path)
            .header("range", asked)
            .send()
    };
    let last = get("bytes=5368709110-").await.unwrap();
    assert_eq!(last.status(), 206);
    assert_eq!(last.bytes().await.unwrap(), "\0\0\0the end");
    let mut all = get("bytes=0-").await.unwrap();
    assert_eq!(all.status(), 206);
    assert_eq!(header(&all, "content-length"), SIZE.to_string());
    let mut hash = blake3::Hasher::new();
    while let Some(piece) = all.chunk().await.unwrap() {
        hash.update(&piece);
    }
    sampler.abort();
    assert_eq!(blob_id(hash.finalize().to_hex().as_str()), blob);
    let more = peak.load(Ordering::Relaxed).saturating_sub(before);
    println!(
        "5 GiB up in {up:?}, both ways in {:?}, {} MB more memory at the peak",
        started.elapsed(),
        more / 1_000_000
    );
    assert!(more < 100_000_000, "{more} bytes");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_session_offers_files_only_while_they_work() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let session = || async {
        let sent = s.request(Method::GET, ALICE, "/.well-known/jmap").send();
        let mut session: Value = sent.await.unwrap().json().await.unwrap();
        let caps = &mut session["accounts"][alice.to_string()]["accountCapabilities"];
        let files = caps
            .as_object_mut()
            .unwrap()
            .remove("https://mixviu.ai/jmap/files");
        (session, files)
    };
    let (rest, files) = session().await;
    let base = &s.built.app_state.base_url;
    let expected = json!({
        "uploadUrl": format!("{base}/jmap/files/{{accountId}}?name={{name}}"),
        "downloadUrl": format!("{base}/jmap/files/{{accountId}}/{{blob}}?name={{name}}"),
        "maxFiles": 10,
    });
    assert_eq!(files, Some(expected));

    let page = || s.call(alice, ALICE, "Mailbox/get", json!({}));
    let mail = page().await;
    // blobd is away.
    s.stand.state.lock().unwrap().down = true;
    assert_eq!(session().await, (rest.clone(), None));
    assert_eq!(page().await, mail);
    s.stand.state.lock().unwrap().down = false;
    // blobd serves other nodes.
    s.stand.state.lock().unwrap().lane = "192.0.2.1:8450".into();
    assert_eq!(session().await, (rest.clone(), None));
    let (status, _, _) = refusal(s.upload(alice, ALICE, "a", b"a").await).await;
    assert_eq!(status, 503);
    s.stand.state.lock().unwrap().lane = String::new();
    assert!(session().await.1.is_some());
    // The setting is off.
    s.built.app_state.mailstore.set_files(None);
    assert_eq!(session().await, (rest, None));
    assert_eq!(page().await, mail);
}

/// Files were on once, and are off since a restart.
#[tokio::test(flavor = "multi_thread")]
async fn pins_are_given_back_also_when_files_are_off() {
    let never = tempfile::tempdir().unwrap();
    let store = Server::build(never.path(), false)
        .await
        .app_state
        .mailstore
        .clone();
    assert!(store.files().is_none() && store.file_pins().is_none());

    let s = Server::new().await;
    let (alice, bob) = (s.account(ALICE), s.account(BOB));
    let file: Value = s
        .upload(alice, ALICE, "a", b"bytes")
        .await
        .json()
        .await
        .unwrap();
    let blob = file["blob"].as_str().unwrap();
    let line = s.send(alice, ALICE, BOB, blob).await;
    // The setting did that much, and the stand-in takes over again.
    let store = Server::build(s.root.path(), false)
        .await
        .app_state
        .mailstore
        .clone();
    assert!(store.files().is_none() && store.file_pins().is_some());
    s.files.switch_off();
    assert_eq!(s.upload(alice, ALICE, "a", b"a").await.status(), 503);
    assert_eq!(s.download(alice, ALICE, blob).await.status(), 503);
    let session = s.request(Method::GET, ALICE, "/.well-known/jmap").send();
    let session = session.await.unwrap().text().await.unwrap();
    assert!(!session.contains("jmap/files"), "{session}");

    s.files.testing.pass(DAY);
    let hers = json!({"destroy": [line["id"]]});
    s.call(alice, ALICE, "Email/set", hers).await;
    within_ten_seconds(|| s.stand.pins(&s.owner(alice)).is_empty()).await;
    assert_eq!(s.stand.pins(&s.owner(bob)).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_are_unavailable_while_files_are_off() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    s.built.app_state.mailstore.set_files(None);
    let (status, kind, _) = refusal(s.upload(alice, ALICE, "a", b"a").await).await;
    assert_eq!((status, kind.as_str()), (503, "serverUnavailable"));
}
