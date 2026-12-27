use super::session_login_tests::synth_jmap_node_for_host;
use super::*;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, Request};
use axum::http::header;
use futures_util::stream::{self, Stream};
use http_body_util::BodyExt;
use hyper::body::Body as _;
use std::net::SocketAddr;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::{Duration, timeout};
use tower::ServiceExt;

const HOST: &str = "mail.example.com";
const UPLOAD: &str = "/jmap/files/account?name=dir%2Ffile%2Ebin";
const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const CHUNK: usize = 64 * 1024;
const SIZE: usize = 64 * 1024 * 1024;
const DEADLINE: Duration = Duration::from_secs(5);

fn download(colon: &str) -> String {
    format!("/jmap/files/account/b3{colon}{DIGEST}?name=dir%2Ffile%2Ebin")
}

async fn upstream(app: Router) -> (String, shutdown::AbortTask<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (url, shutdown::AbortTask(task))
}

fn webd(td: &TempDir, upstream: &str) -> Router {
    build_router(synth_jmap_node_for_host(td, Some(upstream), true, HOST))
}

async fn listen(app: Router) -> (String, shutdown::AbortTask<()>) {
    let (addr, task) = listen_with_tls(app, None).await;
    (format!("http://{addr}"), task)
}

async fn listen_with_tls(
    app: Router,
    tls: Option<tokio_rustls::TlsAcceptor>,
) -> (SocketAddr, shutdown::AbortTask<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = listener.local_addr().unwrap();
    let handler = Arc::new(WebdConnHandler {
        app,
        http2: tls.is_some(),
        shutdown: shutdown::Shutdown::default(),
    });
    let task = tokio::spawn(async move {
        while let Ok((socket, peer_addr)) = listener.accept().await {
            let handler = handler.clone();
            let tls = tls.clone();
            tokio::spawn(async move {
                let stream = match tls {
                    Some(tls) => AcceptedStream::Tls(Box::new(tls.accept(socket).await.unwrap())),
                    None => AcceptedStream::Tcp(socket),
                };
                handler
                    .handle(
                        stream,
                        ConnCtx {
                            listener_id: "test".into(),
                            local_addr,
                            peer_addr,
                            external: false,
                            sni: None,
                            tls: None,
                        },
                    )
                    .await;
            });
        }
    });
    (local_addr, shutdown::AbortTask(task))
}

async fn h2_browser(
    app: Router,
) -> (
    hyper::client::conn::http2::SendRequest<Body>,
    shutdown::AbortTask<()>,
    shutdown::AbortTask<Result<(), hyper::Error>>,
) {
    let cert = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let mut client = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    client.alpn_protocols = vec![b"h2".to_vec()];
    let mut server = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()).into(),
        )
        .unwrap();
    server.alpn_protocols = vec![b"h2".to_vec()];
    let (addr, listener) = listen_with_tls(app, Some(Arc::new(server).into())).await;
    let stream = tokio_rustls::TlsConnector::from(Arc::new(client))
        .connect(
            HOST.try_into().unwrap(),
            TcpStream::connect(addr).await.unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stream.get_ref().1.alpn_protocol(), Some(b"h2".as_slice()));
    let (client, connection) = hyper::client::conn::http2::handshake(
        hyper_util::rt::TokioExecutor::new(),
        hyper_util::rt::TokioIo::new(stream),
    )
    .await
    .unwrap();
    (
        client,
        listener,
        shutdown::AbortTask(tokio::spawn(connection)),
    )
}

fn browser() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(DEADLINE)
        .build()
        .unwrap()
}

// The first chunk has to reach the receiver before the producer yields the rest.
fn paced_data(release: oneshot::Receiver<()>) -> impl Stream<Item = Result<Bytes, std::io::Error>> {
    let chunk = Bytes::from(vec![b'x'; CHUNK]);
    stream::iter([Ok(chunk.clone())]).chain(
        stream::once(async move {
            release.await.unwrap();
            stream::iter((1..SIZE / CHUNK).map(move |_| Ok(chunk.clone())))
        })
        .flatten(),
    )
}

