use super::session_login_tests::{synth_jmap_node, synth_jmap_node_with};
use super::*;
use axum::body::{Bytes, to_bytes};
use axum::extract::Request;
use axum::http::header;
use http_body_util::BodyExt;
use tempfile::TempDir;
use tokio::sync::oneshot;
use tokio::time::{Duration, timeout};
use tower::ServiceExt;

fn serve_upstream(listener: tokio::net::TcpListener, app: Router) {
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
}

async fn upstream(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    serve_upstream(listener, app);
    base
}

fn request(method: &str, path: &str) -> axum::http::request::Builder {
    axum::http::Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, "pim.example")
}

#[tokio::test]
async fn propfind_forwards_dav_headers_and_multistatus() {
    let base = upstream(Router::new().fallback(|req: Request| async move {
        assert_eq!(req.method(), "PROPFIND");
        assert_eq!(req.uri(), "/dav/?test=one");
        for (name, value) in [
            ("authorization", "Basic dGVzdDp0ZXN0"),
            ("depth", "1"),
            ("if", "(<opaquelocktoken:test>)"),
            ("if-match", "\"old\""),
            ("if-none-match", "\"other\""),
            ("prefer", "return=minimal"),
            ("brief", "t"),
            ("content-type", "application/xml"),
            ("content-length", "11"),
        ] {
            assert_eq!(req.headers()[name], value);
        }
        assert!(!req.headers().contains_key(header::COOKIE));
        assert!(!req.headers().contains_key("x-private"));
        assert_eq!(to_bytes(req.into_body(), 64).await.unwrap(), "<propfind/>");
        (
            StatusCode::MULTI_STATUS,
            [
                ("dav", "1, calendar-access"),
                ("etag", "\"current\""),
                ("allow", "OPTIONS, PROPFIND"),
                ("content-type", "application/xml"),
            ],
            "<multistatus/>",
        )
    }))
    .await;
    let td = TempDir::new().unwrap();
    let app = build_router(synth_jmap_node(&td, &base));
    let req = request("PROPFIND", "/dav/?test=one")
        .header("authorization", "Basic dGVzdDp0ZXN0")
        .header("depth", "1")
        .header("if", "(<opaquelocktoken:test>)")
        .header("if-match", "\"old\"")
        .header("if-none-match", "\"other\"")
        .header("prefer", "return=minimal")
        .header("brief", "t")
        .header("content-type", "application/xml")
        .header("content-length", "11")
        .header("cookie", "mix_session=private")
        .header("connection", "X-Private")
        .header("x-private", "hop by hop")
        .body(Body::from("<propfind/>"))
        .unwrap();
    let response = app.oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::MULTI_STATUS);
    assert_eq!(response.headers()["dav"], "1, calendar-access");
    assert_eq!(response.headers()["etag"], "\"current\"");
    assert_eq!(response.headers()["allow"], "OPTIONS, PROPFIND");
    assert_eq!(response.headers()["content-type"], "application/xml");
    assert_eq!(
        to_bytes(response.into_body(), 64).await.unwrap(),
        "<multistatus/>"
    );
}

#[tokio::test]
async fn discovery_redirects_pass_through_on_public_origin() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let absolute = format!("{base}/dav/");
    let stub = Router::new()
        .route(
            "/.well-known/carddav",
            axum::routing::get(move || async move {
                (
                    StatusCode::MOVED_PERMANENTLY,
                    [(header::LOCATION, absolute)],
                )
            }),
        )
        .route(
            "/.well-known/caldav",
            axum::routing::get(|| async {
                (StatusCode::MOVED_PERMANENTLY, [(header::LOCATION, "/dav/")])
            }),
        );
    serve_upstream(listener, stub);
    let td = TempDir::new().unwrap();
    let app = build_router(synth_jmap_node(&td, &base));
    for (path, location) in [
        ("/.well-known/carddav", "https://pim.example/dav/"),
        ("/.well-known/caldav", "/dav/"),
    ] {
        let req = request("GET", path).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY);
        assert_eq!(response.headers()[header::LOCATION], location);
    }
}

#[tokio::test]
async fn move_rewrites_destination_to_upstream_origin() {
    let base = upstream(Router::new().fallback(|req: Request| async move {
        assert_eq!(req.method(), "MOVE");
        assert_eq!(req.headers()["overwrite"], "F");
        let host = req.headers()[header::HOST].to_str().unwrap();
        let destination = format!("http://{host}/dav/new%20name.vcf?version=1");
        assert_eq!(req.headers()["destination"], destination.as_str());
        StatusCode::CREATED
    }))
    .await;
    let td = TempDir::new().unwrap();
    let app = build_router(synth_jmap_node(&td, &base));
    let req = request("MOVE", "/dav/old.vcf")
        .header(
            "destination",
            "https://PIM.example:443/dav/new%20name.vcf?version=1",
        )
        .header("overwrite", "F")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(req).await.unwrap().status(),
        StatusCode::CREATED
    );
}

