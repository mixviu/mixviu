// SPDX-License-Identifier: MIT OR Apache-2.0
//! App-owned HTTP streams. No reconnection or silence policy.
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

struct State {
    next: u64,
    active: BTreeMap<String, (u64, oneshot::Sender<()>)>,
    events: VecDeque<(u64, Value)>,
}
struct Inner {
    state: Mutex<State>,
    wake: crate::runtime::Wake,
}
#[derive(Clone)]
pub struct Streams(Arc<Inner>);
pub(crate) struct Lease {
    streams: Streams,
    generation: u64,
}
impl Drop for Lease {
    fn drop(&mut self) {
        let mut s = self.streams.0.state.lock().unwrap();
        s.active.retain(|_, (g, _)| *g != self.generation);
        s.events.retain(|(g, _)| *g != self.generation);
    }
}
fn error(msg: impl Into<String>) -> mix::MixError {
    mix::MixError::RuntimeError {
        msg: msg.into(),
        span: None,
    }
}
impl Streams {
    pub fn new(wake: crate::runtime::Wake) -> Self {
        Self(Arc::new(Inner {
            state: Mutex::new(State {
                next: 0,
                active: BTreeMap::new(),
                events: VecDeque::new(),
            }),
            wake,
        }))
    }
    pub(crate) fn bindings(
        &self,
        generation: u64,
    ) -> (mix::evaluator::ExtFn, mix::evaluator::ExtFn) {
        let lease = Arc::new(Lease {
            streams: self.clone(),
            generation,
        });
        let open = lease.clone();
        let start = mix::sync_ext(move |args| {
            let [request] = args.as_slice() else {
                return Err(error("viu_http_stream expects one request map"));
            };
            let id = open
                .streams
                .start(generation, &crate::runtime::to_json(request)?)?;
            Ok(mix::value::Value::String(id))
        });
        let close = mix::sync_ext(move |args| {
            let [mix::value::Value::String(id)] = args.as_slice() else {
                return Err(error("viu_http_stream_close expects one string id"));
            };
            Ok(mix::value::Value::Bool(lease.streams.close(generation, id)))
        });
        (start, close)
    }
    pub fn start(&self, generation: u64, request: &Value) -> mix::MixResult<String> {
        let call = crate::http::prepare(request, true)?.call;
        let (cancel, cancelled) = oneshot::channel();
        let mut s = self.0.state.lock().unwrap();
        if s.events.len() >= 128 {
            return Err(error("HTTP stream delivery capacity exceeded"));
        }
        if s.active.len() >= 4 {
            return Err(error("HTTP stream capacity exceeded (4 per app)"));
        }
        s.next += 1;
        let id = format!("http-{}", s.next);
        s.active.insert(id.clone(), (generation, cancel));
        let weak = Arc::downgrade(&self.0);
        let task_id = id.clone();
        if std::thread::Builder::new()
            .name("viu-http-stream".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                let reason = match rt {
                    Ok(rt) => rt.block_on(async {
                        tokio::select! {
                            biased;
                            _ = cancelled => "closed".to_owned(),
                            reason = read(call, &weak, generation, &task_id) => reason,
                        }
                    }),
                    Err(_) => "error: HTTP stream runtime setup failed".into(),
                };
                if let Some(inner) = weak.upgrade() {
                    let mut s = inner.state.lock().unwrap();
                    // An explicit close has already queued its terminal event.
                    if s.active.remove(&task_id).is_some() {
                        s.events.push_back((
                            generation,
                            json!({"id":task_id,"kind":"closed","reason":reason}),
                        ));
                        drop(s);
                        (inner.wake)();
                    }
                }
            })
            .is_err()
        {
            s.active.remove(&id);
            return Err(error("HTTP stream worker setup failed"));
        }
        Ok(id)
    }
    pub fn close(&self, generation: u64, id: &str) -> bool {
        let mut s = self.0.state.lock().unwrap();
        if !s.active.get(id).is_some_and(|(g, _)| *g == generation) {
            return false;
        }
        s.active.remove(id);
        s.events.push_back((
            generation,
            json!({"id":id,"kind":"closed","reason":"closed"}),
        ));
        drop(s);
        (self.0.wake)();
        true
    }
    pub(crate) fn deliver(&self, generation: u64, mut notify: impl FnMut(Value) -> bool) {
        let mut s = self.0.state.lock().unwrap();
        while let Some((g, body)) = s.events.front() {
            if *g == generation && !notify(body.clone()) {
                break;
            }
            s.events.pop_front();
        }
    }
}
fn emit(owner: &Weak<Inner>, generation: u64, id: &str, mut value: Value) -> bool {
    let Some(inner) = owner.upgrade() else {
        return false;
    };
    let mut s = inner.state.lock().unwrap();
    if !s.active.contains_key(id) {
        return false;
    }
    // Bound retained delivery as well as parsing; a stalled app cannot grow memory.
    if s.events.len() >= 128 {
        return false;
    }
    value["id"] = json!(id);
    s.events.push_back((generation, value));
    drop(s);
    (inner.wake)();
    true
}
async fn read(
    call: reqwest::RequestBuilder,
    owner: &Weak<Inner>,
    generation: u64,
    id: &str,
) -> String {
    let mut response = match tokio::time::timeout(Duration::from_secs(15), call.send()).await {
        Ok(Ok(response)) => response,
        _ => return "error: HTTP stream connection failed".into(),
    };
    let status = response.status().as_u16();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("");
    if !emit(
        owner,
        generation,
        id,
        json!({"kind":"open","status":status,"content_type":content_type}),
    ) {
        return "limit: delivery".into();
    }
    if status != 200
        || !content_type
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("text/event-stream")
    {
        return "eof".into();
    }
    let mut parser = crate::sse::Parser::default();
    let mut alive: Option<Instant> = None;
    loop {
        match response.chunk().await {
            Ok(Some(bytes)) => {
                let mut delivered = true;
                let result = parser.feed(&bytes, |event| {
                    if event["kind"] == "alive" {
                        let now = Instant::now();
                        if alive.is_some_and(|at| now.duration_since(at) < Duration::from_secs(1)) {
                            return;
                        }
                        alive = Some(now);
                    }
                    delivered &= emit(owner, generation, id, event);
                });
                if let Err(limit) = result {
                    return format!("limit: {limit}");
                }
                if !delivered {
                    return "limit: delivery".into();
                }
            }
            Ok(None) => return "eof".into(),
            Err(_) => return "error: HTTP stream response interrupted".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    fn next(streams: &Streams) -> Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some((_, v)) = streams.0.state.lock().unwrap().events.pop_front() {
                return v;
            }
            assert!(Instant::now() < deadline, "stream event timed out");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    #[test]
    fn sockets_chunks_comments_status_limits_close_and_capacity() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            for case in 0..3 {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut b = [0];
                    assert_eq!(socket.read(&mut b).unwrap(), 1);
                    request.push(b[0]);
                }
                assert!(
                    String::from_utf8_lossy(&request)
                        .to_ascii_lowercase()
                        .contains("accept: text/event-stream")
                );
                let body = match case {
                    0 => ":ping\n:another\ndata: first\n\ndata: second\n\n".to_owned(),
                    1 => String::new(),
                    _ => format!(
                        "{}data: x\n\n",
                        format!("data:{}\n", "x".repeat(8187)).repeat(8)
                    ),
                };
                write!(socket,"HTTP/1.1 {}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", if case == 1 {"401 Unauthorized"} else {"200 OK"}, body.len()).unwrap();
                for chunk in body.as_bytes().chunks(7) {
                    if socket.write_all(chunk).is_err() {
                        break;
                    }
                }
            }
        });
        let streams = Streams::new(Arc::new(|| {}));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _enter = rt.enter();
        for case in 0..3 {
            let id = streams.start(1, &json!({"url":url})).unwrap();
            let open = next(&streams);
            assert_eq!(open["id"], id);
            assert_eq!(open["kind"], "open");
            assert_eq!(open["status"], if case == 1 { 401 } else { 200 });
            if case == 0 {
                assert_eq!(next(&streams)["kind"], "alive");
                assert_eq!(next(&streams)["data"], "first");
                assert_eq!(next(&streams)["data"], "second");
            }
            let closed = next(&streams);
            assert_eq!(closed["kind"], "closed");
            assert_eq!(
                closed["reason"],
                if case == 2 { "limit: event" } else { "eof" }
            );
            assert!(!streams.close(1, &id));
        }
        server.join().unwrap();
        // Hold TCP connections without headers: close must cancel opening too.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let ids: Vec<_> = (0..4)
            .map(|_| streams.start(1, &json!({"url":url})).unwrap())
            .collect();
        assert!(streams.start(1, &json!({"url":url})).is_err());
        for id in ids {
            assert!(streams.close(1, &id));
            assert!(!streams.close(1, &id));
            let event = next(&streams);
            assert_eq!(event, json!({"id":id,"kind":"closed","reason":"closed"}));
        }
    }
    #[test]
    fn retiring_generation_cancels_and_discards_queued_events() {
        let streams = Streams::new(Arc::new(|| {}));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _enter = rt.enter();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let lease = streams.bindings(7);
        streams
            .start(
                7,
                &json!({"url":format!("http://{}",listener.local_addr().unwrap())}),
            )
            .unwrap();
        drop(lease);
        assert!(streams.0.state.lock().unwrap().active.is_empty());
        assert!(streams.0.state.lock().unwrap().events.is_empty());
        assert!(
            streams
                .start(8, &json!({"url":"https://example.test", "method":"POST"}))
                .is_err()
        );
    }
}
