//! The byte lane: `GET/HEAD/PUT/POST /blob` on the node's mesh address.
//!
//! Bytes never ride a Bus frame — this listener is how they move between
//! nodes and in from user-side producers (capture, webd, Thunderbird).
//! Every fetch is verified by hash on arrival, so the lane needs no
//! integrity of its own: the BLAKE3 hash is the identity.
//!
//! **Bind proof, fail closed:** a lane is only ever constructed by
//! `main`, after [`prove_mesh_bind`] has proved the bind IP is a private
//! inner address (RFC 1918, RFC 6598 or an IPv6 ULA) and equals this
//! node's `mesh_addr` (from `node.conf.mix`, the same source noded uses).
//! Unspecified, loopback, link-local, multicast, broadcast and
//! non-private addresses are refused even when `mesh_addr` names them.
//! A refusal is exit 2 before any socket is opened.
//!
//! **Bounded v1 uploads:** uploads stream into mds staging under a
//! byte counter that aborts at the lane owner's remaining quota or the
//! total cap (413, staging deleted); an idle body (30 s) and the
//! concurrent-upload bound (`lane_max_uploads`, 503 beyond it, no
//! queue) bound the lane's resources. A dropped upload starts again —
//! v1 has no resume. `/blob/uploads` adds durable strict-offset sessions;
//! its HTTP adapter is in `lane_uploads.rs`, recovery in the store core.
//!
//! **Same-node writes:** under `lane_auth: local-writes` (the default)
//! every method but `GET` and `HEAD` is served only to a peer on the
//! lane's own bound address — a client on this node, such as maild or
//! webd. Any other peer gets 401 `ticket_required` from the request head
//! alone ([`refuse_remote_writes`]); it reaches a node with `blob.fetch`.

use std::io::{self, Read};
use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Path as AxumPath, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use axum::routing::{get, post};
use http_body_util::BodyExt;
use mds::blob;
use mds::types::BlobHash;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc};
use tokio_util::io::ReaderStream;
use tracing::{debug, info};

use crate::core::config::LaneAuth;
use crate::core::mime;
use crate::core::reference::Reference;
use crate::core::store::{PutOutcome, Store, StoreError};

#[path = "lane_uploads.rs"]
mod uploads;

/// Idle request-body timeout: no data frame for this long aborts the
/// upload (staging deleted) and answers 408.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Frames buffered between the async body pump and the blocking CAS
/// writer. Small on purpose: the bound is the backpressure law, not
/// throughput.
const PUMP_FRAMES: usize = 4;
/// Longest `X-Mix-Owner` accepted; longer (or empty) values fall
/// back to the peer-derived owner.
const MAX_OWNER_HEADER: usize = 128;

/// Why a streaming upload was aborted mid-body. Travels through the
/// pump channel inside an `io::Error` so the CAS writer's error path
/// (which deletes the staging file) runs before the handler maps it
/// back to a status code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaneAbort {
    /// The byte counter passed the owner/total cap.
    Cap,
    /// No body data for [`IDLE_TIMEOUT`].
    Idle,
    /// The upload's total deadline ([`Lane::upload_deadline`],
    /// `lane_upload_deadline_secs`) passed — a drip-feed client holds
    /// a permit and a quota reservation for at most this long (F8).
    Deadline,
}

impl std::fmt::Display for LaneAbort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cap => write!(f, "quota: upload exceeded the remaining cap mid-stream"),
            Self::Idle => write!(f, "request body idle for over 30s"),
            Self::Deadline => write!(
                f,
                "upload exceeded its total deadline (lane_upload_deadline_secs)"
            ),
        }
    }
}

impl std::error::Error for LaneAbort {}

fn abort_error(abort: LaneAbort) -> io::Error {
    io::Error::other(abort)
}

/// The address class a lane never binds, or `None` for a private inner
/// address: IPv4 RFC 1918 (`10/8`, `172.16/12`, `192.168/16`), RFC 6598
/// (`100.64/10`), or an IPv6 unique local address (`fc00::/7`). Anything
/// else is refused by class: the lane serves the inner network only, and
/// a lane on a globally routable address would be public exposure. An
/// IPv4-mapped IPv6 address is not a ULA, so it is refused as
/// non-private (fail closed; write the IPv4 form). `100.64/10` is shared
/// carrier-NAT space, allowed only because the bind must equal `mesh_addr`.
pub fn refused_class(ip: IpAddr) -> Option<&'static str> {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            if v4.is_unspecified() {
                Some("unspecified")
            } else if v4.is_loopback() {
                Some("loopback")
            } else if v4.is_link_local() {
                Some("link-local")
            } else if v4.is_multicast() {
                Some("multicast")
            } else if v4.is_broadcast() {
                Some("broadcast")
            } else if v4.is_private() || (a == 100 && (b & 0xc0) == 64) {
                None
            } else {
                Some("non-private")
            }
        }
        IpAddr::V6(v6) => {
            let first = v6.segments()[0];
            if v6.is_unspecified() {
                Some("unspecified")
            } else if v6.is_loopback() {
                Some("loopback")
            } else if (first & 0xffc0) == 0xfe80 {
                Some("link-local")
            } else if v6.is_multicast() {
                Some("multicast")
            } else if (first & 0xfe00) == 0xfc00 {
                None
            } else {
                Some("non-private")
            }
        }
    }
}

/// Fail-closed mesh bind proof. The bind IP must be:
///
/// - a private inner address ([`refused_class`] is `None`), checked
///   first and **even when `mesh_addr` names the same address** — a node
///   whose `mesh_addr` is loopback has no lane, it does not get a
///   loopback lane;
/// - this node's own `mesh_addr`, the one declared address (never
///   another interface the node happens to own).
///
/// An unparseable bind or `mesh_addr` fails closed — blobd proves it is
/// on the mesh address, it does not trust its own config.
pub fn prove_mesh_bind(bind: &str, mesh_addr: &str) -> Result<(), LaneBindError> {
    let bind_ip = match bind.parse::<SocketAddr>() {
        Ok(addr) => addr.ip(),
        Err(_) => return Err(LaneBindError::NotMesh),
    };
    if let Some(class) = refused_class(bind_ip) {
        return Err(LaneBindError::NotInner(class));
    }
    match mesh_addr.parse::<IpAddr>() {
        Ok(mesh) if bind_ip == mesh => Ok(()),
        _ => Err(LaneBindError::NotMesh),
    }
}

/// [`prove_mesh_bind`] as a yes/no.
pub fn bind_is_mesh(bind: &str, mesh_addr: &str) -> bool {
    prove_mesh_bind(bind, mesh_addr).is_ok()
}

/// Shared lane state: the store and the upload-admission semaphore.
/// Reads are unbounded (they cost one open file each); uploads hold a
/// permit for their whole body. `gets` counts served `GET`s (the
/// single-flight test asserts exactly one download per hash).
pub struct Lane {
    shutdown: crate::shutdown::Shutdown,
    store: Arc<Store>,
    uploads: Arc<Semaphore>,
    controls: Arc<Semaphore>,
    gets: AtomicU64,
    /// Total per-upload deadline (F8): the idle timeout bounds
    /// inter-frame gaps only, so this bounds the whole body.
    upload_deadline: Duration,
    auth: LaneAuth,
    /// The lane's bound address, the one peer address that may write
    /// under [`LaneAuth::LocalWrites`].
    own_ip: IpAddr,
}

impl Lane {
    fn new(
        store: Arc<Store>,
        max_uploads: usize,
        upload_deadline: Duration,
        auth: LaneAuth,
        own_ip: IpAddr,
    ) -> Self {
        Self {
            auth,
            own_ip,
            shutdown: crate::shutdown::Shutdown::default(),
            store,
            uploads: Arc::new(Semaphore::new(max_uploads)),
            controls: Arc::new(Semaphore::new(16)),
            gets: AtomicU64::new(0),
            upload_deadline,
        }
    }

    #[cfg(test)]
    pub(crate) fn gets(&self) -> u64 {
        self.gets.load(Ordering::Relaxed)
    }

    /// One line per write served under [`LaneAuth::LocalWrites`]: a
    /// same-node writer that sent no ticket.
    fn log_write(&self, owner: &str, bytes: u64) {
        if self.auth == LaneAuth::LocalWrites {
            info!(owner, bytes, "lane write served without a ticket");
        }
    }
}

/// The lane's route table, shared by [`serve_lane`] and the test
/// constructor.
fn lane_router(lane: Arc<Lane>) -> Router {
    let sessions = Router::new()
        .route("/blob/uploads", post(uploads::create))
        .route(
            "/blob/uploads/{id}",
            axum::routing::head(uploads::head)
                .patch(uploads::patch)
                .delete(uploads::abort),
        )
        .route("/blob/uploads/{id}/commit", post(uploads::commit))
        // Layer the router (including method fallbacks), not just handler
        // responses: generated 405s and extractor refusals must not be cached.
        .layer(axum::middleware::map_response(
            |response: Response| async move { uploads::no_store(response) },
        ));
    Router::new()
        .route(
            "/blob/{hex}",
            get(get_blob).put(put_upload).post(post_upload),
        )
        .route("/blob", post(post_upload))
        .merge(sessions)
        .with_state(Arc::clone(&lane))
        // Last, because a layer covers only the routes and fallbacks already
        // there: register every lane route above, never on the returned router.
        .layer(axum::middleware::from_fn_with_state(
            lane,
            refuse_remote_writes,
        ))
}

/// [`LaneAuth::LocalWrites`]: refuse every method but `GET` and `HEAD`
/// from a peer that is not on the lane's own address. It runs before any
/// handler, so no body byte is read and no quota, upload slot or staging
/// file is touched. The peer address is the TCP one; no request header
/// takes part.
async fn refuse_remote_writes(
    State(lane): State<Arc<Lane>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let read = matches!(*request.method(), Method::GET | Method::HEAD);
    if lane.auth == LaneAuth::LocalWrites && !read && peer.ip() != lane.own_ip {
        debug!(peer = %peer, method = %request.method(), "lane write refused");
        return uploads::no_store(json_response(
            StatusCode::UNAUTHORIZED,
            crate::refusal::ticket_required(),
        ));
    }
    next.run(request).await
}

/// A lane listener whose bind address [`prove_mesh_bind`] has proved is
/// this node's own private mesh address (m9). The only public
/// constructor runs the proof before opening the socket, so
/// [`serve_lane`] — which takes nothing else — cannot be handed an
/// unproven listener.
pub struct MeshProvenBind {
    listener: TcpListener,
}

