// SPDX-License-Identifier: MIT OR Apache-2.0
//! Incremental WHATWG event-stream decoding, without I/O.
use serde_json::{Value, json};

#[derive(Default)]
pub(crate) struct Parser {
    line: Vec<u8>,
    cr: bool,
    started: bool,
    size: usize,
    data: String,
    event: String,
    last_id: String,
    retry: Option<u64>,
}
impl Parser {
    // A callback avoids retaining a chunk's potentially unbounded event count.
    pub fn feed(&mut self, bytes: &[u8], mut emit: impl FnMut(Value)) -> Result<(), &'static str> {
        for &b in bytes {
            if self.cr {
                self.cr = false;
                if b == b'\n' {
                    continue;
                }
            }
            if b == b'\r' || b == b'\n' {
                self.cr = b == b'\r';
                self.finish_line(&mut emit)?;
            } else {
                if self.line.len() >= 8192 {
                    return Err("line");
                }
                self.line.push(b);
                if self.line.first() != Some(&b':') && self.size + self.line.len() > 65536 {
                    return Err("event");
                }
            }
        }
        Ok(())
    }
    fn finish_line(&mut self, emit: &mut impl FnMut(Value)) -> Result<(), &'static str> {
        let bytes = std::mem::take(&mut self.line);
        let mut line = String::from_utf8_lossy(&bytes);
        if !self.started {
            self.started = true;
            if line.starts_with('\u{feff}') {
                line = line[3..].to_owned().into();
            }
        }
        if line.is_empty() {
            if !self.data.is_empty() {
                self.data.pop(); // The field algorithm appends one LF per data line.
                // The viu stream contract suppresses empty-data events.
                if !self.data.is_empty() {
                    let mut event = json!({"kind":"event", "event": if self.event.is_empty() {"message"} else {&self.event}, "data":self.data, "last_id":self.last_id});
                    if let Some(retry) = self.retry {
                        event["retry"] = json!(retry);
                    }
                    emit(event);
                }
            }
            self.data.clear();
            self.event.clear();
            self.retry = None;
            self.size = 0;
        } else if line.starts_with(':') {
            emit(json!({"kind":"alive"}));
        } else {
            self.size += bytes.len();
            if self.size > 65536 {
                return Err("event");
            }
            let (field, value) = line.split_once(':').unwrap_or((&line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "data" => {
                    self.data.push_str(value);
                    self.data.push('\n');
                }
                "event" => self.event = value.into(),
                "id" if !value.contains('\0') => self.last_id = value.into(),
                "retry" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                    if let Ok(n) = value.parse() {
                        self.retry = Some(n);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(chunks: &[&[u8]]) -> Vec<Value> {
        let mut p = Parser::default();
        let mut out = Vec::new();
        for c in chunks {
            p.feed(c, |e| out.push(e)).unwrap();
        }
        out
    }
    #[test]
    fn every_split_preserves_utf8_bom_crlf_fields_and_comments() {
        let sample = "\u{feff}:ping\r\nid: first\revent: custom\ndata: π\r\ndata:  second\nretry: 123\n\nid: bad\0id\ndata: next\n\ndata: partial".as_bytes();
        let expected = vec![
            json!({"kind":"alive"}),
            json!({"kind":"event","event":"custom","data":"π\n second","last_id":"first","retry":123}),
            json!({"kind":"event","event":"message","data":"next","last_id":"first"}),
        ];
        for i in 0..=sample.len() {
            assert_eq!(parse(&[&sample[..i], &sample[i..]]), expected, "split {i}");
        }
        assert_eq!(parse(&sample.chunks(1).collect::<Vec<_>>()), expected);
    }
    #[test]
    fn empty_fields_invalid_retry_id_reset_and_lossy_utf8() {
        let out = parse(&[b"event: ignored\n\nid: old\nid\nretry: -1\nretry: 1x\nretry: 9999999999999999999999\ndata\n\ndata: \xff\n\n"]);
        assert_eq!(
            out,
            vec![
                json!({"kind":"event","event":"message","data":"�","last_id":""})
            ]
        );
    }
    #[test]
    fn line_and_event_budgets() {
        let mut p = Parser::default();
        assert_eq!(p.feed(&vec![b'x'; 8193], |_| {}), Err("line"));
        let mut p = Parser::default();
        for _ in 0..8 {
            p.feed(format!("data:{}\n", "x".repeat(8187)).as_bytes(), |_| {})
                .unwrap();
        }
        assert_eq!(p.feed(b"data:x\n", |_| {}), Err("event"));
    }
}