async fn receive_file(
    chunks: impl Stream<Item = Result<Bytes, impl std::fmt::Debug>>,
    release: oneshot::Sender<()>,
) {
    tokio::pin!(chunks);
    let first = chunks.next().await.unwrap().unwrap();
    assert!(!first.is_empty());
    assert!(first.iter().all(|&byte| byte == b'x'));
    release.send(()).unwrap();
    let mut size = first.len();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.unwrap();
        assert!(chunk.iter().all(|&byte| byte == b'x'));
        size += chunk.len();
    }
    assert_eq!(size, SIZE);
}

async fn paced_upload() -> (String, shutdown::AbortTask<()>, oneshot::Receiver<()>) {
    let (release, wait) = oneshot::channel();
    let release = Arc::new(std::sync::Mutex::new(Some(release)));
    let (base, task) = upstream(Router::new().fallback(move |req: Request| async move {
        assert_eq!(req.method(), "POST");
        assert_eq!(req.uri(), UPLOAD);
        assert_eq!(req.headers()[header::CONTENT_LENGTH], SIZE.to_string());
        assert!(!req.headers().contains_key(header::TRANSFER_ENCODING));
        let release = release.lock().unwrap().take().unwrap();
        receive_file(req.into_body().into_data_stream(), release).await;
        (StatusCode::CREATED, "stored")
    }))
    .await;
    (base, task, wait)
}

#[tokio::test]
async fn upload_streams_64_mib_before_eof() {
    let (base, _upstream, wait) = paced_upload().await;
    let td = TempDir::new().unwrap();
    let (url, _webd) = listen(webd(&td, &base)).await;
    let response = browser()
        .post(format!("{url}{UPLOAD}"))
        .header(header::HOST, HOST)
        .header(header::CONTENT_LENGTH, SIZE)
        .body(reqwest::Body::wrap_stream(paced_data(wait)))
        .send()
        .await
        .expect("maild must read the first chunk before the upload can finish");
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(response.text().await.unwrap(), "stored");
}

#[tokio::test]
async fn h2_upload_streams_64_mib_before_eof() {
    let (base, _upstream, wait) = paced_upload().await;
    let td = TempDir::new().unwrap();
    let (mut client, _webd, _connection) = h2_browser(webd(&td, &base)).await;
    let req = Request::builder()
        .method("POST")
        .uri(format!("https://{HOST}{UPLOAD}"))
        .header(header::CONTENT_LENGTH, SIZE)
        .body(Body::from_stream(paced_data(wait)))
        .unwrap();
    let response = timeout(DEADLINE, client.send_request(req))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.version(), axum::http::Version::HTTP_2);
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        "stored"
    );
}

async fn paced_download(path: String) -> (String, shutdown::AbortTask<()>, oneshot::Sender<()>) {
    let (release, wait) = oneshot::channel();
    let wait = Arc::new(std::sync::Mutex::new(Some(wait)));
    let (base, task) = upstream(Router::new().fallback(move |req: Request| async move {
        assert_eq!(req.method(), "GET");
        assert_eq!(req.uri().to_string(), path);
        let wait = wait.lock().unwrap().take().unwrap();
        (
            [(header::CONTENT_LENGTH, SIZE.to_string())],
            Body::from_stream(paced_data(wait)),
        )
    }))
    .await;
    (base, task, release)
}

async fn check_download(path: String) {
    let (base, _upstream, release) = paced_download(path.clone()).await;
    let td = TempDir::new().unwrap();
    let (url, _webd) = listen(webd(&td, &base)).await;
    let response = browser()
        .get(format!("{url}{path}"))
        .header(header::HOST, HOST)
        .send()
        .await
        .expect("webd must return headers before maild finishes the download");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_LENGTH], SIZE.to_string());
    receive_file(response.bytes_stream(), release).await;
}

#[tokio::test]
async fn download_streams_64_mib_before_eof() {
    check_download(download(":")).await;
}

#[tokio::test]
async fn percent_encoded_digest_streams_before_eof() {
    let path = format!("/jmap/files/account/b3:{}%66?name=file", &DIGEST[..63]);
    check_download(path).await;
}

