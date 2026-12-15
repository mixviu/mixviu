// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixos.dev>
//! The blocking HTTP wire operation exchanges owned Rust records only.
//! Both the serial builtin and Class C worker render results on the evaluator.
use super::*;
use std::time::{Duration, Instant};

pub(super) enum Body {
    Text(String),
    Bytes(Vec<u8>),
}

pub(super) struct Request {
    pub method: String,
    pub url: String,
    pub body: Option<Body>,
    pub headers: Vec<(String, String)>,
    pub opts: HttpOpts,
}

struct Failure {
    code: &'static str,
    error: String,
    os_errno: Option<i32>,
}

impl Failure {
    fn new(code: &'static str, error: impl std::fmt::Display) -> Self {
        Self {
            code,
            error: error.to_string(),
            os_errno: None,
        }
    }

    fn apply(self, map: &mut indexmap::IndexMap<String, Value>) {
        map.insert("status".into(), Value::Number(0.0));
        map.insert("error_code".into(), Value::String(self.code.into()));
        map.insert("error".into(), Value::String(self.error));
        if let Some(errno) = self.os_errno {
            map.insert("os_errno".into(), Value::Number(errno as f64));
        }
    }
}

struct Response {
    status: u16,
    url: String,
    headers: Vec<(String, Vec<String>)>,
    body: Result<Vec<u8>, Failure>,
    received: usize,
}

pub(super) struct Outcome {
    response: Option<Response>,
    failure: Option<Failure>,
    location: Option<String>,
    current: String,
    explicit: bool,
    invalid_method: bool,
    duration_ms: f64,
}

impl Outcome {
    pub(super) fn interrupted(current: String, explicit: bool, started: Instant) -> Self {
        Self {
            response: None,
            failure: Some(Failure::new(
                "HTTP_INTERRUPTED",
                "HTTP request interrupted by serve shutdown",
            )),
            location: None,
            current,
            explicit,
            invalid_method: false,
            duration_ms: started.elapsed().as_secs_f64() * 1000.0,
        }
    }
    /// Called only after the worker wait has reacquired dispatch admission.
    pub fn into_value(self) -> Value {
        let mut map = indexmap::IndexMap::new();
        if self.explicit && !self.invalid_method {
            map.insert("bytes_received".into(), Value::Number(0.0));
        }
        if let Some(response) = self.response {
            map.insert("final_url".into(), Value::String(response.url));
            let headers = response
                .headers
                .into_iter()
                .map(|(key, values)| {
                    (
                        key,
                        Value::list(values.into_iter().map(Value::String).collect()),
                    )
                })
                .collect();
            map.insert("headers".into(), Value::map(headers));
            match response.body {
                Ok(bytes) => http_body_into_map(response.status, bytes, &mut map),
                Err(failure) => failure.apply(&mut map),
            }
            if self.explicit {
                map.insert(
                    "bytes_received".into(),
                    Value::Number(response.received as f64),
                );
            }
        }
        if let Some(failure) = self.failure {
            failure.apply(&mut map);
        }
        if let Some(location) = self.location {
            http_redirect_limit(&mut map, &location);
        }
        map.insert("duration_ms".into(), Value::Number(self.duration_ms));
        map.entry("error_code".into()).or_insert(Value::Nil);
        map.entry("error".into()).or_insert(Value::Nil);
        if self.explicit {
            http_explicit_outcome(&mut map, &self.current);
            if matches!(map.get("status"), Some(Value::Number(n)) if *n != 0.0) {
                map.shift_remove("bytes_received");
            }
        }
        Value::map(map)
    }
}

