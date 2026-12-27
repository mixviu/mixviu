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
        let root = tempfile::tempdir().unwrap();
        let path = |name| root.path().join(name).to_str().unwrap().to_owned();
        let config = crate::config::Config {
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
        let built = build_runtime(&config, opts).await.unwrap();
        let state = &built.app_state;
        let stand = Stand::new();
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
            .query_row("SELECT chat_key FROM accounts WHERE id=?1", [account], |row| row.get(0))
            .unwrap();
        owner(&key)
    }

    pub fn request(&self, method: Method, address: &str, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("http://{}{path}", self.at))
            .basic_auth(address, Some("secret"))
    }

    pub async fn upload(&self, account: i32, address: &str, name: &str, bytes: &[u8]) -> Response {
        self.request(Method::POST, address, &format!("/jmap/files/{account}?name={name}"))
            .body(bytes.to_vec())
            .send()
            .await
            .unwrap()
    }

    fn needed(&self, account: i32) -> Vec<String> {
        let set = account_id_to_setid(account);
        table::needed(&self.files.mds, &set, self.files.now()).unwrap()
    }

    fn staged(&self) -> usize {
        std::fs::read_dir(self.root.path().join("stage")).unwrap().count()
    }
}

const ALICE: &str = "alice@example.com";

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
        .request(Method::POST, ALICE, &format!("/jmap/files/{alice}?name=caf%C3%A9%20%2B1.pdf"))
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
    assert_eq!(s.stand.pins(&s.owner(alice)), [hash.clone()]);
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

    let answer = s.http.post(format!("http://{}{to}", s.at)).body("a").send().await.unwrap();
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
    assert_eq!(refusal(s.upload(alice, ALICE, "a", &bytes).await).await.0, 503);
    s.stand.state.lock().unwrap().lane = String::new();
    s.stand.state.lock().unwrap().down = true;
    assert_eq!(refusal(s.upload(alice, ALICE, "a", &bytes).await).await.0, 503);
    s.stand.state.lock().unwrap().down = false;

    assert!(!s.stand.state.lock().unwrap().calls.iter().any(|call| call == "blob.put"));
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
    let mut socket = TcpStream::connect(s.at).await.unwrap();
    socket.write_all(head(&s, alice, bytes.len()).as_bytes()).await.unwrap();
    socket.write_all(&bytes).await.unwrap();
    let mut answer = String::new();
    socket.read_to_string(&mut answer).await.unwrap();
    assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
    assert!(answer.contains("your share"), "{answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_upload_that_breaks_off_leaves_nothing() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    let mut socket = TcpStream::connect(s.at).await.unwrap();
    socket.write_all(head(&s, alice, 5_000_000).as_bytes()).await.unwrap();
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
    assert!(s.needed(alice).is_empty());
    assert!(s.stand.pins(&s.owner(alice)).is_empty());
    assert_eq!(s.files.coming.load(Ordering::Relaxed), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_are_unavailable_while_files_are_off() {
    let s = Server::new().await;
    let alice = s.account(ALICE);
    s.built.app_state.mailstore.set_files(None);
    let (status, kind, _) = refusal(s.upload(alice, ALICE, "a", b"a").await).await;
    assert_eq!((status, kind.as_str()), (503, "serverUnavailable"));
}