/// Why [`MeshProvenBind::bind`] refused.
#[derive(Debug)]
pub enum LaneBindError {
    /// The bind is not this node's `mesh_addr` (or either does not
    /// parse); no socket was opened.
    NotMesh,
    /// The bind IP is in a class a lane never serves (the class name:
    /// `loopback`, `link-local`, `multicast`, `unspecified`, `broadcast`
    /// or `non-private`), whatever `mesh_addr` says; no socket was
    /// opened.
    NotInner(&'static str),
    /// The proof passed but the socket would not bind.
    Io(io::Error),
}

impl MeshProvenBind {
    /// Prove `bind` against `mesh_addr` (fail closed), then bind it.
    pub async fn bind(bind: SocketAddr, mesh_addr: &str) -> Result<Self, LaneBindError> {
        prove_mesh_bind(&bind.to_string(), mesh_addr)?;
        let listener = TcpListener::bind(bind).await.map_err(LaneBindError::Io)?;
        Ok(Self { listener })
    }

    /// TESTS ONLY: a loopback listener without the proof, which refuses
    /// loopback. Production has no way to build one.
    #[cfg(test)]
    pub(crate) async fn loopback_for_tests() -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        Ok(Self { listener })
    }

    /// TESTS ONLY: a listener the test bound itself, without the proof:
    /// the broker test serves a member's lane on that member's loopback
    /// mesh address. Production has no way to build one.
    #[cfg(test)]
    pub(crate) fn unproven_for_tests(listener: TcpListener) -> Self {
        Self { listener }
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
}

/// Serve the byte lane on a mesh-proven listener — see [`MeshProvenBind`].
/// `upload_deadline` (`lane_upload_deadline_secs`) bounds each
/// upload's total duration (F8). Writes are same-node only
/// ([`LaneAuth::LocalWrites`]).
pub async fn serve_lane(
    bind: MeshProvenBind,
    store: Arc<Store>,
    max_uploads: usize,
    upload_deadline: Duration,
) -> std::io::Result<()> {
    serve_lane_until(
        bind,
        store,
        max_uploads,
        upload_deadline,
        LaneAuth::default(),
        crate::shutdown::Shutdown::default(),
    )
    .await
}

pub(crate) async fn serve_lane_until(
    bind: MeshProvenBind,
    store: Arc<Store>,
    max_uploads: usize,
    upload_deadline: Duration,
    auth: LaneAuth,
    shutdown: crate::shutdown::Shutdown,
) -> std::io::Result<()> {
    let own_ip = bind.listener.local_addr()?.ip();
    let mut lane = Lane::new(store, max_uploads, upload_deadline, auth, own_ip);
    lane.shutdown = shutdown.clone();
    let lane = Arc::new(lane);
    let stop = shutdown.stop.clone();
    let router = lane_router(lane).layer(axum::middleware::from_fn(
        move |request, next: axum::middleware::Next| {
            let stop = stop.clone();
            async move {
                if stop.is_cancelled() {
                    lane_error(StatusCode::SERVICE_UNAVAILABLE, "blobd is stopping")
                } else {
                    next.run(request).await
                }
            }
        },
    ));
    axum::serve(
        bind.listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move { shutdown.stop.cancelled().await })
    .await
}

// ---- GET/HEAD ----

async fn get_blob(
    State(lane): State<Arc<Lane>>,
    method: Method,
    AxumPath(hex): AxumPath<String>,
    headers: HeaderMap,
) -> Response {
    if method == Method::GET {
        lane.gets.fetch_add(1, Ordering::Relaxed);
    }
    let Some(hash) = blob::from_hex(&hex) else {
        return lane_error(StatusCode::BAD_REQUEST, "invalid blob id");
    };
    let root = lane.store.blobs_root();
    if !matches!(lane.store.offered(&hash), Ok(true)) {
        debug!(blob = hex, method = %method, "lane request: not present");
        return lane_error(StatusCode::NOT_FOUND, "not_present");
    }
    let size = match blob::size(&root, &hash) {
        Ok(size) => size,
        Err(e) => return lane_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
    };
    let mime = lane
        .store
        .stat(&hash)
        .ok()
        .and_then(|s| s.mime)
        .unwrap_or_else(|| "application/octet-stream".to_string());

    let mut status = StatusCode::OK;
    let (start, len) = match headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        None => (0, size),
        Some(spec) => match parse_range(spec, size) {
            RangeParse::Ignore => (0, size),
            RangeParse::Unsatisfiable => {
                let mut response = json_response(
                    StatusCode::RANGE_NOT_SATISFIABLE,
                    serde_json::json!({"error": format!("range not satisfiable: blob is {size} bytes")}),
                );
                response.headers_mut().insert(
                    header::CONTENT_RANGE,
                    format!("bytes */{size}")
                        .parse()
                        .expect("content-range header value"),
                );
                return response;
            }
            RangeParse::Satisfiable(start, len) => {
                status = StatusCode::PARTIAL_CONTENT;
                (start, len)
            }
        },
    };

    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, mime)
        .header(header::CONTENT_LENGTH, len.to_string())
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, format!("\"{}\"", blob::hex(&hash)))
        .header(header::CACHE_CONTROL, "immutable");
    debug!(
        blob = hex,
        method = %method,
        status = status.as_u16(),
        start,
        len,
        "lane request served"
    );
    if status == StatusCode::PARTIAL_CONTENT {
        builder = builder.header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{size}", start + len - 1),
        );
    }
    // HEAD mirrors GET's headers without paying for the stream: the
    // body is the only difference by construction.
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        match stream_range(&root, &hash, start, len).await {
            Ok(body) => body,
            Err(e) => return lane_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        }
    };
    builder
        .body(body)
        .unwrap_or_else(|e| lane_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()))
}

/// Stream `len` bytes from the CAS file at offset `start` — the blob is
/// never read into memory whole.
async fn stream_range(
    root: &Path,
    hash: &BlobHash,
    start: u64,
    len: u64,
) -> Result<Body, mds::Error> {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let file = tokio::fs::File::from(blob::open(root, hash)?);
    let mut reader = tokio::io::BufReader::with_capacity(128 * 1024, file);
    reader.seek(io::SeekFrom::Start(start)).await?;
    Ok(Body::from_stream(ReaderStream::new(reader.take(len))))
}

/// What a `Range` header asked for.
enum RangeParse {
    /// Syntactically not a single satisfiable spec — per RFC the header
    /// is ignored and the whole blob is served as 200.
    Ignore,
    /// Parsed, but names no byte of this blob → 416.
    Unsatisfiable,
    /// `start` and a non-zero `len` within the blob.
    Satisfiable(u64, u64),
}

/// Parse a single `bytes=a-b` / `bytes=a-` / `bytes=-n` range against
/// a blob of `size` bytes. Multiple ranges and malformed specs are
/// `Ignore` (RFC 9110: an unsatisfiable-or-invalid list is ignored
/// unless *all* valid specs are unsatisfiable — a lone spec that parses
/// but starts at/after EOF, or a zero suffix, is `Unsatisfiable`).
/// Numbers too large for u64 are `Ignore`, never a panic — the header
/// is remote-controlled input (F1).
fn parse_range(spec: &str, size: u64) -> RangeParse {
    let Some(spec) = spec.trim().strip_prefix("bytes=") else {
        return RangeParse::Ignore;
    };
    if spec.contains(',') {
        return RangeParse::Ignore;
    }
    let is_digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(suffix) = spec.strip_prefix('-') {
        // Last n bytes; n = 0 names nothing (RFC 9110 §14.1.2).
        if !is_digits(suffix) {
            return RangeParse::Ignore;
        }
        let Some(n) = suffix.parse::<u64>().ok() else {
            return RangeParse::Ignore;
        };
        if n == 0 || size == 0 {
            return RangeParse::Unsatisfiable;
        }
        let len = n.min(size);
        return RangeParse::Satisfiable(size - len, len);
    }
    let Some((first, last)) = spec.split_once('-') else {
        return RangeParse::Ignore;
    };
    if !is_digits(first) {
        return RangeParse::Ignore;
    }
    let Some(start) = first.parse::<u64>().ok() else {
        return RangeParse::Ignore;
    };
    // An absent last-byte-pos runs to EOF; a present one is clamped to
    // it (RFC 9110 §14.1.1) — saturating, because size 0 is decided by
    // the start check below.
    let end = if last.is_empty() {
        size.saturating_sub(1)
    } else {
        if !is_digits(last) {
            return RangeParse::Ignore;
        }
        let Some(end) = last.parse::<u64>().ok() else {
            return RangeParse::Ignore;
        };
        if end < start {
            return RangeParse::Ignore;
        }
        end.min(size.saturating_sub(1))
    };
    if start >= size {
        return RangeParse::Unsatisfiable;
    }
    RangeParse::Satisfiable(start, end - start + 1)
}

// ---- PUT/POST ----

/// `PUT /blob/<hex>`: the client already knows the hash. If the CAS
/// already holds verified bytes for it the server answers 200 without
/// reading the body — the hash is the identity, the body cannot change
/// it — and pins it to the lane owner. Otherwise the body streams into
/// staging and the landed hash must equal `<hex>` or the answer is 422.
async fn put_upload(
    State(lane): State<Arc<Lane>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    AxumPath(hex): AxumPath<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(expected) = blob::from_hex(&hex) else {
        return lane_error(StatusCode::BAD_REQUEST, "invalid blob id");
    };
    lane.upload(Some(expected), peer, &headers, body).await
}

/// `POST /blob`: server-hashed streaming upload for clients that
/// cannot compute BLAKE3 (`curl`, browsers, Thunderbird FileLink).
/// Whatever hash the body lands under is the truth.
async fn post_upload(
    State(lane): State<Arc<Lane>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    lane.upload(None, peer, &headers, body).await
}

/// One frame crossing the pump channel. `Eof` is the explicit
/// clean-end marker: a channel that closes without it (a cancelled or
/// panicked pump) is a hard read error, never a silent truncation.
/// Shared with `blob.fetch`, which pumps a lane response the same way
/// the lane pumps a request body.
pub(crate) enum Frame {
    Data(axum::body::Bytes),
    Eof,
    Abort(io::Error),
}

/// The blocking half of the pump: an `io::Read` view of the async
/// body, consumed by `blob::put_reader`/`put_reader_expect` on the
/// blocking pool.
pub(crate) struct ChannelReader {
    rx: mpsc::Receiver<Frame>,
    chunk: axum::body::Bytes,
    pos: usize,
    eof: bool,
}