#[tokio::test]
async fn h2_download_streams_64_mib_before_eof() {
    let path = download(":");
    let (base, _upstream, release) = paced_download(path.clone()).await;
    let td = TempDir::new().unwrap();
    let (mut client, _webd, _connection) = h2_browser(webd(&td, &base)).await;
    let req = Request::builder()
        .uri(format!("https://{HOST}{path}"))
        .body(Body::empty())
        .unwrap();
    timeout(DEADLINE, async {
        let response = client.send_request(req).await.unwrap();
        assert_eq!(response.version(), axum::http::Version::HTTP_2);
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CONTENT_LENGTH], SIZE.to_string());
        receive_file(response.into_body().into_data_stream(), release).await;
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn upload_can_return_413_before_eof_and_411_without_length() {
    let (base, _upstream) = upstream(Router::new().fallback(|req: Request| async move {
        assert_eq!(req.method(), "POST");
        assert_eq!(req.uri(), UPLOAD);
        if let Some(length) = req.headers().get(header::CONTENT_LENGTH) {
            assert_eq!(length, "1073741824");
            let first = req
                .into_body()
                .into_data_stream()
                .next()
                .await
                .unwrap()
                .unwrap();
            assert_eq!(first, "started");
            (StatusCode::PAYLOAD_TOO_LARGE, "over quota")
        } else {
            (StatusCode::LENGTH_REQUIRED, "length required")
        }
    }))
    .await;
    let td = TempDir::new().unwrap();
    let (url, _webd) = listen(webd(&td, &base)).await;
    let client = browser();
    for (length, status, message) in [
        (
            Some("1073741824"),
            StatusCode::PAYLOAD_TOO_LARGE,
            "over quota",
        ),
        (None, StatusCode::LENGTH_REQUIRED, "length required"),
    ] {
        let mut request = client
            .post(format!("{url}{UPLOAD}"))
            .header(header::HOST, HOST);
        if let Some(length) = length {
            request = request.header(header::CONTENT_LENGTH, length);
        }
        let partial = stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"started"))])
            .chain(stream::pending());
        let response = request
            .body(reqwest::Body::wrap_stream(partial))
            .send()
            .await
            .expect("maild's early response must reach the client before upload EOF");
        assert_eq!(response.status(), status);
        assert_eq!(response.text().await.unwrap(), message);
    }
}

type UploadHeaders = Arc<std::sync::Mutex<Vec<(SocketAddr, Option<axum::http::HeaderValue>)>>>;

async fn framing_upstream() -> (
    String,
    shutdown::AbortTask<()>,
    UploadHeaders,
    Arc<tokio::sync::Notify>,
) {
    let uploads = UploadHeaders::default();
    let observed = uploads.clone();
    let first_chunk = Arc::new(tokio::sync::Notify::new());
    let notify = first_chunk.clone();
    let app = Router::new()
        .route(
            "/jmap/files/{account}/{blob}",
            axum::routing::get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move {
                ([("x-upstream-peer", peer.to_string())], "ordinary reply")
            }),
        )
        .route(
            "/jmap/files/{account}",
            axum::routing::post(
                move |ConnectInfo(peer): ConnectInfo<SocketAddr>, req: Request| async move {
                    let length = req.headers().get(header::CONTENT_LENGTH).cloned();
                    observed.lock().unwrap().push((peer, length.clone()));
                    let mut data = req.into_body().into_data_stream();
                    while let Some(chunk) = data.next().await {
                        if chunk.is_err() {
                            return StatusCode::BAD_REQUEST;
                        }
                        notify.notify_one();
                    }
                    if length.is_some() {
                        StatusCode::CREATED
                    } else {
                        StatusCode::LENGTH_REQUIRED
                    }
                },
            ),
        );
    let (base, task) = upstream(app).await;
    (base, task, uploads, first_chunk)
}

fn assert_upstream_not_reused(headers: &HeaderMap, uploads: &UploadHeaders) {
    let peer = headers["x-upstream-peer"]
        .to_str()
        .unwrap()
        .parse::<SocketAddr>()
        .unwrap();
    let uploads = uploads.lock().unwrap();
    assert!(uploads.iter().all(|&(upload_peer, _)| upload_peer != peer));
    eprintln!(
        "{} upload(s) reached the upstream; the follow-up had its own reply",
        uploads.len()
    );
}