#[tokio::test]
async fn dav_auth_challenge_passes_through() {
    let base = upstream(Router::new().fallback(|| async {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"maild\"")],
        )
    }))
    .await;
    let td = TempDir::new().unwrap();
    let app = build_router(synth_jmap_node(&td, &base));
    let response = app
        .oneshot(request("PROPFIND", "/dav").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        response.headers()[header::WWW_AUTHENTICATE],
        "Basic realm=\"maild\""
    );
}

#[tokio::test]
async fn report_streams_before_upstream_finishes() {
    let (finish, wait) = oneshot::channel();
    let wait = Arc::new(std::sync::Mutex::new(Some(wait)));
    let base = upstream(Router::new().fallback(move |req: Request| async move {
        let wait = wait.lock().unwrap().take().unwrap();
        assert_eq!(req.method(), "REPORT");
        assert_eq!(
            to_bytes(req.into_body(), 64).await.unwrap(),
            "<sync-collection/>"
        );
        let chunks = futures_util::stream::once(async {
            Ok::<_, std::io::Error>(Bytes::from_static(b"<multistatus>"))
        })
        .chain(futures_util::stream::once(async move {
            wait.await.unwrap();
            Ok(Bytes::from_static(b"</multistatus>"))
        }));
        (StatusCode::MULTI_STATUS, Body::from_stream(chunks))
    }))
    .await;
    let td = TempDir::new().unwrap();
    let app = build_router(synth_jmap_node(&td, &base));
    let req = request("REPORT", "/dav/contacts/")
        .body(Body::from("<sync-collection/>"))
        .unwrap();
    let response = timeout(Duration::from_secs(5), app.oneshot(req))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(response.status(), StatusCode::MULTI_STATUS);
    let mut body = response.into_body();
    let start = timeout(Duration::from_secs(5), body.frame())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(start.into_data().unwrap(), "<multistatus>");
    finish.send(()).unwrap();
    assert_eq!(to_bytes(body, 64).await.unwrap(), "</multistatus>");
}

#[tokio::test]
async fn dav_accepts_all_methods_and_takes_precedence_over_local_content() {
    let base = upstream(Router::new().fallback(|req: Request| async move {
        (
            StatusCode::NO_CONTENT,
            [("x-method", req.method().as_str().to_owned())],
        )
    }))
    .await;
    let td = TempDir::new().unwrap();
    let node = synth_jmap_node(&td, &base);
    write_local_dav_content(&node);
    let app = build_router(node);
    for method in [
        "OPTIONS",
        "PROPFIND",
        "PROPPATCH",
        "REPORT",
        "MKCOL",
        "MKCALENDAR",
        "PUT",
        "DELETE",
        "MOVE",
        "COPY",
        "GET",
        "HEAD",
        "POST",
        "DAV-EXTENSION",
    ] {
        for path in ["/dav/", "/dav/handler"] {
            let req = request(method, path).body(Body::empty()).unwrap();
            let response = app.clone().oneshot(req).await.unwrap();
            assert_eq!(response.status(), StatusCode::NO_CONTENT, "{method} {path}");
            assert_eq!(response.headers()["x-method"], method);
        }
    }
}

fn write_local_dav_content(node: &NodeState) {
    let vhost = node.vhost_for_host("pim.example").unwrap();
    std::fs::create_dir(vhost.www_dir.join("dav")).unwrap();
    std::fs::write(vhost.www_dir.join("dav/index.html"), "local file").unwrap();
    std::fs::write(
        vhost.www_dir.join("local.mix"),
        "return \"local handler\"\n",
    )
    .unwrap();
    node.handlers
        .store(Arc::new(mix_handler::HandlerTable::from_rows(vec![
            handlers_namespace::HandlerRow {
                route_id: "local-dav".into(),
                vhost_fqdn: "pim.example".into(),
                method: "GET".into(),
                path_pattern: "/dav/handler".into(),
                handler_kind: "mix".into(),
                handler_ref: "local.mix".into(),
                enabled: true,
                capabilities: vec![],
            },
        ])));
}

#[tokio::test(flavor = "multi_thread")]
async fn dav_without_upstream_keeps_existing_routes() {
    let td = TempDir::new().unwrap();
    let node = synth_jmap_node_with(&td, None, true);
    write_local_dav_content(&node);
    let app = build_router(node);
    for (method, path, status) in [
        ("GET", "/.well-known/carddav", StatusCode::NOT_FOUND),
        ("PROPFIND", "/dav/", StatusCode::METHOD_NOT_ALLOWED),
    ] {
        let req = request(method, path).body(Body::empty()).unwrap();
        assert_eq!(app.clone().oneshot(req).await.unwrap().status(), status);
    }
    for (path, text) in [("/dav/", "local file"), ("/dav/handler", "local handler")] {
        let req = request("GET", path).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(to_bytes(response.into_body(), 64).await.unwrap(), text);
    }
}

#[tokio::test]
async fn dav_guard_rejects_dot_segments_before_forwarding() {
    let td = TempDir::new().unwrap();
    let app = build_router(synth_jmap_node(&td, "http://127.0.0.1:0"));
    for path in ["/dav/../jmap", "/dav/%2e%2E/jmap", "/dav/a%2fb"] {
        let req = request("PROPFIND", path).body(Body::empty()).unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
}