impl ChannelReader {
    pub(crate) fn new(rx: mpsc::Receiver<Frame>) -> Self {
        Self {
            rx,
            chunk: axum::body::Bytes::new(),
            pos: 0,
            eof: false,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.pos < self.chunk.len() {
                let n = out.len().min(self.chunk.len() - self.pos);
                out[..n].copy_from_slice(&self.chunk[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            if self.eof {
                return Ok(0);
            }
            match self.rx.blocking_recv() {
                Some(Frame::Data(chunk)) => {
                    self.chunk = chunk;
                    self.pos = 0;
                }
                Some(Frame::Eof) => self.eof = true,
                Some(Frame::Abort(e)) => return Err(e),
                None => {
                    return Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "upload pump ended without EOF",
                    ));
                }
            }
        }
    }
}

impl Lane {
    /// The shared upload pipeline for PUT (expected hash known) and
    /// POST (server-hashed).
    async fn upload(
        &self,
        expected: Option<BlobHash>,
        peer: SocketAddr,
        headers: &HeaderMap,
        body: Body,
    ) -> Response {
        let owner = lane_owner(headers, peer);
        if owner.starts_with(crate::core::store::PRIVATE_OWNER_PREFIX) {
            return lane_error(
                StatusCode::BAD_REQUEST,
                crate::core::store::PRIVATE_OWNER_HINT,
            );
        }
        let name = match string_header(headers, "x-mix-name") {
            Ok(name) => name,
            Err(error) => return lane_error(StatusCode::BAD_REQUEST, &error.to_string()),
        };
        let mime = match string_header(headers, "x-mix-mime") {
            Ok(mime) => mime,
            Err(error) => return lane_error(StatusCode::BAD_REQUEST, &error.to_string()),
        }
        .or_else(|| name.as_deref().map(mime::sniff).map(str::to_string))
        .unwrap_or_else(|| "application/octet-stream".to_string());
        let expected_hex = expected.map(|h| blob::hex(&h));
        debug!(
            peer = %peer,
            owner = owner,
            expected = expected_hex,
            "lane upload admitted"
        );

        // Before the first byte: the hash is the identity. If the CAS
        // already holds verified bytes, pin them and answer 200 without
        // reading the body at all. A private file is not such a shortcut:
        // the uploader has to send the bytes.
        if let Some(expected) = expected
            && matches!(self.store.offered(&expected), Ok(true))
        {
            return match self.finish_present(&expected, &mime, name.as_deref(), &owner) {
                Ok(outcome) => {
                    self.log_write(&owner, outcome.reference.size);
                    reference_response(StatusCode::OK, &outcome.reference)
                }
                // The pin pays its cap (F6): the quota band, as at
                // admission.
                Err(e @ (StoreError::QuotaOwner { .. } | StoreError::QuotaTotal { .. })) => {
                    lane_error(StatusCode::PAYLOAD_TOO_LARGE, &e.to_string())
                }
                // A blob.gc swept the bytes between the check and the
                // pin: nothing is pinned, and a retry uploads them.
                Err(e @ StoreError::Vanished(_)) => lane_error(
                    StatusCode::CONFLICT,
                    &format!("{e} — retry the upload with its body"),
                ),
                Err(e) => lane_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
            };
        }

        // Admission: a bounded number of concurrent uploads, no queue —
        // beyond the bound the lane refuses immediately.
        let permit = match Arc::clone(&self.uploads).try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                return lane_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "lane busy: too many concurrent uploads",
                );
            }
        };

        // Caps: quota is reserved at admission (M3) — the declared
        // Content-Length, or the owner's whole remaining room when
        // absent — so concurrent uploads cannot each spend the same
        // headroom. The reservation's bound is the mid-stream counter;
        // it releases when the pin lands (or the upload aborts).
        let reservation = match self.store.reserve_upload(&owner, content_length(headers)) {
            Ok(reservation) => reservation,
            Err(e @ (StoreError::QuotaOwner { .. } | StoreError::QuotaTotal { .. })) => {
                return lane_error(StatusCode::PAYLOAD_TOO_LARGE, &e.to_string());
            }
            Err(e) => return lane_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
        };
        let cap = reservation.cap();

        let (tx, rx) = mpsc::channel::<Frame>(PUMP_FRAMES);
        let deadline = tokio::time::Instant::now() + self.upload_deadline;
        let mut pump = crate::shutdown::AbortTask(tokio::spawn(pump_body_until(
            body,
            tx,
            cap,
            deadline,
            self.shutdown.cancel.clone(),
        )));
        let store = Arc::clone(&self.store);
        let writer = owner.clone();
        let landed = tokio::task::spawn_blocking(move || {
            // Cancellation of the handler must not admit a replacement while
            // its blocking writer still owns a transfer and quota hold.
            let _permit = permit;
            stream_into_store(&store, rx, expected, mime, name, owner, reservation)
        })
        .await;

        let response = match landed {
            Ok(Ok(UploadOutcome::Committed(outcome))) => {
                let _ = (&mut pump.0).await;
                self.log_write(&writer, outcome.reference.size);
                reference_response(StatusCode::CREATED, &outcome.reference)
            }
            Ok(Ok(UploadOutcome::Mismatch { message })) => {
                let _ = (&mut pump.0).await;
                json_response(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    serde_json::json!({ "error": message }),
                )
            }
            Ok(Err(UploadError::Io(e))) => {
                let _ = (&mut pump.0).await;
                // The abort reason rode inside the io::Error that
                // stopped the stream; the staging writer has already
                // deleted the staged file by the time it surfaces
                // here.
                let abort = match &e {
                    mds::Error::Io(io) => io
                        .get_ref()
                        .and_then(|r| r.downcast_ref::<LaneAbort>().copied()),
                    _ => None,
                };
                match abort {
                    Some(LaneAbort::Cap) => {
                        lane_error(StatusCode::PAYLOAD_TOO_LARGE, &e.to_string())
                    }
                    Some(LaneAbort::Idle) | Some(LaneAbort::Deadline) => {
                        lane_error(StatusCode::REQUEST_TIMEOUT, &e.to_string())
                    }
                    None => lane_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string()),
                }
            }
            Ok(Err(UploadError::Store(
                e @ (StoreError::QuotaOwner { .. } | StoreError::QuotaTotal { .. }),
            ))) => {
                let _ = (&mut pump.0).await;
                // F6: the pin's cap check lost a race at settle time
                // (another owner's pin landed inside the reservation
                // window) — the same quota band as admission's 413.
                lane_error(StatusCode::PAYLOAD_TOO_LARGE, &e.to_string())
            }
            Ok(Err(UploadError::Store(e))) => {
                let _ = (&mut pump.0).await;
                lane_error(StatusCode::INTERNAL_SERVER_ERROR, &e.to_string())
            }
            Err(join) => lane_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &format!("upload task failed: {join}"),
            ),
        };
        debug!(
            expected = expected_hex,
            status = response.status().as_u16(),
            "lane upload finished"
        );
        response
    }

    /// Bookkeeping for the already-present PUT: attrs (kept if the
    /// blob already has them) plus the lane-owner pin. The bytes are on
    /// disk already, but — like `blob.pin` — the pin still pays the
    /// owner's cap (F6): an over-cap owner is refused (413).
    fn finish_present(
        &self,
        hash: &BlobHash,
        mime: &str,
        name: Option<&str>,
        owner: &str,
    ) -> Result<PutOutcome, StoreError> {
        let size = blob::size(&self.store.blobs_root(), hash)?;
        self.store.record_upload(hash, size, mime, name, owner)
    }
}

/// Pump the async request body into the channel the blocking CAS
/// writer reads, enforcing the mid-stream cap, the idle timeout and
/// the upload's total `deadline` (F8 — a drip-feed client holds a
/// permit and a quota reservation for at most the deadline, even
/// while feeding a byte every few seconds). Every exit path except a
/// closed channel signals the reader explicitly (`Eof` or `Abort`);
/// on a cap, idle or deadline abort the CAS writer's error path
/// deletes the staging file before the handler answers.
async fn pump_body_until(
    body: Body,
    tx: mpsc::Sender<Frame>,
    cap: u64,
    deadline: tokio::time::Instant,
    cancel: tokio_util::sync::CancellationToken,
) {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => {},
        _ = pump_body_with_idle(body, tx, cap, deadline, IDLE_TIMEOUT) => {},
    }
}

async fn pump_body_with_idle(
    mut body: Body,
    tx: mpsc::Sender<Frame>,
    cap: u64,
    deadline: tokio::time::Instant,
    idle: Duration,
) {
    let mut count: u64 = 0;
    let mut progress = tokio::time::Instant::now();
    loop {
        let frame = match tokio::time::timeout_at(
            deadline,
            tokio::time::timeout_at(progress + idle, body.frame()),
        )
        .await
        {
            Err(_) => {
                let _ = tx
                    .send(Frame::Abort(abort_error(LaneAbort::Deadline)))
                    .await;
                return;
            }
            Ok(Err(_)) => {
                let _ = tx.send(Frame::Abort(abort_error(LaneAbort::Idle))).await;
                return;
            }
            Ok(Ok(None)) => {
                let _ = tx.send(Frame::Eof).await;
                return;
            }
            Ok(Ok(Some(Err(e)))) => {
                let _ = tx
                    .send(Frame::Abort(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("request body: {e}"),
                    )))
                    .await;
                return;
            }
            Ok(Ok(Some(Ok(frame)))) => frame,
        };
        let Ok(bytes) = frame.into_data() else {
            continue; // trailers and other non-data frames carry no bytes
        };
        if bytes.is_empty() {
            continue;
        }
        progress = tokio::time::Instant::now();
        count += bytes.len() as u64;
        if count > cap {
            let _ = tx.send(Frame::Abort(abort_error(LaneAbort::Cap))).await;
            return;
        }
        if tx.send(Frame::Data(bytes)).await.is_err() {
            return; // reader gone; it owns the error surface now
        }
    }
}

enum UploadOutcome {
    Committed(PutOutcome),
    /// The PUT's body did not hash to the claimed id. mds's
    /// `put_reader_expect` rejected it before anything committed, so
    /// the CAS holds no entry for either hash and staging is empty;
    /// the message names both hashes.
    Mismatch {
        message: String,
    },
}

enum UploadError {
    Io(mds::Error),
    Store(StoreError),
}

/// The blocking half of an upload: stream the body into mds staging
/// and land it. A PUT (expected hash known) goes through
/// `blob::put_reader_expect`, which compares **before** committing —
/// a body that does not hash to the claimed id never enters the CAS
/// under either hash and comes back as [`UploadOutcome::Mismatch`]. A
/// POST is server-hashed: `blob::put_reader`, the landed hash is the
/// truth. The reservation is held to the end of this frame — after
/// `record_upload` settles the real size — so the admission headroom
/// never double-counts and never leaks (M3).
fn stream_into_store(
    store: &Arc<Store>,
    rx: mpsc::Receiver<Frame>,
    expected: Option<BlobHash>,
    mime: String,
    name: Option<String>,
    owner: String,
    reservation: crate::core::store::Reservation,
) -> Result<UploadOutcome, UploadError> {
    let reader = ChannelReader::new(rx);
    let (landed, size) = match expected {
        Some(expected) => match blob::put_reader_expect(&store.blobs_root(), reader, &expected) {
            Ok(landed) => landed,
            Err(mds::Error::BlobCorrupt(message)) => {
                return Ok(UploadOutcome::Mismatch { message });
            }
            Err(other) => return Err(UploadError::Io(other)),
        },
        None => blob::put_reader(&store.blobs_root(), reader).map_err(UploadError::Io)?,
    };

    let outcome = store
        .record_upload_reserved(
            &landed,
            size,
            &mime,
            name.as_deref(),
            &owner,
            Some(&reservation),
        )
        .map_err(UploadError::Store)?;
    // Settle: the pin now accounts the real size; the admission's
    // headroom releases (on the error paths above, the `?` dropped it).
    drop(reservation);
    Ok(UploadOutcome::Committed(outcome))
}