async fn check_h2_upload_length(declared: u64) {
    let (base, _upstream, uploads, _) = framing_upstream().await;
    let td = TempDir::new().unwrap();
    let (mut client, _webd, _connection) = h2_browser(webd(&td, &base)).await;
    timeout(DEADLINE, async {
        let upload = Request::builder()
            .method("POST")
            .uri(format!("https://{HOST}{UPLOAD}"))
            .header(header::CONTENT_LENGTH, declared)
            .body(Body::from_stream(stream::iter([Ok::<_, std::io::Error>(
                Bytes::from_static(b"data"),
            )])))
            .unwrap();
        let result = client.send_request(upload).await;
        eprintln!("HTTP/2 upload with length {declared} and four data bytes: {result:?}");
        if let Ok(response) = result {
            assert!(!response.status().is_success());
            let _ = response.into_body().collect().await;
        }
        let next = Request::builder()
            .uri(format!("https://{HOST}{}", download(":")))
            .body(Body::empty())
            .unwrap();
        let response = client.send_request(next).await.unwrap();
        assert_eq!(response.version(), axum::http::Version::HTTP_2);
        assert_eq!(response.status(), StatusCode::OK);
        assert_upstream_not_reused(response.headers(), &uploads);
        assert_eq!(
            response.into_body().collect().await.unwrap().to_bytes(),
            "ordinary reply"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn h2_upload_rejects_more_than_content_length() {
    check_h2_upload_length(3).await;
}

#[tokio::test]
async fn h2_upload_rejects_less_than_content_length() {
    check_h2_upload_length(5).await;
}

#[tokio::test]
async fn h1_chunked_upload_with_content_length_keeps_pool_in_sync() {
    let (base, _upstream, uploads, _) = framing_upstream().await;
    let td = TempDir::new().unwrap();
    let (addr, _webd) = listen_with_tls(webd(&td, &base), None).await;
    let client = browser();
    timeout(DEADLINE, async {
        for framing in [
            "Transfer-Encoding: chunked\r\nContent-Length: 4\r\n",
            "Content-Length: 4\r\nTransfer-Encoding: chunked\r\n",
        ] {
            let mut socket = TcpStream::connect(addr).await.unwrap();
            socket.write_all(format!(
                "POST {UPLOAD} HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n{framing}\r\n4\r\ndata\r\n0\r\n\r\n"
            ).as_bytes()).await.unwrap();
            let mut reply = String::new();
            socket.read_to_string(&mut reply).await.unwrap();
            let status = reply.split_ascii_whitespace().nth(1).unwrap();
            eprintln!("HTTP/1.1 upload with both framing headers: {status}");
            assert!(matches!(status, "400" | "411"), "{reply}");

            let reply = client.get(format!("http://{addr}{}", download(":")))
                .header(header::HOST, HOST).send().await.unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            assert_eq!(reply.text().await.unwrap(), "ordinary reply");
        }
        assert!(uploads.lock().unwrap().iter().all(|(_, length)| length.is_none()));
    }).await.unwrap();
}

#[tokio::test]
async fn file_upload_checks_for_data_after_the_declared_length() {
    let (base, _upstream, uploads, first_chunk) = framing_upstream().await;
    let td = TempDir::new().unwrap();
    let app = webd(&td, &base);
    // Supply separate body chunks at the handler boundary to test the proxy's own check.
    let body = stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(b"da"))])
        .chain(stream::once(async move {
            first_chunk.notified().await;
            Ok(Bytes::from_static(b"ta"))
        }))
        .chain(stream::iter([Ok(Bytes::from_static(b"x"))]));
    let req = Request::builder()
        .method("POST")
        .uri(UPLOAD)
        .header(header::HOST, HOST)
        .header(header::CONTENT_LENGTH, 4)
        .body(Body::from_stream(body))
        .unwrap();
    let response = timeout(DEADLINE, app.clone().oneshot(req))
        .await
        .unwrap()
        .unwrap();
    assert!(!response.status().is_success());
    assert_eq!(uploads.lock().unwrap().len(), 1);
    let req = Request::builder()
        .uri(download(":"))
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_upstream_not_reused(response.headers(), &uploads);
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        "ordinary reply"
    );
}