fn read_response(method: &str, response: ureq::Response) -> Response {
    use std::io::Read;
    let status = response.status();
    let url = response.get_url().to_string();
    let headers = response
        .headers_names()
        .into_iter()
        .map(|name| {
            (
                name.to_ascii_lowercase(),
                response
                    .all(&name)
                    .into_iter()
                    .map(str::to_string)
                    .collect(),
            )
        })
        .collect();
    let mut bytes = Vec::new();
    let body = if response_is_bodyless(method, status) {
        Ok(())
    } else {
        response
            .into_reader()
            .take(MAX_HTTP_BODY_BYTES + 1)
            .read_to_end(&mut bytes)
            .map(|_| ())
    };
    // The legacy explicit traversal leaves its initial count at zero on
    // over-cap bodies; read errors otherwise retain the byte count.
    let received = if bytes.len() as u64 > MAX_HTTP_BODY_BYTES {
        0
    } else {
        bytes.len()
    };
    let body = match body {
        Ok(()) if bytes.len() as u64 > MAX_HTTP_BODY_BYTES => Err(Failure::new(
            "HTTP_BODY_LIMIT",
            format!(
                "http: response body exceeds the {} byte cap (64 MiB)",
                MAX_HTTP_BODY_BYTES
            ),
        )),
        Ok(()) => Ok(bytes),
        Err(error) => Err(Failure {
            code: if error.kind() == std::io::ErrorKind::TimedOut {
                "HTTP_TIMEOUT"
            } else {
                "HTTP_BODY"
            },
            error: format!("http: body read failed: {error}"),
            os_errno: http_os_errno(&error),
        }),
    };
    Response {
        status,
        url,
        headers,
        body,
        received,
    }
}

impl Request {
    pub fn execute(self) -> Outcome {
        let Self {
            mut method,
            url,
            mut body,
            mut headers,
            opts,
        } = self;
        let mut out = Outcome {
            response: None,
            failure: None,
            location: None,
            current: url,
            explicit: opts.max_redirects.is_some(),
            invalid_method: false,
            duration_ms: 0.0,
        };
        if !is_http_token(&method) {
            out.invalid_method = true;
            out.failure = Some(Failure::new(
                "HTTP_PROTOCOL",
                format!(
                    "http: invalid request method {:?} (must be an RFC 7230 token)",
                    method,
                ),
            ));
            return out;
        }
        let mut builder = http_agent_builder(opts.insecure, opts.ca_agent.as_ref());
        if out.explicit {
            builder = builder.redirects(0);
        }
        let agent = builder.build();
        let started = Instant::now();
        let mut followed = 0;
        loop {
            let mut request = agent.request(&method, &out.current);
            if opts.timeout_s > 0 {
                let duration = Duration::from_secs(opts.timeout_s);
                let remaining = if out.explicit {
                    duration
                        .checked_sub(started.elapsed())
                        .filter(|d| !d.is_zero())
                } else {
                    Some(duration)
                };
                let Some(remaining) = remaining else {
                    out.failure = Some(Failure::new(
                        "HTTP_TIMEOUT",
                        "HTTP whole-call timeout expired",
                    ));
                    break;
                };
                request = request.timeout(remaining);
            }
            for (key, value) in &headers {
                request = request.set(key, value);
            }
            let response = match &body {
                Some(Body::Text(text)) => request.send_string(text),
                Some(Body::Bytes(bytes)) => request.send_bytes(bytes),
                None => request.call(),
            };
            let response = match response {
                Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                Err(error) => {
                    out.failure = Some(Failure {
                        code: http_transport_error_code(&error),
                        error: error.to_string(),
                        os_errno: http_os_errno(&error),
                    });
                    break;
                }
            };
            if let Some(limit) = opts.max_redirects {
                let status = response.status();
                if limit != 0 {
                    let location = response.header("location");
                    match http_async::redirect_hop(
                        status,
                        location,
                        &out.current,
                        &mut method,
                        &mut headers,
                    ) {
                        Ok(Some((next, discard))) => {
                            if followed == limit {
                                out.location = Some(location.unwrap_or_default().into());
                                break;
                            }
                            if discard {
                                body = None;
                            }
                            out.current = next;
                            followed += 1;
                            continue;
                        }
                        Ok(None) => {}
                        Err(error) => {
                            out.failure = Some(Failure::new("HTTP_PROTOCOL", error));
                            break;
                        }
                    }
                }
            }
            let mut response = read_response(&method, response);
            if out.explicit {
                response.url = out.current.clone();
            }
            out.response = Some(response);
            break;
        }
        out.duration_ms = started.elapsed().as_millis() as f64;
        out
    }
}
