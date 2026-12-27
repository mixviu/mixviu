use super::session_login_tests::synth_jmap_node_for_host;
use super::*;
use axum::body::Bytes;
use axum::extract::Request;
use axum::http::header;
use futures_util::stream::{self, Stream};
use hyper::body::Body as _;
use tempfile::TempDir;
use tokio::net::TcpListener;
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
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, shutdown::AbortTask(task))
}

fn webd(td: &TempDir, upstream: &str) -> Router {
    build_router(synth_jmap_node_for_host(td, Some(upstream), true, HOST))
}

async fn listen(app: Router) -> (String, shutdown::AbortTask<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = listener.local_addr().unwrap();
    let handler = Arc::new(WebdConnHandler {
        app,
        http2: false,
        shutdown: shutdown::Shutdown::default(),
    });
    let task = tokio::spawn(async move {
        while let Ok((socket, peer_addr)) = listener.accept().await {
            let handler = handler.clone();
            tokio::spawn(async move {
                handler
                    .handle(
                        AcceptedStream::Tcp(socket),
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
    (format!("http://{local_addr}"), shutdown::AbortTask(task))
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

#[tokio::test]
async fn upload_streams_64_mib_before_eof() {
    let (release, wait) = oneshot::channel();
    let release = Arc::new(std::sync::Mutex::new(Some(release)));
    let (base, _upstream) = upstream(Router::new().fallback(move |req: Request| async move {
        assert_eq!(req.method(), "POST");
        assert_eq!(req.uri(), UPLOAD);
        assert_eq!(req.headers()[header::CONTENT_LENGTH], SIZE.to_string());
        assert!(!req.headers().contains_key(header::TRANSFER_ENCODING));
        let release = release.lock().unwrap().take().unwrap();
        receive_file(req.into_body().into_data_stream(), release).await;
        (StatusCode::CREATED, "stored")
    }))
    .await;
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
async fn download_streams_64_mib_before_eof() {
    let (release, wait) = oneshot::channel();
    let wait = Arc::new(std::sync::Mutex::new(Some(wait)));
    let (base, _upstream) = upstream(Router::new().fallback(move |req: Request| async move {
        assert_eq!(req.method(), "GET");
        assert_eq!(req.uri().to_string(), download(":"));
        let wait = wait.lock().unwrap().take().unwrap();
        (
            [(header::CONTENT_LENGTH, SIZE.to_string())],
            Body::from_stream(paced_data(wait)),
        )
    }))
    .await;
    let td = TempDir::new().unwrap();
    let (url, _webd) = listen(webd(&td, &base)).await;
    let response = browser()
        .get(format!("{url}{}", download(":")))
        .header(header::HOST, HOST)
        .send()
        .await
        .expect("webd must return headers before maild finishes the download");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_LENGTH], SIZE.to_string());
    receive_file(response.bytes_stream(), release).await;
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
        ("GET", "/jmap/files/account/b3:invalid"),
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