#[tokio::test]
async fn a_body_passes_only_at_its_declared_length() {
    async fn passed(parts: &[&'static str], declared: Option<u64>) -> (String, bool) {
        let parts: Vec<_> = parts
            .iter()
            .map(|part| Ok::<_, std::io::Error>(Bytes::from_static(part.as_bytes())))
            .collect();
        let mut out = String::new();
        let mut body = std::pin::pin!(exact_length(stream::iter(parts), declared));
        while let Some(chunk) = body.next().await {
            let Ok(chunk) = chunk else {
                assert!(body.next().await.is_none());
                return (out, false);
            };
            out.push_str(std::str::from_utf8(&chunk).unwrap());
        }
        (out, true)
    }
    for (parts, declared, out, whole) in [
        (&["da", "ta"][..], Some(4), "data", true),
        (&["da", "ta", ""], Some(4), "data", true),
        (&["da", "ta"], None, "data", true),
        (&[], Some(0), "", true),
        (&["da", "ta"], Some(5), "data", false),
        (&[], Some(1), "", false),
        // The piece that completes the length is held until the body ends.
        (&["da", "ta", "x"], Some(4), "da", false),
        (&["da", "ta"], Some(3), "da", false),
        (&["x"], Some(0), "", false),
    ] {
        let result = passed(parts, declared).await;
        assert_eq!(result, (out.to_owned(), whole), "{parts:?} {declared:?}");
    }
}

#[tokio::test]
async fn file_upload_discards_length_if_both_headers_reach_the_proxy() {
    let (base, _upstream, uploads, _) = framing_upstream().await;
    let td = TempDir::new().unwrap();
    let app = webd(&td, &base);
    let req = Request::builder()
        .method("POST")
        .uri(UPLOAD)
        .header(header::HOST, HOST)
        .header(header::TRANSFER_ENCODING, "chunked")
        .header(header::CONTENT_LENGTH, 4)
        .body(Body::from("data"))
        .unwrap();
    let response = timeout(DEADLINE, app.clone().oneshot(req))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::LENGTH_REQUIRED);
    assert!(matches!(uploads.lock().unwrap().as_slice(), [(_, None)]));
}

#[tokio::test]
async fn file_download_preserves_gzip_representation() {
    // gzip -n of "compressed file\n".
    const GZIP: &[u8] = &[
        0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x4b, 0xce, 0xcf, 0x2d, 0x28,
        0x4a, 0x2d, 0x2e, 0x4e, 0x4d, 0x51, 0x48, 0xcb, 0xcc, 0x49, 0xe5, 0x02, 0x00, 0xf1, 0x2e,
        0x65, 0x5f, 0x10, 0x00, 0x00, 0x00,
    ];
    let (base, _upstream) = upstream(Router::new().fallback(|| async {
        (
            [
                (header::CONTENT_ENCODING, "gzip"),
                (header::CONTENT_TYPE, "application/gzip"),
            ],
            GZIP,
        )
    }))
    .await;
    let td = TempDir::new().unwrap();
    let app = webd(&td, &base);
    let req = Request::builder()
        .uri(download(":"))
        .header(header::HOST, HOST)
        .body(Body::empty())
        .unwrap();
    let response = app.oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response
            .headers()
            .get(header::CONTENT_ENCODING)
            .map(|value| value.to_str().unwrap()),
        Some("gzip")
    );
    assert_eq!(
        response.headers()[header::CONTENT_LENGTH],
        GZIP.len().to_string()
    );
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        GZIP
    );
}