// ---- Headers and responses ----

/// The lane carries no Bus identity, so an upload is pinned to
/// `lane:<peer ip>` unless `X-Mix-Owner` names a more specific
/// owner (non-empty, bounded length — it is a pin row key).
fn lane_owner(headers: &HeaderMap, peer: SocketAddr) -> String {
    compat_header(headers, "x-mix-owner")
        .ok()
        .flatten()
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty() && s.len() <= MAX_OWNER_HEADER)
        .map(str::to_string)
        .unwrap_or_else(|| format!("lane:{}", peer.ip()))
}

/// During the header rename, peers may send both spellings of one value.
/// Duplicate fields or disagreeing aliases remain invalid.
fn compat_header<'a>(
    headers: &'a HeaderMap,
    name: &str,
) -> std::result::Result<Option<&'a axum::http::HeaderValue>, StoreError> {
    fn single<'a>(
        headers: &'a HeaderMap,
        name: &str,
    ) -> std::result::Result<Option<&'a axum::http::HeaderValue>, StoreError> {
        let mut values = headers.get_all(name).iter();
        let value = values.next();
        if values.next().is_some() {
            return Err(StoreError::BadRequest(format!("duplicate {name}")));
        }
        Ok(value)
    }
    let current = single(headers, name)?;
    let legacy = name
        .strip_prefix("x-mix-")
        .map(|tail| format!("x-mixos-{tail}"));
    let old = match legacy.as_deref() {
        Some(old) => single(headers, old)?,
        None => None,
    };
    if let (Some(current), Some(old)) = (current, old)
        && current != old
    {
        return Err(StoreError::BadRequest(format!(
            "conflicting aliases for {name}"
        )));
    }
    Ok(current.or(old))
}

fn string_header(
    headers: &HeaderMap,
    name: &str,
) -> std::result::Result<Option<String>, StoreError> {
    let invalid = || StoreError::BadRequest(format!("invalid {name}"));
    let Some(value) = compat_header(headers, name)? else {
        return Ok(None);
    };
    let value = value.to_str().map_err(|_| invalid())?;
    let decoded = if name == "x-mix-name" {
        // RFC 3986: '+' is literal, never form-encoded whitespace.
        let mut bytes = value.bytes();
        let mut out = Vec::with_capacity(value.len());
        while let Some(byte) = bytes.next() {
            if byte == b'%' {
                let hi = bytes
                    .next()
                    .and_then(|b| (b as char).to_digit(16))
                    .ok_or_else(invalid)?;
                let lo = bytes
                    .next()
                    .and_then(|b| (b as char).to_digit(16))
                    .ok_or_else(invalid)?;
                out.push((hi * 16 + lo) as u8);
            } else {
                out.push(byte);
            }
        }
        String::from_utf8(out).map_err(|_| invalid())?
    } else {
        value.to_owned()
    };
    let limit = if name == "x-mix-name" { 1024 } else { 256 };
    if decoded.is_empty() || decoded.len() > limit || decoded.chars().any(char::is_control) {
        return Err(invalid());
    }
    Ok(Some(decoded))
}

fn encoded_name(name: &str) -> String {
    let mut out = String::new();
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(header::CONTENT_LENGTH)?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

/// The D6 reference JSON, the exact shape every command returns.
fn reference_response(status: StatusCode, reference: &Reference) -> Response {
    json_response(status, reference.to_json())
}

fn lane_error(status: StatusCode, message: &str) -> Response {
    json_response(status, serde_json::json!({ "error": message }))
}

fn json_response(status: StatusCode, body: serde_json::Value) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("static response parts")
}