#[tokio::test]
async fn range_head_and_statuses_keep_upstream_headers() {
    let (base, _upstream) = upstream(Router::new().fallback(|req: Request| async move {
        assert_eq!(req.uri().to_string(), download("%3A"));
        let headers = req.headers();
        assert_eq!(headers[header::IF_RANGE], "\"tag\"");
        let (status, content_range, length, body) = match headers[header::RANGE].to_str().unwrap() {
            "bytes=2-4" => (StatusCode::PARTIAL_CONTENT, "bytes 2-4/10", "3", "234"),
            "bytes=20-" => (StatusCode::RANGE_NOT_SATISFIABLE, "bytes */10", "0", ""),
            "bytes=0-" => match headers[header::IF_NONE_MATCH].to_str().unwrap() {
                "\"tag\"" => (StatusCode::NOT_MODIFIED, "", "10", ""),
                "\"busy\"" => (StatusCode::TOO_MANY_REQUESTS, "", "0", ""),
                "\"offline\"" => (StatusCode::SERVICE_UNAVAILABLE, "", "0", ""),
                _ => panic!("unexpected conditional request"),
            },
            _ => panic!("unexpected range"),
        };
        let body = match (req.method(), status) {
            // Give Hyper an unknown size hint so it writes the representation
            // length header on the bodyless 304.
            (_, StatusCode::NOT_MODIFIED) => {
                Body::from_stream(stream::empty::<Result<Bytes, std::io::Error>>())
            }
            (&axum::http::Method::HEAD, _) => Body::empty(),
            _ => Body::from(body),
        };
        let mut response = (
            status,
            [
                (header::CONTENT_LENGTH, length),
                (header::ETAG, "\"tag\""),
                (header::ACCEPT_RANGES, "bytes"),
            ],
            body,
        )
            .into_response();
        if !content_range.is_empty() {
            response
                .headers_mut()
                .insert(header::CONTENT_RANGE, content_range.parse().unwrap());
        }
        response
    }))
    .await;
    let td = TempDir::new().unwrap();
    let (url, _webd) = listen(webd(&td, &base)).await;
    let client = browser();
    for (method, range, etag, status, length, content_range, body) in [
        (
            "GET",
            "bytes=2-4",
            "\"old\"",
            206,
            "3",
            Some("bytes 2-4/10"),
            "234",
        ),
        (
            "HEAD",
            "bytes=2-4",
            "\"old\"",
            206,
            "3",
            Some("bytes 2-4/10"),
            "",
        ),
        ("GET", "bytes=0-", "\"tag\"", 304, "10", None, ""),
        (
            "GET",
            "bytes=20-",
            "\"old\"",
            416,
            "0",
            Some("bytes */10"),
            "",
        ),
        ("GET", "bytes=0-", "\"busy\"", 429, "0", None, ""),
        ("GET", "bytes=0-", "\"offline\"", 503, "0", None, ""),
    ] {
        let response = client
            .request(method.parse().unwrap(), format!("{url}{}", download("%3A")))
            .header(header::HOST, HOST)
            .header(header::RANGE, range)
            .header(header::IF_RANGE, "\"tag\"")
            .header(header::IF_NONE_MATCH, etag)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), status, "{method} {range}");
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_LENGTH)
                .map(|h| h.to_str().unwrap()),
            Some(length),
            "{method} {status}"
        );
        assert_eq!(response.headers()[header::ETAG], "\"tag\"");
        assert_eq!(response.headers()[header::ACCEPT_RANGES], "bytes");
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_RANGE)
                .map(|h| h.to_str().unwrap()),
            content_range
        );
        assert_eq!(response.text().await.unwrap(), body);
    }
}

#[tokio::test]
async fn near_misses_remain_buffered_and_unsafe_paths_are_rejected() {
    let (base, _upstream) = upstream(Router::new().fallback(|| async { "buffered" })).await;
    let td = TempDir::new().unwrap();
    let app = webd(&td, &base);
    let valid_download = download(":");
    let blob_path = valid_download.split('?').next().unwrap();
    for (method, path) in [
        ("POST", "/jmap/filesX/account"),
        ("POST", "/jmap/files/account/"),
        ("POST", blob_path),
        ("PUT", "/jmap/files/account"),
        ("GET", "/jmap/files/account"),
        ("GET", "/jmap/files//b3:invalid"),
        ("GET", "/jmap/files/account/"),
        ("GET", &format!("{blob_path}/extra")),
        ("DELETE", blob_path),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK, "{method} {path}");
        assert_eq!(
            response.body().size_hint().exact(),
            Some(8),
            "{method} {path}"
        );
    }
    for segment in [".", "..", "a%2Eb", "a%2fb", "a%5Cb"] {
        for (method, path) in [
            ("POST", format!("/jmap/files/{segment}")),
            ("GET", format!("/jmap/files/{segment}/b3%3A{DIGEST}")),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(&path)
                .header(header::HOST, HOST)
                .body(Body::empty())
                .unwrap();
            let response = timeout(DEADLINE, app.clone().oneshot(req))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "{method} {path}"
            );
        }
    }
}