/// TESTS ONLY, shared with `blob.fetch`'s tests: a lane bound to
/// loopback, its store options, and deterministic pseudo-random bytes.
/// In production a lane is constructed only by main, and only after
/// `prove_mesh_bind` has proved the bind is this node's own private mesh
/// address — fail closed, exit 2 before any socket; loopback is never a
/// legal production bind, even when `mesh_addr` is loopback. The proof
/// itself is a pure function with its own unit test below (the arm-6
/// shape).
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::core::store::StoreOptions;
    use std::collections::BTreeMap;
    use tempfile::TempDir;

    pub(crate) fn options() -> StoreOptions {
        StoreOptions {
            origin: "testnode".into(),
            quota_total_bytes: crate::core::DEFAULT_QUOTA_TOTAL_BYTES,
            quota_owner_default_bytes: crate::core::DEFAULT_QUOTA_OWNER_BYTES,
            owner_limits: BTreeMap::new(),
            cas_group: "blob".into(),
        }
    }

    /// Store options naming this lane's node `origin` (references and
    /// fetch bookkeeping report it).
    pub(crate) fn options_for(origin: &str) -> StoreOptions {
        StoreOptions {
            origin: origin.into(),
            ..options()
        }
    }

    /// Deterministic pseudo-random bytes (xorshift64*): incompressible
    /// enough that no accidental dedup hides a wrong-range read, and
    /// reproducible across runs.
    pub(crate) fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut state = seed | 1;
        while out.len() < len {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            out.extend(state.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes());
        }
        out.truncate(len);
        out
    }

    /// A loopback lane with its GET counter exposed (the fetch tests
    /// assert exactly one download per hash) and the default upload
    /// deadline.
    pub(crate) async fn counted_lane(
        options: StoreOptions,
    ) -> (TempDir, Arc<Store>, SocketAddr, Arc<Lane>) {
        counted_lane_deadline(
            options,
            Duration::from_secs(crate::core::config::DEFAULT_LANE_UPLOAD_DEADLINE_SECS),
        )
        .await
    }

    /// [`counted_lane`] with an explicit upload deadline (F8's test
    /// uses seconds, not hours).
    pub(crate) async fn counted_lane_deadline(
        options: StoreOptions,
        upload_deadline: Duration,
    ) -> (TempDir, Arc<Store>, SocketAddr, Arc<Lane>) {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(Store::open(dir.path().join("store"), options).unwrap());
        let (addr, lane) = serve_store(Arc::clone(&store), upload_deadline).await;
        (dir, store, addr, lane)
    }

    pub(crate) async fn serve_store(
        store: Arc<Store>,
        upload_deadline: Duration,
    ) -> (SocketAddr, Arc<Lane>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // The test client connects from this same address: a same-node
        // writer under the production default.
        let lane = Arc::new(Lane::new(
            Arc::clone(&store),
            4,
            upload_deadline,
            LaneAuth::default(),
            addr.ip(),
        ));
        let serve_lane = Arc::clone(&lane);
        tokio::spawn(async move {
            if let Err(error) = axum::serve(
                listener,
                lane_router(serve_lane).into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            {
                eprintln!("test lane stopped: {error}");
            }
        });
        (addr, lane)
    }

    /// A loopback lane without the counter handle.
    pub(crate) async fn test_lane(options: StoreOptions) -> (TempDir, Arc<Store>, SocketAddr) {
        let (dir, store, addr, _lane) = counted_lane(options).await;
        (dir, store, addr)
    }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn shutdown_cancels_upload_and_rolls_back_staging() {
        use super::*;
        use futures_util::StreamExt;
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(Store::open(dir.path().join("store"), options()).unwrap());
        let reservation = store.reserve_upload("tester", Some(6)).unwrap();
        let (tx, rx) = mpsc::channel(PUMP_FRAMES);
        let (written_tx, written_rx) = tokio::sync::oneshot::channel();
        let body = Body::from_stream(
            futures_util::stream::once(async move {
                written_tx.send(()).unwrap();
                Ok::<_, io::Error>(axum::body::Bytes::from_static(b"abc"))
            })
            .chain(futures_util::stream::pending()),
        );
        let cancel = tokio_util::sync::CancellationToken::new();
        let pump = tokio::spawn(pump_body_until(
            body,
            tx,
            6,
            tokio::time::Instant::now() + Duration::from_secs(60),
            cancel.clone(),
        ));
        let writer_store = store.clone();
        let writer = tokio::task::spawn_blocking(move || {
            stream_into_store(
                &writer_store,
                rx,
                None,
                "application/octet-stream".into(),
                None,
                "tester".into(),
                reservation,
            )
        });
        written_rx.await.unwrap();
        // Simulate expiry of the shutdown drain while the peer still owes bytes.
        cancel.cancel();
        pump.await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(2), writer)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert!(
            std::fs::read_dir(store.blobs_root().join(".tmp"))
                .unwrap()
                .next()
                .is_none()
        );
        assert!(!blob::exists(&store.blobs_root(), &blob::hash_bytes(b"abc")).unwrap());
        assert_eq!(store.quota_report(None).unwrap().total.reserved, 0);
        assert_eq!(store.quota_report(None).unwrap().total.used, 0);
    }

    #[tokio::test]
    async fn shutdown_rolls_back_resumable_upload_chunk() {
        use super::*;
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(Store::open(dir.path().join("store"), options()).unwrap());
        let (session, _) = store
            .upload_create(&crate::core::store::UploadCreate {
                owner: "tester".into(),
                size: 6,
                expected_hash: None,
                mime: "application/octet-stream".into(),
                name: None,
                key: None,
            })
            .unwrap();
        let id = session.id.clone();
        let (tx, rx) = mpsc::channel(PUMP_FRAMES);
        let (read_tx, read_rx) = tokio::sync::oneshot::channel();
        // Signal after the blocking writer has consumed a partial chunk.
        struct PartialReader {
            inner: ChannelReader,
            read: Option<tokio::sync::oneshot::Sender<()>>,
        }
        impl Read for PartialReader {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                let n = self.inner.read(out)?;
                if let Some(read) = self.read.take() {
                    let _ = read.send(());
                }
                Ok(n)
            }
        }
        let writer_store = store.clone();
        let writer = tokio::task::spawn_blocking(move || {
            writer_store.upload_append(
                &id,
                0,
                5,
                6,
                PartialReader {
                    inner: ChannelReader::new(rx),
                    read: Some(read_tx),
                },
            )
        });
        tx.send(Frame::Data(axum::body::Bytes::from_static(b"abc")))
            .await
            .unwrap();
        read_rx.await.unwrap();
        // Shutdown cancels the pump, closing its channel without a clean EOF.
        drop(tx);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), writer)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert_eq!(store.upload_status(&session.id).unwrap().offset, 0);
        assert!(store.upload_commit(&session.id).is_err());
        assert!(!blob::exists(&store.blobs_root(), &blob::hash_bytes(b"abc")).unwrap());
    }
    use super::test_support::{options, pseudo_random, test_lane};
    use super::*;
    use crate::core::store::StoreOptions;
    use std::collections::BTreeMap;
    // `Read` arrives via `use super::*`; `BufRead` and `Write` are
    // test-local.
    use std::io::{BufRead, BufReader, Write as _};
    use std::net::TcpStream;

    /// A whole HTTP/1.1 exchange over a raw socket: the lane only ever
    /// answers with Content-Length bodies, so the response is read
    /// exactly (HEAD excepted — headers only, by definition). Returns
    /// (status, lowercase-header map, body).
    fn request(
        addr: SocketAddr,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> (u16, Vec<(String, String)>, Vec<u8>) {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(60)))
            .unwrap();
        let mut head = format!("{method} {path} HTTP/1.1\r\nHost: blobd.test\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(body).unwrap();
        read_response(&mut stream, method == "HEAD")
    }

    /// Read a status line, headers and a Content-Length body (absent
    /// for `is_head`).
    fn read_response(
        stream: &mut TcpStream,
        is_head: bool,
    ) -> (u16, Vec<(String, String)>, Vec<u8>) {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let status: u16 = line
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .unwrap_or_else(|| panic!("bad status line {line:?}"));
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').expect("header colon");
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
        let len: usize = if is_head {
            0
        } else {
            headers
                .iter()
                .find(|(name, _)| name == "content-length")
                .and_then(|(_, value)| value.parse().ok())
                .unwrap_or(0)
        };
        let mut body = vec![0u8; len];
        reader.read_exact(&mut body).unwrap();
        (status, headers, body)
    }

    fn header_value<'a>(headers: &'a [(String, String)], name: &str) -> &'a str {
        headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .unwrap_or_default()
    }

    /// `blobs/.tmp` holds nothing — the abort paths' no-residue claim.
    fn tmp_is_empty(store: &Store) -> bool {
        match std::fs::read_dir(store.blobs_root().join(".tmp")) {
            Ok(mut entries) => entries.next().is_none(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => true,
            Err(_) => false,
        }
    }

    // ---- Gate arm 1: size-forced lane ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_private_file_is_absent_from_the_lane() {
        let (_dir, store, addr) = test_lane(options()).await;
        let bytes = b"sent to one person";
        let hash = blob::hash_bytes(bytes);
        let path = format!("/blob/{}", blob::hex(&hash));
        let (status, _, _) = request(addr, "PUT", &path, &[("x-mix-owner", "web")], bytes);
        assert_eq!(status, 201);
        let (status, _, _) = request(addr, "GET", &path, &[], b"");
        assert_eq!(status, 200);

        assert!(store.pin(&hash, "file:person").unwrap());
        let absent = format!("/blob/{}", blob::hex(&blob::hash_bytes(b"never stored")));
        for method in ["GET", "HEAD"] {
            let (status, _, body) = request(addr, method, &path, &[], b"");
            let (other, _, other_body) = request(addr, method, &absent, &[], b"");
            assert_eq!((status, body), (other, other_body), "{method}");
            assert_eq!(status, 404, "{method}");
        }

        // Naming the hash is no way to a pin: only the bytes are.
        let (status, _, _) = request(addr, "PUT", &path, &[("x-mix-owner", "guess")], b"wrong");
        assert!(status >= 400, "{status}");
        let pins = store.stat(&hash).unwrap().pins;
        assert_eq!(pins, ["file:person", "web"]);
        // Nor can a lane client make a file private under a reserved name.
        let other = b"open to all";
        let other_path = format!("/blob/{}", blob::hex(&blob::hash_bytes(other)));
        let (status, _, _) = request(
            addr,
            "PUT",
            &other_path,
            &[("x-mix-owner", "file:x")],
            other,
        );
        assert_eq!(status, 400);
        let (status, _, _) = request(addr, "GET", &other_path, &[], b"");
        assert_eq!(status, 404);

        assert!(store.unpin(&hash, "file:person").unwrap());
        let (status, _, _) = request(addr, "GET", &path, &[], b"");
        assert_eq!(status, 200);

        // With no pin left it waits for the sweep, and must not open up.
        assert!(store.unpin(&hash, "web").unwrap());
        let (status, _, _) = request(addr, "GET", &path, &[], b"");
        assert_eq!(status, 404);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn arm1_put_32mib_get_back_whole_and_via_two_ranges() {
        let (_dir, store, addr) = test_lane(options()).await;
        // Above MAX_MESSAGE_BYTES (16 MiB), so this body can never ride
        // a Bus frame — the lane is the only path.
        let bytes = pseudo_random(32 * 1024 * 1024 + 123, 0x5EED);
        let hash = blob::hash_bytes(&bytes);
        let path = format!("/blob/{}", blob::hex(&hash));

        let (status, _, body) = request(addr, "PUT", &path, &[], &bytes);
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let reference: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reference["blob"], format!("b3:{}", blob::hex(&hash)));
        assert_eq!(reference["size"], bytes.len() as u64);
        assert_eq!(reference["origin"], "testnode");

        // The upload is pinned to the lane owner and accounted.
        let stat = store.stat(&hash).unwrap();
        assert!(stat.present);
        assert_eq!(stat.pins, vec!["lane:127.0.0.1".to_string()]);
        assert_eq!(
            store.quota_report(None).unwrap().total.used,
            bytes.len() as u64
        );

        // Whole read.
        let (status, headers, body) = request(addr, "GET", &path, &[], b"");
        assert_eq!(status, 200);
        assert_eq!(
            header_value(&headers, "content-length"),
            bytes.len().to_string()
        );
        assert_eq!(
            header_value(&headers, "etag"),
            format!("\"{}\"", blob::hex(&hash))
        );
        assert_eq!(header_value(&headers, "accept-ranges"), "bytes");
        assert_eq!(header_value(&headers, "cache-control"), "immutable");
        assert_eq!(
            header_value(&headers, "content-type"),
            "application/octet-stream"
        );
        assert_eq!(body, bytes);

        // Range one: an interior window.
        let (status, headers, body) = request(
            addr,
            "GET",
            &path,
            &[("Range", "bytes=1048576-2097151")],
            b"",
        );
        let size = bytes.len() as u64;
        assert_eq!(status, 206);
        assert_eq!(
            header_value(&headers, "content-range"),
            format!("bytes 1048576-2097151/{size}")
        );
        assert_eq!(body, bytes[1_048_576..2_097_152]);

        // Range two: a suffix.
        let (status, headers, body) = request(addr, "GET", &path, &[("Range", "bytes=-4096")], b"");
        assert_eq!(status, 206);
        assert_eq!(
            header_value(&headers, "content-range"),
            format!("bytes {}-{}/{size}", size - 4096, size - 1)
        );
        assert_eq!(body, bytes[bytes.len() - 4096..]);
    }

    // ---- Gate arm 4: wrong bytes ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn arm4_put_of_wrong_hash_is_422_with_no_residue() {
        let (_dir, store, addr) = test_lane(options()).await;
        let bytes = pseudo_random(1024 * 1024, 0xBEEF);
        let claimed = blob::hash_bytes(b"entirely different bytes");
        let path = format!("/blob/{}", blob::hex(&claimed));

        let (status, headers, body) = request(addr, "PUT", &path, &[], &bytes);
        assert_eq!(status, 422, "{}", String::from_utf8_lossy(&body));
        assert_eq!(header_value(&headers, "content-type"), "application/json");
        let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(error["error"].as_str().unwrap().contains("hash mismatch"));

        // No entry for the claimed hash, none for what the body hashed
        // to (put_reader_expect rejected it before any commit), and
        // nothing left staging.
        assert!(!blob::exists(&store.blobs_root(), &claimed).unwrap());
        assert!(!blob::exists(&store.blobs_root(), &blob::hash_bytes(&bytes)).unwrap());
        assert!(tmp_is_empty(&store));
        assert_eq!(store.quota_report(None).unwrap().total.used, 0);
    }

    // ---- Gate arm 5: quota, refused cleanly mid-stream ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn arm5_owner_cap_refuses_413_with_no_residue() {
        let capped = options();
        let StoreOptions {
            quota_total_bytes,
            quota_owner_default_bytes,
            ..
        } = capped.clone();
        let capped = StoreOptions {
            owner_limits: BTreeMap::from([("capped".to_string(), 1024 * 1024)]),
            quota_total_bytes,
            quota_owner_default_bytes,
            ..capped
        };
        let (_dir, store, addr) = test_lane(capped).await;

        // A declared Content-Length over the cap is refused before the
        // body is read: headers claim 2 MiB, only a prefix is sent.
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let head = "PUT /blob/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa \
                    HTTP/1.1\r\nHost: blobd.test\r\nX-Mix-Owner: capped\r\n\
                    Content-Length: 2097152\r\n\r\n";
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(b"pref").unwrap();
        let (status, _, _) = read_response(&mut stream, false);
        assert_eq!(status, 413);

        // A lying length meets the same limit mid-stream: chunked (no
        // Content-Length to pre-check), 2 MiB total, abort at the cap.
        // The reader runs on its own thread because the server stops
        // reading at the cap and the remaining writes can fail — the
        // 413 is what matters, and it is consumed as it arrives.
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut response_stream = stream.try_clone().unwrap();
        let reader = std::thread::spawn(move || read_response(&mut response_stream, false));
        let head = "POST /blob HTTP/1.1\r\nHost: blobd.test\r\nX-Mix-Owner: capped\r\n\
                    Transfer-Encoding: chunked\r\n\r\n";
        stream.write_all(head.as_bytes()).unwrap();
        let chunk = pseudo_random(128 * 1024, 0xCA11);
        for _ in 0..16 {
            // 2 MiB total: past the 1 MiB cap.
            let piece = format!("{:x}\r\n", chunk.len()).into_bytes();
            if stream.write_all(&piece).is_err()
                || stream.write_all(&chunk).is_err()
                || stream.write_all(b"\r\n").is_err()
            {
                break; // the abort closed its end; the 413 is already out
            }
        }
        let (status, _, body) = reader.join().expect("reader thread");
        assert_eq!(status, 413, "{}", String::from_utf8_lossy(&body));
        assert!(String::from_utf8_lossy(&body).contains("quota"));

        // No residue, quota untouched.
        assert!(tmp_is_empty(&store));
        let report = store.quota_report(None).unwrap();
        assert_eq!(report.owners["capped"].used, 0);
        assert_eq!(report.total.used, 0);
        assert!(store.list(None, 10, None).unwrap().is_empty());
    }

    // ---- M3: concurrent uploads cannot overshoot the owner cap ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_concurrent_uploads_get_one_201_and_one_413() {
        // Two 700 KiB uploads against a 1 MiB owner cap, both in
        // flight at once: the admission reservation must refuse one
        // (413) before any byte — the old check-then-act read the cap
        // once and granted both.
        let capped = StoreOptions {
            owner_limits: BTreeMap::from([(("race").to_string(), 1024 * 1024)]),
            ..options()
        };
        let (_dir, store, addr) = test_lane(capped).await;

        // Slow distinct uploads (11 × 64 KiB chunks with a pause), so
        // both are admitted while the other is mid-body. The response
        // is read on its own thread: the refused upload's writes fail
        // with EPIPE once the lane answers 413 and stops reading —
        // the status is what matters, and it is consumed as it
        // arrives.
        let upload = |seed: u64| {
            std::thread::spawn(move || {
                let bytes = pseudo_random(700 * 1024, seed);
                let mut stream = TcpStream::connect(addr).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(30)))
                    .unwrap();
                let mut response_stream = stream.try_clone().unwrap();
                let reader =
                    std::thread::spawn(move || read_response(&mut response_stream, false).0);
                let head = format!(
                    "POST /blob HTTP/1.1\r\nHost: blobd.test\r\nX-Mix-Owner: race\r\n\
                     Content-Length: {}\r\n\r\n",
                    bytes.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                for chunk in bytes.chunks(64 * 1024) {
                    if stream.write_all(chunk).is_err() {
                        break; // the refusal closed its end; the 413 is out
                    }
                    std::thread::sleep(Duration::from_millis(15));
                }
                reader.join().unwrap()
            })
        };
        let a = upload(0xA11CE);
        let b = upload(0xB0B);
        let (sa, sb) = (a.join().unwrap(), b.join().unwrap());
        assert!(
            [(sa, sb)]
                .iter()
                .any(|(x, y)| { (*x == 201 && *y == 413) || (*x == 413 && *y == 201) }),
            "exactly one 201 and one 413, got {sa}/{sb}"
        );

        // The cap held: exactly one 700 KiB blob accounted, nothing
        // staging, and the refused one left no bytes.
        let report = store.quota_report(None).unwrap();
        assert_eq!(report.owners["race"].used, 700 * 1024);
        assert_eq!(report.total.used, 700 * 1024);
        assert_eq!(report.total.reserved, 0, "the reservation settled");
        assert!(tmp_is_empty(&store));
    }

    // ---- F8: a total per-upload deadline ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_drip_feed_upload_passes_its_total_deadline_with_408() {
        // The idle timeout bounds inter-frame gaps only: a byte every
        // few seconds never trips it, yet holds an upload permit and a
        // quota reservation forever. The total deadline bounds the
        // whole body: expiry aborts (staging deleted), 408.
        let (_dir, store, addr, _lane) =
            test_support::counted_lane_deadline(options(), Duration::from_secs(1)).await;
        let bytes = pseudo_random(4096, 0xD31E);
        let hex_id = blob::hex(&blob::hash_bytes(&bytes));

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let head = format!(
            "PUT /blob/{hex_id} HTTP/1.1\r\nHost: blobd.test\r\nContent-Length: {}\r\n\r\n",
            bytes.len()
        );
        stream.write_all(head.as_bytes()).unwrap();
        // Drip: one byte every 200 ms — never idle for 30 s, but the
        // 1 s total deadline passes mid-body.
        for _ in 0..3 {
            stream.write_all(&bytes[..1]).unwrap();
            std::thread::sleep(Duration::from_millis(200));
        }
        let (status, _, body) = read_response(&mut stream, false);
        assert_eq!(status, 408, "{}", String::from_utf8_lossy(&body));
        assert!(
            String::from_utf8_lossy(&body).contains("deadline"),
            "{body:?}"
        );

        // Staging deleted, no CAS entry, quota reservation released.
        assert!(tmp_is_empty(&store));
        assert!(!blob::exists(&store.blobs_root(), &blob::hash_bytes(&bytes)).unwrap());
        let report = store.quota_report(None).unwrap();
        assert_eq!(report.total.reserved, 0, "the reservation released");
    }

    // ---- Lane idempotence: PUT of a hash the CAS already holds ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn put_of_present_hash_answers_200_without_reading_the_body() {
        let (dir, store, addr) = test_lane(options()).await;
        let bytes = pseudo_random(64 * 1024, 0x01D0);
        let src = dir.path().join("present.bin");
        std::fs::write(&src, &bytes).unwrap();
        let outcome = store
            .put(&src, &crate::core::store::PutOptions::new("filesd"))
            .unwrap();
        let hash = outcome.reference.hash;
        let path = format!("/blob/{}", blob::hex(&hash));

        // Declare 10 MiB, send 3 bytes, and expect the 200 anyway: the
        // hash is the identity, so the body is never consumed (a server
        // that tried to read it would block on the missing bytes and
        // the 5-second read timeout below would fire instead).
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let head =
            format!("PUT {path} HTTP/1.1\r\nHost: blobd.test\r\nContent-Length: 10485760\r\n\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(b"abc").unwrap();
        let (status, headers, body) = read_response(&mut stream, false);
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
        assert_eq!(header_value(&headers, "content-type"), "application/json");
        let reference: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reference["blob"], format!("b3:{}", blob::hex(&hash)));
        assert_eq!(reference["size"], bytes.len() as u64);

        // Pinned to the lane owner beside the original pin.
        let stat = store.stat(&hash).unwrap();
        assert!(stat.pins.contains(&"filesd".to_string()));
        assert!(stat.pins.contains(&"lane:127.0.0.1".to_string()));
    }

    // ---- POST: origin and stat ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn post_201_reference_origin_is_the_node_name_and_stat_sees_it() {
        let (_dir, store, addr) = test_lane(options()).await;
        let bytes = pseudo_random(4096, 0xB057);
        let (status, _, body) = request(
            addr,
            "POST",
            "/blob",
            &[
                ("X-Mix-Mime", "image/png"),
                ("X-Mix-Name", "shot.png"),
                ("X-Mix-Owner", "capture"),
            ],
            &bytes,
        );
        assert_eq!(status, 201, "{}", String::from_utf8_lossy(&body));
        let reference: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(reference["origin"], "testnode");
        assert_eq!(reference["mime"], "image/png");
        assert_eq!(reference["name"], "shot.png");
        assert_eq!(reference["size"], bytes.len() as u64);

        let hash = blob::from_hex(
            reference["blob"]
                .as_str()
                .unwrap()
                .strip_prefix("b3:")
                .unwrap(),
        )
        .unwrap();
        assert_eq!(hash, blob::hash_bytes(&bytes));
        let stat = store.stat(&hash).unwrap();
        assert!(stat.present);
        assert_eq!(stat.mime.as_deref(), Some("image/png"));
        assert_eq!(stat.pins, vec!["capture".to_string()]);
        assert_eq!(stat.origin.as_deref(), Some("testnode"));

        // And the lane serves what the POST landed.
        let (status, headers, body) = request(
            addr,
            "GET",
            &format!("/blob/{}", blob::hex(&hash)),
            &[("Range", "bytes=0-99")],
            b"",
        );
        assert_eq!(status, 206);
        assert_eq!(header_value(&headers, "content-type"), "image/png");
        assert_eq!(body, bytes[..100]);
    }

    // ---- Gate arm 6: mesh bind proof (unit tests on the pure function) ----

    #[test]
    fn arm6_bind_is_mesh_fails_closed() {
        let mesh = "10.42.0.5";
        // Only the node's own mesh address passes.
        assert!(bind_is_mesh("10.42.0.5:4210", mesh));
        assert!(bind_is_mesh("[fd00::5]:4210", "fd00::5"));
        // Unspecified, loopback, another interface: all refuse.
        assert!(!bind_is_mesh("0.0.0.0:4210", mesh));
        assert!(!bind_is_mesh("[::]:4210", mesh));
        assert!(!bind_is_mesh("127.0.0.1:4210", mesh));
        assert!(!bind_is_mesh("[::1]:4210", mesh));
        assert!(!bind_is_mesh("10.42.0.6:4210", mesh));
        assert!(!bind_is_mesh("192.168.1.10:4210", mesh));
        // Unparseable bind, absent or unparseable mesh_addr: fail closed.
        assert!(!bind_is_mesh("10.42.0.5", mesh));
        assert!(!bind_is_mesh("not-an-addr:4210", mesh));
        assert!(!bind_is_mesh("10.42.0.5:4210", ""));
        assert!(!bind_is_mesh("10.42.0.5:4210", "mesh.invalid"));
    }

    /// Each `bind` is refused as `class` although `mesh_addr` is the same
    /// address: the class check does not lean on the equality check.
    fn assert_refused_as(class: &str, binds: &[(&str, &str)]) {
        for (bind, mesh_addr) in binds {
            match prove_mesh_bind(bind, mesh_addr) {
                Err(LaneBindError::NotInner(got)) => {
                    assert_eq!(got, class, "{bind} with mesh_addr {mesh_addr}")
                }
                other => panic!(
                    "{bind} with mesh_addr {mesh_addr}: want NotInner({class}), got {other:?}"
                ),
            }
            assert!(!bind_is_mesh(bind, mesh_addr), "{bind} passed");
        }
    }

    #[test]
    fn bind_proof_refuses_loopback_even_as_mesh_addr() {
        assert_refused_as(
            "loopback",
            &[
                ("127.0.0.1:4210", "127.0.0.1"),
                ("127.10.0.1:4210", "127.10.0.1"),
                ("[::1]:4210", "::1"),
            ],
        );
    }

    #[test]
    fn bind_proof_refuses_link_local_even_as_mesh_addr() {
        assert_refused_as(
            "link-local",
            &[
                ("169.254.10.20:4210", "169.254.10.20"),
                ("[fe80::1]:4210", "fe80::1"),
            ],
        );
    }

    #[test]
    fn bind_proof_refuses_multicast_even_as_mesh_addr() {
        assert_refused_as(
            "multicast",
            &[
                ("224.0.0.251:4210", "224.0.0.251"),
                ("239.1.2.3:4210", "239.1.2.3"),
                ("[ff02::1]:4210", "ff02::1"),
            ],
        );
    }

    #[test]
    fn bind_proof_refuses_unspecified_even_as_mesh_addr() {
        assert_refused_as(
            "unspecified",
            &[("0.0.0.0:4210", "0.0.0.0"), ("[::]:4210", "::")],
        );
    }

    #[test]
    fn bind_proof_refuses_broadcast_even_as_mesh_addr() {
        assert_refused_as("broadcast", &[("255.255.255.255:4210", "255.255.255.255")]);
    }

    #[test]
    fn bind_proof_refuses_non_private_even_as_mesh_addr() {
        assert_refused_as(
            "non-private",
            &[
                // RFC 5737 documentation ranges stand in for public space.
                ("192.0.2.5:4210", "192.0.2.5"),
                ("198.51.100.7:4210", "198.51.100.7"),
                ("203.0.113.9:4210", "203.0.113.9"),
                // Just outside RFC 1918 and RFC 6598.
                ("172.32.0.1:4210", "172.32.0.1"),
                ("172.15.255.254:4210", "172.15.255.254"),
                ("100.63.255.254:4210", "100.63.255.254"),
                ("100.128.0.1:4210", "100.128.0.1"),
                ("11.0.0.1:4210", "11.0.0.1"),
                // Global IPv6 and an IPv4-mapped private address.
                ("[2001:db8::5]:4210", "2001:db8::5"),
                ("[::ffff:10.42.0.5]:4210", "::ffff:10.42.0.5"),
                // Beside the ULA and link-local blocks, in neither.
                ("[fb00::1]:4210", "fb00::1"),
                ("[fe00::1]:4210", "fe00::1"),
                ("[fec0::1]:4210", "fec0::1"),
            ],
        );
    }

    #[test]
    fn bind_proof_passes_rfc1918_rfc6598_and_ula() {
        for (bind, mesh_addr) in [
            // RFC 1918, all three blocks and their edges.
            ("10.42.0.5:4210", "10.42.0.5"),
            ("10.255.255.254:4210", "10.255.255.254"),
            ("172.16.0.1:4210", "172.16.0.1"),
            ("172.31.255.254:4210", "172.31.255.254"),
            ("192.168.7.9:4210", "192.168.7.9"),
            // RFC 6598 shared address space, both edges.
            ("100.64.0.1:4210", "100.64.0.1"),
            ("100.127.255.254:4210", "100.127.255.254"),
            // IPv6 unique local addresses (fc00::/7).
            ("[fd00::5]:4210", "fd00::5"),
            ("[fc00::7]:4210", "fc00::7"),
        ] {
            assert!(
                matches!(prove_mesh_bind(bind, mesh_addr), Ok(())),
                "{bind} with mesh_addr {mesh_addr} should pass"
            );
        }
        // A private address still has to be this node's mesh_addr.
        assert!(matches!(
            prove_mesh_bind("100.64.0.1:4210", "100.64.0.2"),
            Err(LaneBindError::NotMesh)
        ));
        assert!(matches!(
            prove_mesh_bind("[fd00::5]:4210", "fd00::6"),
            Err(LaneBindError::NotMesh)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mesh_proven_bind_refuses_before_binding_and_serves_once_proven() {
        // m9: serve_lane takes only a MeshProvenBind, and its public
        // constructor is the proof. A refused bind opens no socket.
        let taken = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let busy = taken.local_addr().unwrap();
        // The port is already bound, so an attempt to bind would be Io:
        // NotMesh / NotInner prove the proof ran first.
        assert!(matches!(
            MeshProvenBind::bind(busy, "192.168.7.9").await,
            Err(LaneBindError::NotInner("loopback"))
        ));
        // Loopback is refused even when mesh_addr is loopback (the desk
        // image default) — still before any socket.
        assert!(matches!(
            MeshProvenBind::bind(busy, "127.0.0.1").await,
            Err(LaneBindError::NotInner("loopback"))
        ));
        assert!(matches!(
            MeshProvenBind::bind("0.0.0.0:0".parse().unwrap(), "0.0.0.0").await,
            Err(LaneBindError::NotInner("unspecified"))
        ));
        drop(taken);

        // A private bind passes the proof and reaches the kernel: Ok if
        // this host owns the address, Io if it does not, never a refusal.
        for (bind, mesh_addr) in [
            ("10.255.254.253:0", "10.255.254.253"),
            ("100.127.254.253:0", "100.127.254.253"),
            ("[fd00::fe:fd]:0", "fd00::fe:fd"),
        ] {
            match MeshProvenBind::bind(bind.parse().unwrap(), mesh_addr).await {
                Ok(_) | Err(LaneBindError::Io(_)) => {}
                Err(other) => panic!("{bind}: the proof refused a private bind: {other:?}"),
            }
        }

        // Serving: production cannot build a loopback MeshProvenBind, so
        // the serve half uses the test-only constructor.
        let dir = tempfile::TempDir::new().unwrap();
        let store = Arc::new(Store::open(dir.path(), options()).unwrap());
        let proven = MeshProvenBind::loopback_for_tests().await.unwrap();
        let addr = proven.local_addr().unwrap();
        tokio::spawn(serve_lane(proven, store, 1, Duration::from_secs(60)));
        let missing = format!("/blob/{}", blob::hex(&blob::hash_bytes(b"absent")));
        let (status, _, _) =
            tokio::task::spawn_blocking(move || request(addr, "GET", &missing, &[], b""))
                .await
                .unwrap();
        assert_eq!(status, 404);
    }

    // ---- HEAD mirrors GET; 404 and 416 shapes ----

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn present_hash_put_by_an_over_cap_owner_is_413() {
        // F6 on the already-present path: the pin pays its cap, and the
        // refusal is the quota band (413), not a 500.
        let options = StoreOptions {
            owner_limits: BTreeMap::from([("tiny".to_string(), 10)]),
            ..options()
        };
        let (_dir, store, addr) = test_lane(options).await;
        let bytes = pseudo_random(100, 0x7C4F);
        let hash = blob::put(&store.blobs_root(), &bytes).unwrap();
        store.pin(&hash, "web").unwrap();
        let (status, _, body) = request(
            addr,
            "PUT",
            &format!("/blob/{}", blob::hex(&hash)),
            &[("X-Mix-Owner", "tiny")],
            b"",
        );
        assert_eq!(status, 413, "{}", String::from_utf8_lossy(&body));
        assert!(String::from_utf8_lossy(&body).contains("quota"));
        assert_eq!(store.stat(&hash).unwrap().pins, ["web"]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn head_mirrors_get_and_error_shapes() {
        let (_dir, _store, addr) = test_lane(options()).await;
        let bytes = pseudo_random(8192, 0x4EA2);
        let hash = blob::hash_bytes(&bytes);
        let (status, _, _) = request(
            addr,
            "PUT",
            &format!("/blob/{}", blob::hex(&hash)),
            &[],
            &bytes,
        );
        assert_eq!(status, 201);
        let path = format!("/blob/{}", blob::hex(&hash));

        let (.., get_headers, _) = request(addr, "GET", &path, &[], b"");
        let (status, head_headers, body) = request(addr, "HEAD", &path, &[], b"");
        assert_eq!(status, 200);
        assert!(body.is_empty(), "HEAD carries no body");
        for name in [
            "content-length",
            "content-type",
            "etag",
            "accept-ranges",
            "cache-control",
        ] {
            assert_eq!(
                header_value(&get_headers, name),
                header_value(&head_headers, name),
                "HEAD must mirror GET's {name}"
            );
        }
        assert_eq!(header_value(&head_headers, "content-length"), "8192");

        // Unknown hash → 404 with the command-style error token.
        let (status, _, body) = request(
            addr,
            "GET",
            "/blob/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            &[],
            b"",
        );
        assert_eq!(status, 404);
        assert!(String::from_utf8_lossy(&body).contains("not_present"));

        // A non-hash id → 400.
        let (status, _, body) = request(addr, "GET", "/blob/b3:not-hex-at-all", &[], b"");
        assert_eq!(status, 400);
        assert!(String::from_utf8_lossy(&body).contains("invalid blob id"));

        // Start at EOF → 416 with bytes */size.
        let (status, headers, _) = request(addr, "GET", &path, &[("Range", "bytes=8192-")], b"");
        assert_eq!(status, 416);
        assert_eq!(header_value(&headers, "content-range"), "bytes */8192");

        // A zero suffix → 416.
        let (status, _, _) = request(addr, "GET", &path, &[("Range", "bytes=-0")], b"");
        assert_eq!(status, 416);

        // Malformed and multi-range specs are ignored: whole blob, 200.
        let (status, _, body) = request(addr, "GET", &path, &[("Range", "bytes=9000-1")], b"");
        assert_eq!(status, 200);
        assert_eq!(body.len(), 8192);
        let (status, _, body) = request(addr, "GET", &path, &[("Range", "bytes=0-1,3-4")], b"");
        assert_eq!(status, 200);
        assert_eq!(body.len(), 8192);

        // A past-EOF last byte is clamped: whole-file 206.
        let (status, headers, body) =
            request(addr, "GET", &path, &[("Range", "bytes=0-99999999")], b"");
        assert_eq!(status, 206);
        assert_eq!(header_value(&headers, "content-range"), "bytes 0-8191/8192");
        assert_eq!(body.len(), 8192);

        // Numbers past u64 (F1): every position overflows — the header
        // is ignored, never a panic on remote input.
        for spec in [
            "bytes=-99999999999999999999999999",
            "bytes=99999999999999999999999999-",
            "bytes=0-99999999999999999999999999",
        ] {
            let (status, _, body) = request(addr, "GET", &path, &[("Range", spec)], b"");
            assert_eq!(status, 200, "{spec} must be ignored");
            assert_eq!(body.len(), 8192, "{spec} serves the whole blob");
        }
    }
}

/// `lane_auth`: who may write. The lane's "own address" is injected, so
/// one loopback client stands for a same-node writer or a remote host.
#[cfg(test)]
mod lane_auth_tests {
    use super::test_support::{options, pseudo_random};
    use super::*;
    use crate::core::store::{StoreOptions, UploadCreate};
    use futures_util::StreamExt;
    use std::net::Ipv4Addr;
    use std::path::PathBuf;
    use tempfile::TempDir;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpSocket, TcpStream};

    /// Every test client connects from here.
    const HERE: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    /// An own address no test client has: a lane that owns it sees them
    /// all as remote.
    const ELSEWHERE: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 42, 0, 5));

    struct Rig {
        _dir: TempDir,
        store: Arc<Store>,
        lane: Arc<Lane>,
        addr: SocketAddr,
        /// Request-body bytes the lane has read.
        read: Arc<AtomicU64>,
    }

    async fn rig(options: StoreOptions, auth: LaneAuth, own: IpAddr) -> Rig {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(Store::open(dir.path().join("store"), options).unwrap());
        let lane = Arc::new(Lane::new(
            Arc::clone(&store),
            1,
            Duration::from_secs(60),
            auth,
            own,
        ));
        let read = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&read);
        // Outermost, so it wraps the body before the lane sees the request.
        let router = lane_router(Arc::clone(&lane)).layer(axum::middleware::from_fn(
            move |request: Request, next: Next| {
                let counter = Arc::clone(&counter);
                async move {
                    let request = request.map(|body| {
                        Body::from_stream(body.into_data_stream().inspect(move |chunk| {
                            if let Ok(chunk) = chunk {
                                counter.fetch_add(chunk.len() as u64, Ordering::SeqCst);
                            }
                        }))
                    });
                    next.run(request).await
                }
            },
        ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let service = router.into_make_service_with_connect_info::<SocketAddr>();
            if let Err(error) = axum::serve(listener, service).await {
                eprintln!("test lane stopped: {error}");
            }
        });
        Rig {
            _dir: dir,
            store,
            lane,
            addr,
            read,
        }
    }

    struct Answer {
        status: u16,
        /// The response head, lowercased.
        head: String,
        body: Vec<u8>,
    }

    /// Send `wire` and read the whole response.
    async fn send(mut stream: TcpStream, wire: &[u8]) -> Answer {
        stream.write_all(wire).await.unwrap();
        let mut response = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut response))
            .await
            .expect("the lane did not answer")
            .unwrap();
        let split = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("a response head");
        let head = String::from_utf8_lossy(&response[..split]).to_ascii_lowercase();
        Answer {
            status: head.split(' ').nth(1).unwrap().parse().unwrap(),
            head,
            body: response[split + 4..].to_vec(),
        }
    }

    /// Head and body in one write: a refusal is sent without the lane
    /// reading the body, so a second write could find the socket closed.
    fn wire(method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut head = format!("{method} {path} HTTP/1.1\r\nHost: blobd.test\r\n");
        for (name, value) in headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str(&format!(
            "Connection: close\r\nContent-Length: {}\r\n\r\n",
            body.len()
        ));
        let mut wire = head.into_bytes();
        wire.extend_from_slice(body);
        wire
    }

    async fn request(
        addr: SocketAddr,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Answer {
        let stream = TcpStream::connect(addr).await.unwrap();
        send(stream, &wire(method, path, headers, body)).await
    }

    fn assert_refused(answer: &Answer, what: &str) {
        assert_eq!(answer.status, 401, "{what}");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&answer.body).unwrap(),
            crate::refusal::ticket_required(),
            "{what}"
        );
        assert!(answer.head.contains("cache-control: no-store"), "{what}");
    }

    /// Every file under the CAS root: blobs, staging and sessions.
    fn files(dir: &Path) -> Vec<(PathBuf, u64)> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).into_iter().flatten() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                out.extend(files(&entry.path()));
            } else {
                out.push((entry.path(), entry.metadata().unwrap().len()));
            }
        }
        out.sort();
        out
    }

    fn session(owner: &str, size: u64) -> UploadCreate {
        UploadCreate {
            owner: owner.into(),
            size,
            expected_hash: None,
            mime: "application/octet-stream".into(),
            name: None,
            key: None,
        }
    }

    fn blob_path(bytes: &[u8]) -> String {
        format!("/blob/{}", blob::hex(&blob::hash_bytes(bytes)))
    }

    /// Method, path, headers, body.
    type Write = (
        &'static str,
        String,
        Vec<(&'static str, String)>,
        &'static [u8],
    );

    /// Every kind of write, against a session `id` of 3 bytes and a blob
    /// `present` already in the CAS.
    fn writes(id: &str, present: &[u8]) -> Vec<Write> {
        let owner = || ("X-Mix-Owner", "maild:1".to_string());
        vec![
            ("PUT", blob_path(b"new"), vec![owner()], b"new"),
            ("PUT", blob_path(present), vec![owner()], b""),
            ("POST", "/blob".into(), vec![owner()], b"new"),
            ("POST", blob_path(b"new"), vec![owner()], b"new"),
            (
                "POST",
                "/blob/uploads".into(),
                vec![owner(), ("X-Mix-Size", "3".to_string())],
                b"",
            ),
            (
                "PATCH",
                format!("/blob/uploads/{id}"),
                vec![("Content-Range", "bytes 0-2/3".to_string())],
                b"abc",
            ),
            ("POST", format!("/blob/uploads/{id}/commit"), vec![], b""),
            ("DELETE", format!("/blob/uploads/{id}"), vec![], b""),
            ("OPTIONS", "/blob/uploads".into(), vec![], b""),
        ]
    }

    async fn assert_every_write_refused(rig: &Rig, id: &str, present: &[u8]) {
        for (method, path, headers, body) in writes(id, present) {
            let headers: Vec<(&str, &str)> =
                headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
            let answer = request(rig.addr, method, &path, &headers, body).await;
            assert_refused(&answer, &format!("{method} {path}"));
        }
        assert_eq!(rig.read.load(Ordering::SeqCst), 0, "a body byte was read");
    }

    #[tokio::test]
    async fn remote_writes_are_refused_and_change_nothing() {
        // Room and free slots: without the refusal these would all land.
        let rig = rig(options(), LaneAuth::LocalWrites, ELSEWHERE).await;
        let present = pseudo_random(64, 1);
        let hash = blob::put(&rig.store.blobs_root(), &present).unwrap();
        let (open, _) = rig.store.upload_create(&session("maild:1", 3)).unwrap();
        let state = || {
            let quota = rig.store.quota_report(None).unwrap().total;
            (
                (quota.used, quota.reserved),
                rig.store.upload_list(None).unwrap().len(),
                files(&rig.store.blobs_root()),
                rig.store.stat(&hash).unwrap().pins,
            )
        };
        let before = state();
        assert_every_write_refused(&rig, &open.id, &present).await;
        assert_eq!(state(), before);
        assert_eq!(rig.store.upload_status(&open.id).unwrap().offset, 0);
    }

    #[tokio::test]
    async fn the_refusal_comes_before_quota_and_slots() {
        // One session holds the whole quota and every slot is taken: a
        // request that reached either would answer 413 or 503.
        let mut full = options();
        full.quota_total_bytes = 3;
        let rig = rig(full, LaneAuth::LocalWrites, ELSEWHERE).await;
        let (open, _) = rig.store.upload_create(&session("maild:1", 3)).unwrap();
        let _uploads = Arc::clone(&rig.lane.uploads)
            .try_acquire_many_owned(1)
            .unwrap();
        let _controls = Arc::clone(&rig.lane.controls)
            .try_acquire_many_owned(16)
            .unwrap();
        assert_every_write_refused(&rig, &open.id, b"gone").await;
    }

    #[tokio::test]
    async fn no_header_lets_a_remote_peer_write() {
        let rig = rig(options(), LaneAuth::LocalWrites, ELSEWHERE).await;
        let present = pseudo_random(64, 2);
        let hash = blob::put(&rig.store.blobs_root(), &present).unwrap();
        let own = ELSEWHERE.to_string();
        let mut answers = Vec::new();
        for header in [
            ("X-Mix-Owner", "maild:1"),
            ("X-Mixos-Owner", "webd"),
            ("X-Forwarded-For", own.as_str()),
            ("X-Real-IP", own.as_str()),
            ("Host", own.as_str()),
        ] {
            // A present and an absent hash answer alike: no oracle.
            for path in [blob_path(&present), blob_path(b"absent")] {
                let answer = request(rig.addr, "PUT", &path, &[header], b"").await;
                assert_refused(&answer, header.0);
                answers.push(answer.body);
            }
        }
        answers.dedup();
        assert_eq!(answers.len(), 1);
        assert!(rig.store.stat(&hash).unwrap().pins.is_empty());
    }

    #[tokio::test]
    async fn a_refused_client_is_never_asked_for_its_body() {
        let rig = rig(options(), LaneAuth::LocalWrites, ELSEWHERE).await;
        let stream = TcpStream::connect(rig.addr).await.unwrap();
        // The first response line is the refusal, not `100 Continue`,
        // and it arrives with none of the declared megabyte sent.
        let head = "POST /blob HTTP/1.1\r\nHost: blobd.test\r\nExpect: 100-continue\r\n\
                    Connection: close\r\nContent-Length: 1048576\r\n\r\n";
        let answer = send(stream, head.as_bytes()).await;
        assert_refused(&answer, "expect");
    }

    /// A whole-body `PUT`, a `POST` and a session to its end.
    async fn assert_writes_served(rig: &Rig) {
        let owner = ("X-Mix-Owner", "maild:1");
        let put = request(rig.addr, "PUT", &blob_path(b"put"), &[owner], b"put").await;
        assert_eq!(put.status, 201);
        let post = request(rig.addr, "POST", "/blob", &[owner], b"posted").await;
        assert_eq!(post.status, 201);
        let created = request(
            rig.addr,
            "POST",
            "/blob/uploads",
            &[owner, ("X-Mix-Size", "3")],
            b"",
        )
        .await;
        assert_eq!(created.status, 201);
        let created: serde_json::Value = serde_json::from_slice(&created.body).unwrap();
        let url = format!("/blob/uploads/{}", created["upload"].as_str().unwrap());
        let range = ("Content-Range", "bytes 0-2/3");
        let patched = request(rig.addr, "PATCH", &url, &[range], b"abc").await;
        assert_eq!(patched.status, 200);
        let commit = format!("{url}/commit");
        for status in [201, 200] {
            let done = request(rig.addr, "POST", &commit, &[], b"").await;
            assert_eq!(done.status, status);
        }
        let deleted = request(rig.addr, "DELETE", &url, &[], b"").await;
        assert_eq!(deleted.status, 204);
        assert_eq!(rig.read.load(Ordering::SeqCst), 3 + 6 + 3);
        assert_eq!(rig.store.quota_report(None).unwrap().total.used, 3 + 6 + 3);
    }

    #[tokio::test]
    async fn a_same_address_peer_writes_as_before() {
        let rig = rig(options(), LaneAuth::LocalWrites, HERE).await;
        assert_writes_served(&rig).await;
    }

    #[tokio::test]
    async fn off_serves_a_remote_writer() {
        let rig = rig(options(), LaneAuth::Off, ELSEWHERE).await;
        assert_writes_served(&rig).await;
    }

    #[tokio::test]
    async fn reads_are_unchanged_for_a_remote_peer() {
        let rig = rig(options(), LaneAuth::LocalWrites, ELSEWHERE).await;
        let bytes = pseudo_random(4096, 3);
        let hash = blob::put(&rig.store.blobs_root(), &bytes).unwrap();
        rig.store.pin(&hash, "web").unwrap();
        let path = blob_path(&bytes);
        let whole = request(rig.addr, "GET", &path, &[], b"").await;
        assert_eq!((whole.status, whole.body), (200, bytes.clone()));
        let range = [("Range", "bytes=10-19")];
        let part = request(rig.addr, "GET", &path, &range, b"").await;
        assert_eq!((part.status, part.body), (206, bytes[10..20].to_vec()));
        assert!(part.head.contains("content-range: bytes 10-19/4096"));
        let head = request(rig.addr, "HEAD", &path, &[], b"").await;
        assert_eq!(head.status, 200);
        assert!(head.head.contains("content-length: 4096"));
        let missing = request(rig.addr, "GET", &blob_path(b"absent"), &[], b"").await;
        assert_eq!(missing.status, 404);
        let (open, _) = rig.store.upload_create(&session("maild:1", 3)).unwrap();
        let url = format!("/blob/uploads/{}", open.id);
        let status = request(rig.addr, "HEAD", &url, &[], b"").await;
        assert_eq!(status.status, 200);
        assert!(status.head.contains("x-mix-offset: 0"));
    }

    /// The production wiring, with a real second source address: the
    /// served lane takes its own address from its listener.
    #[tokio::test]
    async fn the_served_lane_owns_its_bound_address_and_no_other() {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(Store::open(dir.path().join("store"), options()).unwrap());
        let proven = MeshProvenBind::loopback_for_tests().await.unwrap();
        let addr = proven.local_addr().unwrap();
        tokio::spawn(serve_lane(proven, store, 1, Duration::from_secs(60)));
        let from = |source: [u8; 4]| async move {
            let socket = TcpSocket::new_v4().unwrap();
            socket.bind(SocketAddr::from((source, 0))).unwrap();
            let stream = socket.connect(addr).await.unwrap();
            send(stream, &wire("PUT", &blob_path(b"abc"), &[], b"abc")).await
        };
        assert_refused(&from([127, 0, 0, 2]).await, "another address");
        assert_eq!(from([127, 0, 0, 1]).await.status, 201);
    }
}
