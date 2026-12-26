// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Translate the README subset to events understood by the Markdown reader.
//! CommonMark still owns the document boundaries and protects code spans and
//! fences. Each raw block or inline run is translated only after validation.

use std::{collections::VecDeque, iter::Peekable, ops::Range};

use pulldown_cmark::{CowStr, Event, HeadingLevel, LinkType, OffsetIter, Parser, Tag, TagEnd};

use super::{MAX_BYTES, MAX_DEPTH, MAX_NODES, parse::is_inline};

pub(super) struct Events<'a> {
    source: &'a str,
    markdown: Peekable<OffsetIter<'a>>,
    /// Translated events, each with the source range it came from.
    ready: VecDeque<(Event<'a>, Range<usize>)>,
    skip_inline: bool,
}

impl<'a> Events<'a> {
    pub(super) fn new(source: &'a str, parser: Parser<'a>) -> Self {
        Self {
            source,
            markdown: parser.into_offset_iter().peekable(),
            ready: VecDeque::new(),
            skip_inline: false,
        }
    }

    fn html_block(&mut self, block: Range<usize>) {
        let mut raw = String::new();
        // Where each piece of `raw` starts in it, and its source range. Quote
        // markers and list indentation lie between the pieces.
        let mut pieces = Vec::new();
        for (event, range) in self.markdown.by_ref() {
            match event {
                Event::Html(text) => {
                    pieces.push((raw.len(), range));
                    raw.push_str(&text);
                }
                Event::End(TagEnd::HtmlBlock) => break,
                _ => {}
            }
        }
        if let Some(translated) = block_events(&raw) {
            let source = self.source;
            self.ready.extend(translated.into_iter().map(|(event, at)| {
                let start = source_byte(source, &pieces, at).unwrap_or(block.start);
                (event, start..block.end)
            }));
        } else {
            self.ready.extend(
                [
                    Event::Start(Tag::HtmlBlock),
                    Event::Html(raw.into()),
                    Event::End(TagEnd::HtmlBlock),
                ]
                .map(|event| (event, block.clone())),
            );
        }
    }

    fn inline_run(&mut self, first: (Event<'a>, Range<usize>)) {
        let start = first.1.start;
        let mut original = vec![first];
        while let Some((event, range)) = self.markdown.peek() {
            if !is_inline(event, true) {
                break;
            }
            if original.len() >= MAX_NODES || range.end.saturating_sub(start) > MAX_BYTES {
                self.skip_inline = true;
                break;
            }
            original.extend(self.markdown.next());
        }
        if !self.skip_inline
            && let Some(translated) = inline_events(self.source, &original)
        {
            // The whole run is one block's text: its start is enough.
            self.ready
                .extend(translated.into_iter().map(|event| (event, start..start)));
        } else {
            self.ready.extend(original);
        }
    }
}

/// The source byte of byte `at` in the joined `pieces` of an HTML block.
fn source_byte(source: &str, pieces: &[(usize, Range<usize>)], at: usize) -> Option<usize> {
    let index = pieces
        .partition_point(|(start, _)| *start <= at)
        .checked_sub(1)?;
    let (start, range) = &pieces[index];
    let byte = (range.start + at - start).min(range.end);
    // The parser may have changed a piece, for example a split tab.
    Some(if source.is_char_boundary(byte) {
        byte
    } else {
        range.start
    })
}

impl<'a> Iterator for Events<'a> {
    type Item = (Event<'a>, Range<usize>);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Some(event);
            }
            let (event, range) = self.markdown.next()?;
            if !is_inline(&event, true) {
                self.skip_inline = false;
            }
            match event {
                Event::Start(Tag::HtmlBlock) => self.html_block(range),
                Event::InlineHtml(_) if !self.skip_inline => self.inline_run((event, range)),
                _ => {
                    self.skip_inline |= literal_opener(self.source, &event, &range);
                    return Some((event, range));
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Strong,
    Emphasis,
    Strike,
    Code,
    Link,
    Image,
    Break,
    Heading(HeadingLevel),
    Rule,
    Transparent,
    Source,
    Unknown,
}

impl Kind {
    fn of(name: &str) -> Self {
        use HeadingLevel::*;
        match name {
            "b" | "strong" => Self::Strong,
            "i" | "em" => Self::Emphasis,
            "s" | "del" => Self::Strike,
            "code" | "kbd" => Self::Code,
            "a" => Self::Link,
            "img" => Self::Image,
            "br" => Self::Break,
            "h1" => Self::Heading(H1),
            "h2" => Self::Heading(H2),
            "h3" => Self::Heading(H3),
            "h4" => Self::Heading(H4),
            "h5" => Self::Heading(H5),
            "h6" => Self::Heading(H6),
            "hr" => Self::Rule,
            "p" | "div" | "center" | "span" | "sub" | "sup" | "small" | "details" | "summary"
            | "picture" => Self::Transparent,
            "source" => Self::Source,
            _ => Self::Unknown,
        }
    }

    fn is_void(self) -> bool {
        matches!(self, Self::Image | Self::Break | Self::Rule | Self::Source)
    }

    fn is_transparent(self) -> bool {
        matches!(self, Self::Transparent | Self::Source)
    }

    fn end(self) -> Option<Event<'static>> {
        let end = match self {
            Self::Strong => TagEnd::Strong,
            Self::Emphasis => TagEnd::Emphasis,
            Self::Strike => TagEnd::Strikethrough,
            Self::Link => TagEnd::Link,
            Self::Heading(level) => TagEnd::Heading(level),
            _ => return None,
        };
        Some(Event::End(end))
    }
}

struct Element<'a> {
    name: &'a str,
    kind: Kind,
    closing: bool,
    self_closing: bool,
    target: Option<&'a str>,
    alt: Option<&'a str>,
}

impl Element<'_> {
    fn emit(&self, events: &mut Vec<Event<'_>>) -> Option<()> {
        let tag = match self.kind {
            Kind::Strong => Tag::Strong,
            Kind::Emphasis => Tag::Emphasis,
            Kind::Strike => Tag::Strikethrough,
            Kind::Link => Tag::Link {
                link_type: LinkType::Inline,
                dest_url: decoded(self.target?),
                title: "".into(),
                id: "".into(),
            },
            Kind::Image => {
                events.extend([
                    Event::Start(Tag::Image {
                        link_type: LinkType::Inline,
                        dest_url: decoded(self.target?),
                        title: "".into(),
                        id: "".into(),
                    }),
                    Event::Text(decoded(self.alt?)),
                    Event::End(TagEnd::Image),
                ]);
                return Some(());
            }
            Kind::Heading(level) => Tag::Heading {
                level,
                id: None,
                classes: Vec::new(),
                attrs: Vec::new(),
            },
            Kind::Break => {
                events.push(Event::HardBreak);
                return Some(());
            }
            Kind::Rule => {
                events.push(Event::Rule);
                return Some(());
            }
            _ => return Some(()),
        };
        events.push(Event::Start(tag));
        Some(())
    }
}

/// Longer than any named character reference.
const MAX_REFERENCE: usize = 40;

/// Decode character references as CommonMark does. Each candidate holds only
/// `&`, `#`, `;` and alphanumerics, so the parser finds no other markup in it.
fn decoded(text: &str) -> CowStr<'static> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let len = tail[1..]
            .bytes()
            .take(MAX_REFERENCE)
            .take_while(|c| c.is_ascii_alphanumeric() || *c == b'#')
            .count();
        let end = len + 1;
        if tail.as_bytes().get(end) == Some(&b';') {
            for event in Parser::new(&tail[..=end]) {
                if let Event::Text(text) = event {
                    out.push_str(&text);
                }
            }
            rest = &tail[end + 1..];
        } else {
            out.push('&');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out.into()
}

enum Token<'a> {
    Comment,
    Element(Element<'a>),
}

/// CommonMark emits the `<` of an incomplete tag or comment as text. A
/// later HTML event can belong to that incomplete token's content.
fn literal_opener(source: &str, event: &Event<'_>, range: &Range<usize>) -> bool {
    if !matches!(event, Event::Text(text) if text.starts_with('<')) {
        return false;
    }
    let Some(tail) = source[range.start..].strip_prefix('<') else {
        return false;
    };
    let name = tail.strip_prefix('/').unwrap_or(tail);
    let name_len = name
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == b'-')
        .count();
    if !tail.starts_with("!--") && Kind::of(&name[..name_len]) == Kind::Unknown {
        return false;
    }
    let escapes = source.as_bytes()[..range.start]
        .iter()
        .rev()
        .take_while(|c| **c == b'\\')
        .count();
    escapes.is_multiple_of(2)
}

fn whitespace(c: char) -> bool {
    c.is_ascii_whitespace()
}

/// Read one complete token at `<`, leaving its suffix untouched. Quotes own
/// their contents, including angle brackets. Reject anything incomplete.
fn token(raw: &str) -> Option<(Token<'_>, &str)> {
    let mut rest = raw.strip_prefix('<')?;
    if let Some(comment) = rest.strip_prefix("!--") {
        let tail = comment
            .strip_prefix('>')
            .or_else(|| comment.strip_prefix("->"))
            .or_else(|| comment.split_once("-->").map(|(_, tail)| tail))?;
        return Some((Token::Comment, tail));
    }
    let closing = rest.starts_with('/');
    if closing {
        rest = &rest[1..];
    }
    if !rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let name_len = rest
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == b'-')
        .count();
    let (name, mut rest) = rest.split_at(name_len);
    let mut element = Element {
        name,
        kind: Kind::of(name),
        closing,
        self_closing: false,
        target: None,
        alt: None,
    };
    loop {
        let next = rest.trim_start_matches(whitespace);
        if let Some(tail) = next.strip_prefix('>') {
            return Some((Token::Element(element), tail));
        }
        if !closing && let Some(tail) = next.strip_prefix("/>") {
            element.self_closing = true;
            return Some((Token::Element(element), tail));
        }
        if closing || next.len() == rest.len() {
            return None;
        }
        let (attribute, value, tail) = attribute(next)?;
        match (element.kind, attribute) {
            (Kind::Link, "href") | (Kind::Image, "src") => {
                element.target = element.target.or(value);
            }
            (Kind::Image, "alt") => element.alt = element.alt.or(value),
            _ => {}
        }
        rest = tail;
    }
}

fn attribute(raw: &str) -> Option<(&str, Option<&str>, &str)> {
    if !raw.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '_' | ':')) {
        return None;
    }
    let len = raw
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(c))
        .count();
    let (name, tail) = raw.split_at(len);
    let Some(value) = tail.trim_start_matches(whitespace).strip_prefix('=') else {
        return Some((name, None, tail));
    };
    let value = value.trim_start_matches(whitespace);
    if let Some(quote @ ('\'' | '"')) = value.chars().next() {
        let (value, tail) = value[1..].split_once(quote)?;
        return Some((name, Some(value), tail));
    }
    let len = value
        .bytes()
        .take_while(|c| !c.is_ascii_whitespace() && !b"\"'`=<>".contains(c))
        .count();
    (len > 0).then(|| (name, Some(&value[..len]), &value[len..]))
}

fn inline_events<'a>(
    source: &'a str,
    original: &[(Event<'a>, Range<usize>)],
) -> Option<Vec<Event<'a>>> {
    let mut events = Vec::new();
    let mut open = Vec::new();
    let mut markdown_depth = 0usize;
    let mut code = None;
    // As in HTML, white space after a <br> adds nothing, until content shows.
    let mut after_break = false;
    for (event, range) in original {
        if let Some((name, start, mut depth)) = code {
            if let Event::InlineHtml(raw) = event
                && let Some((Token::Element(tag), "")) = token(raw)
                && tag.closing
                && tag.name == name
            {
                if depth != 0 {
                    return None;
                }
                let mut text = code_text(&source[start..range.start]);
                if after_break {
                    text = text.trim_start_matches(whitespace).to_owned().into();
                }
                // Empty code shows nothing, so the line has not started yet.
                if !text.is_empty() {
                    events.push(Event::Code(text));
                    after_break = false;
                }
                code = None;
            } else {
                match event {
                    Event::Start(_) => depth += 1,
                    Event::End(_) if depth == 0 => return None,
                    Event::End(_) => depth -= 1,
                    _ => {}
                }
                code = Some((name, start, depth));
            }
            continue;
        }
        if literal_opener(source, event, range) {
            return None;
        }
        if matches!(event, Event::InlineHtml(_)) {
            let (token, "") = token(&source[range.clone()])? else {
                return None;
            };
            let Token::Element(tag) = token else { continue };
            match tag.kind {
                Kind::Unknown => {
                    if matches!(
                        tag.name.to_ascii_lowercase().as_str(),
                        "script" | "style" | "table" | "ul" | "ol" | "li"
                    ) {
                        return None;
                    }
                    events.push(event.clone());
                    after_break = false;
                }
                Kind::Heading(_) | Kind::Rule => return None,
                kind if tag.closing => {
                    if open.pop() != Some((tag.name, markdown_depth)) {
                        return None;
                    }
                    events.extend(kind.end());
                }
                kind if kind.is_void() => {
                    tag.emit(&mut events)?;
                    if kind == Kind::Break {
                        after_break = true;
                    } else if kind != Kind::Source {
                        after_break = false;
                    }
                }
                _ if tag.self_closing || open.len() >= MAX_DEPTH => return None,
                Kind::Code => code = Some((tag.name, range.end, 0)),
                _ => {
                    tag.emit(&mut events)?;
                    open.push((tag.name, markdown_depth));
                }
            }
        } else {
            match event {
                Event::Start(_) => markdown_depth += 1,
                Event::End(_) => {
                    if open
                        .last()
                        .is_some_and(|(_, depth)| *depth >= markdown_depth)
                    {
                        return None;
                    }
                    markdown_depth = markdown_depth.saturating_sub(1);
                }
                _ => {}
            }
            if after_break {
                match event {
                    Event::SoftBreak => continue,
                    Event::Text(text) => {
                        let text = text.trim_start_matches(whitespace);
                        if text.is_empty() {
                            continue;
                        }
                        events.push(Event::Text(text.to_owned().into()));
                        after_break = false;
                        continue;
                    }
                    _ => {}
                }
            }
            events.push(event.clone());
            after_break = match event {
                Event::HardBreak => true,
                Event::End(TagEnd::Image) => false,
                // Other tags show nothing, so the line has not started yet.
                Event::Start(_) | Event::End(_) => after_break,
                _ => false,
            };
        }
    }
    (open.is_empty() && code.is_none()).then_some(events)
}

/// As in a browser, a complete comment inside a code span shows nothing; one
/// that never closes is text, as ever. Where `<!--` may not start a comment, or
/// the comment may end earlier, all from there on stays as written: showing a
/// comment does less harm than hiding words.
fn code_text(raw: &str) -> CowStr<'static> {
    let run = |text: &str| decoded(&text.replace("\r\n", " ").replace(['\r', '\n'], " "));
    let mut text = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find("<!--") {
        // One that never closes takes in all that follows, so look no further.
        let Some((Token::Comment, tail)) = token(&rest[at..]) else {
            break;
        };
        let comment = &rest[at..rest.len() - tail.len()];
        if may_own_marker(&rest[..at]) || comment.contains("--!>") {
            break;
        }
        // Each piece alone: `&am<!-- x -->p;` is not a reference.
        text.push_str(&run(&rest[..at]));
        rest = tail;
    }
    text.push_str(&run(rest));
    if text.starts_with(' ') && text.ends_with(' ') && !text.bytes().all(|c| c == b' ') {
        return text[1..text.len() - 1].to_owned().into();
    }
    text.into()
}

/// Whether a `<!--` after `text` may be something else than a comment: part of a
/// tag or a `<textarea>`, of a Markdown code span, or escaped.
fn may_own_marker(text: &str) -> bool {
    text.contains(['`', '\\'])
        || text.split('<').skip(1).any(|tail| {
            tail.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '?'))
        })
}

#[derive(Default)]
struct BlockEvents<'a> {
    events: Vec<Event<'a>>,
    paragraph: bool,
    heading: bool,
    text_seen: bool,
    soft_break: bool,
    /// As in HTML, white space after a `<br>` adds nothing, until content shows.
    after_break: bool,
}

impl BlockEvents<'_> {
    fn inline(&mut self) {
        if !self.paragraph && !self.heading {
            self.events.push(Event::Start(Tag::Paragraph));
            self.paragraph = true;
        }
        if self.soft_break && self.text_seen && !self.after_break {
            self.events.push(Event::SoftBreak);
        }
        self.soft_break = false;
    }

    fn text(&mut self, text: &str) -> Option<()> {
        for (line, text) in text.split('\n').enumerate() {
            if line > 0 {
                self.soft_break = true;
            }
            let mut text = text.trim_end_matches('\r');
            if self.soft_break || !self.text_seen || self.after_break {
                text = text.trim_start_matches(whitespace);
            }
            if !text.is_empty() {
                if self.events.len() >= MAX_NODES {
                    return None;
                }
                self.inline();
                self.events.push(Event::Text(decoded(text)));
                self.text_seen = true;
                self.after_break = false;
            }
        }
        Some(())
    }

    /// Give the events added since the last call their start: `at`, or for one
    /// that opens a block, the tag that led into it.
    fn locate(&self, starts: &mut Vec<usize>, lead: &mut Option<usize>, at: usize) {
        for event in &self.events[starts.len()..] {
            let opens = matches!(
                event,
                Event::Start(Tag::Paragraph | Tag::Heading { .. }) | Event::Rule
            );
            starts.push(if opens { lead.take().unwrap_or(at) } else { at });
        }
    }

    fn end_paragraph(&mut self) {
        if self.paragraph {
            self.events.push(Event::End(TagEnd::Paragraph));
            self.paragraph = false;
        }
        self.text_seen = false;
        self.soft_break = false;
        self.after_break = false;
    }
}

/// The events of one raw HTML block, each with the byte of `raw` it came from.
/// A heading, rule or paragraph starts at the first tag that leads into it.
fn block_events(mut raw: &str) -> Option<Vec<(Event<'static>, usize)>> {
    if raw.len() > MAX_BYTES {
        return None;
    }
    let len = raw.len();
    let mut out = BlockEvents::default();
    let mut starts = Vec::new();
    // The first block starts with the HTML block itself.
    let mut lead = Some(0);
    let mut open = Vec::new();
    let mut transparent_only = true;
    let mut unmatched_close = false;
    while !raw.is_empty() {
        if out.events.len() >= MAX_NODES {
            return None;
        }
        let text_len = raw.find('<').unwrap_or(raw.len());
        let (text, rest) = raw.split_at(text_len);
        // Only ASCII white space collapses in HTML, so a no-break space shows.
        transparent_only &= text.trim_matches(whitespace).is_empty();
        out.text(text)?;
        let blank = text.len() - text.trim_start_matches(whitespace).len();
        out.locate(&mut starts, &mut lead, len - raw.len() + blank);
        if rest.is_empty() {
            break;
        }
        let at = len - rest.len();
        if !rest[1..].starts_with(|c: char| c.is_ascii_alphabetic() || "/!?".contains(c)) {
            // No tag starts here, as in `a < b`.
            transparent_only = false;
            out.text("<")?;
            out.locate(&mut starts, &mut lead, at);
            raw = &rest[1..];
            continue;
        }
        let (token, tail) = token(rest)?;
        raw = tail;
        let Token::Element(tag) = token else { continue };
        let kind = tag.kind;
        transparent_only &= kind.is_transparent();
        if !tag.closing && kind != Kind::Source && !out.paragraph && !out.heading {
            lead.get_or_insert(at);
        }
        if kind == Kind::Unknown || (tag.closing && kind.is_void()) {
            return None;
        }
        if tag.closing {
            match open.pop() {
                // Nothing came of this element, so it does not lead into
                // the next block. A wrapper still open around it does.
                Some((name, _, start)) if name == tag.name => {
                    if open.is_empty() || lead.is_some_and(|lead| lead >= start) {
                        lead = None;
                    }
                }
                None if kind.is_transparent() => unmatched_close = true,
                _ => return None,
            }
            out.events.extend(kind.end());
            if matches!(kind, Kind::Heading(_)) {
                out.heading = false;
                out.end_paragraph();
            }
        } else if matches!(kind, Kind::Rule | Kind::Heading(_)) {
            if open
                .iter()
                .any(|(_, kind, _): &(_, Kind, usize)| !kind.is_transparent())
            {
                return None;
            }
            out.end_paragraph();
            tag.emit(&mut out.events)?;
            if matches!(kind, Kind::Heading(_)) {
                if tag.self_closing || open.len() >= MAX_DEPTH {
                    return None;
                }
                out.heading = true;
                open.push((tag.name, kind, at));
            }
        } else if kind == Kind::Code {
            if tag.self_closing || open.len() >= MAX_DEPTH {
                return None;
            }
            let close = if tag.name == "code" {
                "</code>"
            } else {
                "</kbd>"
            };
            let (text, tail) = raw.split_once(close)?;
            raw = tail;
            let mut text = code_text(text);
            if out.after_break {
                text = text.trim_start_matches(whitespace).to_owned().into();
            }
            // Empty code shows nothing, so the line has not started yet.
            if !text.is_empty() {
                out.inline();
                out.events.push(Event::Code(text));
                out.text_seen = true;
                out.after_break = false;
            } else if open.is_empty() || lead.is_some_and(|lead| lead >= at) {
                // Nor does it lead into the next block, like an empty wrapper.
                lead = None;
            }
        } else {
            if !kind.is_transparent() {
                out.inline();
                tag.emit(&mut out.events)?;
                out.text_seen |= kind == Kind::Image;
                if kind == Kind::Break {
                    out.after_break = true;
                } else if kind == Kind::Image {
                    out.after_break = false;
                }
            }
            if !kind.is_void() {
                if tag.self_closing || open.len() >= MAX_DEPTH {
                    return None;
                }
                open.push((tag.name, kind, at));
            }
        }
        out.locate(&mut starts, &mut lead, at);
    }
    if transparent_only {
        return Some(Vec::new());
    }
    if !open.is_empty() || unmatched_close {
        return None;
    }
    out.end_paragraph();
    out.locate(&mut starts, &mut lead, len);
    Some(out.events.into_iter().zip(starts).collect())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::markdown::{Block, BlockId, Document, ParseOptions, PositionedDocument, openable};

    fn readme(source: &str) -> Document {
        Document::parse_with_options(source, ParseOptions { readme_html: true })
    }

    #[test]
    fn each_tag_has_the_same_document_as_its_markdown_equivalent() {
        for (html, markdown) in [
            ("<b>x</b>", "**x**"),
            ("<strong>x</strong>", "**x**"),
            ("<i>x</i>", "*x*"),
            ("<em>x</em>", "*x*"),
            ("<s>x</s>", "~~x~~"),
            ("<del>x</del>", "~~x~~"),
            ("<code>**x**</code>", "`**x**`"),
            ("<kbd>x</kbd>", "`x`"),
            ("x<br>y", "x  \ny"),
            ("x<br>\ny", "x  \ny"),
            ("x<br> y", "x  \ny"),
            ("x<br> \ny", "x  \ny"),
            ("x<br> <!-- c --> y", "x  \ny"),
            ("x<br><code>y</code>", "x  \n`y`"),
            ("x<br>&nbsp;y", "x  \n&nbsp;y"),
            ("<p>x<br>\n  y</p>", "x  \ny"),
            ("<p>x<br> <b>y</b></p>", "x  \n**y**"),
            ("<p>x<br>\n  <a href=\"/y\">y</a></p>", "x  \n[y](/y)"),
            (
                "<a href='https://example.invalid'>x</a>",
                "[x](https://example.invalid)",
            ),
            ("<img src=/logo.png alt=Logo>", "![Logo](/logo.png)"),
            ("<hr />", "---"),
            (
                "<picture><source srcset='/large.png'><img src='/logo.png' alt='Logo'></picture>",
                "![Logo](/logo.png)",
            ),
            ("<p align='center'>x</p>", "x"),
            ("<div>x</div>", "x"),
            ("<center>x</center>", "x"),
            ("<span>x</span>", "x"),
            ("<sub>x</sub>", "x"),
            ("<sup>x</sup>", "x"),
            ("<small>x</small>", "x"),
            ("<details>x</details>", "x"),
            ("<summary>x</summary>", "x"),
            ("<p align='center'>\n\nx\n\n</p>", "x"),
            ("<p><b>x</b> <em>y</em><br>z</p>", "**x** *y*  \nz"),
            ("**a <i>b</i> c**", "**a *b* c**"),
            (
                "<p>Tom &amp; Jerry&nbsp;&copy;</p>",
                "Tom &amp; Jerry&nbsp;&copy;",
            ),
            (
                "<p>AT&T && &unknown; &#x41;</p>",
                "AT&T && &unknown; &#x41;",
            ),
            ("<p>a < b, 2 <3 <</p>", "a < b, 2 <3 <"),
            ("<p><code>Vec&lt;T&gt;</code></p>", "`Vec<T>`"),
            ("a <code>Vec&lt;T&gt;</code>", "a `Vec<T>`"),
            (
                "<p><img src='/a?x=1&amp;y=2' alt='A &amp; B'></p>",
                "![A &amp; B](/a?x=1&amp;y=2)",
            ),
        ] {
            assert_eq!(readme(html), Document::parse(markdown), "{html}");
        }
        for level in 1..=6 {
            let html = format!("<h{level} align='center'>Title</h{level}>");
            let markdown = format!("{} Title", "#".repeat(level));
            assert_eq!(readme(&html), Document::parse(&markdown), "{html}");
        }
    }

    #[test]
    fn white_space_after_a_break_waits_for_content() {
        for (source, markdown) in [
            ("x<br><b> y</b>", "x  \n**y**"),
            ("<p>x<br><b> y</b></p>", "x  \n**y**"),
            ("x<br><code> y</code>", "x  \n`y`"),
            ("<p>x<br><code> y</code></p>", "x  \n`y`"),
            ("a<b>b</b>  \n<i> y</i>", "a**b**  \n*y*"),
            // A comment that opens a line is a block, so it ends the paragraph.
            ("a<b>b</b>  \n<!-- c --> y", "a**b**\n\ny"),
            ("<p><code><!-- c --></code> y</p>", "y"),
            // An image starts the line, even with no words for it.
            ("x<br>![](u) y", "x  \n![](u) y"),
            ("x<br><code></code> y", "x  \ny"),
            ("<p>x<br><code></code> y</p>", "x  \ny"),
        ] {
            assert_eq!(readme(source), Document::parse(markdown), "{source}");
        }
    }

    #[test]
    fn a_caret_in_readme_html_finds_the_block_it_is_in() {
        let options = ParseOptions { readme_html: true };
        // One HTML block, then Markdown; the second is quoted, so its `> `
        // markers are not in the HTML the translator reads.
        for (source, lines) in [
            (
                concat!(
                    "<p align='center'>\n  <img src='l.svg' alt='Logó'>\n</p>\n",
                    "<h1>Títle</h1>\n<p>\n  Text <b>böld</b>\n</p>\n<hr>\nTail\n\n",
                    "Para <b>x</b>\n\n- <i>One</i>\n- Two\n",
                ),
                &[0, 0, 0, 1, 2, 2, 2, 3, 4, 4, 5, 5, 6, 7][..],
            ),
            (
                "# Top\n\n> <h2>Á</h2>\n> <p>b</p>\n> <hr>\n\nEnd\n",
                &[0, 0, 1, 2, 3, 3, 4][..],
            ),
            // An empty wrapper belongs to the block before it, a wrapper with
            // something in it to its own first block.
            (
                concat!(
                    "Top\n\n  <div></div>\n<h1>A</h1>\n<div><span></span></div>\n<h2>B</h2>\n",
                    "<div>\n<span></span>\n<h3>C</h3>\n<span></span>\n<h4>D</h4>\n</div>\n",
                ),
                &[0, 0, 0, 1, 1, 2, 3, 3, 3, 3, 4, 4][..],
            ),
            // Nothing is shown for a <source>, so it leads nowhere either.
            (
                "<h1>A</h1>\n<source srcset='a'>\n<h2>B</h2>\n",
                &[0, 0, 1][..],
            ),
            // The same for code with nothing in it, but not for its wrapper.
            (
                "<h1>A</h1>\n<code><!-- c --></code>\n<h2>B</h2>\n",
                &[0, 0, 1][..],
            ),
            (
                "<h1>A</h1>\n<div>\n<code></code>\n<h2>B</h2>\n</div>\n",
                &[0, 1, 1, 1, 1][..],
            ),
        ] {
            let doc = PositionedDocument::parse(source, options);
            assert_eq!(doc.document, Document::parse_with_options(source, options));
            assert!(
                doc.positions.is_sorted_by(|one, next| one.byte < next.byte),
                "{source}"
            );
            assert_eq!(source.lines().count(), lines.len());
            let mut start = 0;
            for (line, block) in source.split_inclusive('\n').zip(lines) {
                for byte in [start, start + line.len() - 1] {
                    assert_eq!(doc.block_at(byte), Some(BlockId(*block)), "{byte} {line}");
                }
                start += line.len();
            }
        }
    }

    #[test]
    fn block_starts_never_go_backwards() {
        // In a list item the parser splits a tab. The rest of the line must still
        // line up with the source, or an offset could fall inside a letter.
        for indent in ["\t", " \t", "\t\t", "  "] {
            for lead in ["", "é", "éé", "aé", "語", "a語"] {
                let source = format!(
                    "- <h1>é</h1>\n{indent}{lead}<h2>é</h2><h3>語</h3><hr><h4>é</h4>\n\nEnd\n"
                );
                let options = ParseOptions { readme_html: true };
                let doc = PositionedDocument::parse(&source, options);
                let starts: Vec<_> = doc.positions.iter().map(|p| p.byte).collect();
                assert!(starts.is_sorted(), "{source:?} {starts:?}");
            }
        }
    }

    #[test]
    fn github_readme_header() {
        let fixture = concat!(
            "<p align=\"center\">\n",
            "  <img src=\"logo.svg\" alt=\"Pine\" width=\"120\">\n",
            "</p>\n",
            "<h1 align=\"center\">Pine</h1>\n\n",
            "<p align=\"center\">\n",
            "  <a href=\"https://example.invalid/checks\"><img src=\"checks.svg\" alt=\"Checks\"></a>\n",
            "  <a href=\"https://example.invalid/docs\"><img src=\"docs.svg\" alt=\"Docs\"></a><br>Project notes\n",
            "</p>\n",
        );
        assert_eq!(
            readme(fixture),
            Document::parse(
                "![Pine](logo.svg)\n\n# Pine\n\n[![Checks](checks.svg)](https://example.invalid/checks) [![Docs](docs.svg)](https://example.invalid/docs)  \nProject notes"
            )
        );
    }

    #[test]
    fn unbalanced_prose_and_malformed_blocks_stay_literal() {
        for source in [
            "Types Vec<String>, Vec<S>, Box<B> and fn f<s>() all remain.",
            "a <b>bold <i>italic</b> tail</i>",
            "**a <code>x** y</code>",
            "a <b>first\n\nsecond</b>",
            "<div><b>wrong</div></b>",
            "<p>unclosed",
            "<div><img src='logo.svg' alt=\"no closing quote></div>",
            "a <img src='logo.svg' alt=\"no closing quote>",
            "a <img src='logo.svg' alt=\"no <b>closing</b> quote>",
            "<div><script><b>source</b></script></div>",
            "<style>p { color: red }</style>",
            "<table><tr><td>source</td></tr></table>",
            "<ul><li>source</li></ul>",
            "<widget>source</widget>",
            "<H1>source</H1>",
        ] {
            assert_eq!(readme(source), Document::parse(source), "{source}");
        }
    }

    #[test]
    fn quoted_angles_are_attribute_text() {
        for (alt, markdown) in [
            ("</p><script>", r"![\</p>\<script>](logo.svg)"),
            ("big > small", "![big > small](logo.svg)"),
        ] {
            let img = format!(r#"<img src="logo.svg" alt="{alt}">"#);
            assert_eq!(readme(&format!("<p>{img}</p>")), Document::parse(markdown));
            assert_eq!(
                readme(&format!("x {img}")),
                Document::parse(&format!("x {markdown}"))
            );
        }
    }

    #[test]
    fn only_complete_comments_are_dropped() {
        for (source, markdown) in [
            ("a<!--hidden-->b", "ab"),
            ("a<!-->b", "ab"),
            ("<!-->\nvisible", "visible"),
            ("<!-- hidden -->\n\nvisible", "visible"),
            ("<p>a<!-- hidden -->b</p>", "ab"),
        ] {
            assert_eq!(readme(source), Document::parse(markdown), "{source}");
        }
        for source in [
            "a <!-- never closes",
            "a <!-- never closes and <b>keeps tags</b>",
            "a <i>before</i> <!-- never closes and <b>keeps tags</b>",
            "<!-- never closes\n\nkeep <b>all</b> of this",
        ] {
            assert_eq!(readme(source), Document::parse(source), "{source}");
        }
    }

    #[test]
    fn comments_inside_code_show_nothing() {
        for (source, markdown) in [
            ("<code>a<!-- x -->b</code>", "`ab`"),
            ("<kbd>a<!-- x -->b</kbd>", "`ab`"),
            ("<p><code>a<!-- x -->b</code></p>", "`ab`"),
            ("<code>a<!-- x -->b<!-- y -->c</code>", "`abc`"),
            ("<code>&am<!-- x -->p;</code>", "`&amp;`"),
        ] {
            assert_eq!(readme(source), Document::parse(markdown), "{source}");
        }
        // A comment that never closes is text, as ever.
        for (source, markdown) in [
            ("<code>a<!-- x b</code>", "`a<!-- x b`"),
            ("<p><code>a<!-- x b</code></p>", "`a<!-- x b`"),
        ] {
            assert_eq!(readme(source), Document::parse(markdown), "{source}");
        }
        // Two code spans own these markers, so the words between them stay.
        let source = "<kbd>`<!--` to open and `-->` to close</kbd>";
        assert_eq!(
            readme(source),
            Document::parse("`` `<!--` to open and `-->` to close ``"),
        );
        // After a tag it may not be a comment, so no words are lost.
        for code in [
            "<span title=\"<!--\">do not </span><span title=\"-->\">merge</span>",
            "<img alt=\"<!-- x -->\">",
            "<textarea><!-- x --></textarea>",
            "<!<!-- x -->y",
            "<!-- x --!>do not <!-- y -->merge",
            "\\<!-- x -->y",
        ] {
            let expected = Document::parse(&format!("`{code}`"));
            let block = format!("<p><code>{code}</code></p>");
            assert_eq!(readme(&block), expected, "{block}");
        }
        for (source, markdown) in [
            ("<code>a < b<!-- x --></code>", "`a < b`"),
            ("<code>a<!-- x --><b><!-- y --></code>", "`a<b><!-- y -->`"),
        ] {
            assert_eq!(readme(source), Document::parse(markdown), "{source}");
        }
    }

    #[test]
    fn a_lone_no_break_space_is_shown() {
        let source = "<div>\u{a0}</div>";
        assert_eq!(readme(source), Document::parse("\u{a0}"));
    }

    #[test]
    fn urls_keep_their_values_and_use_the_existing_open_policy() {
        for url in [
            "javascript:alert(1)",
            "data:text/html,x",
            "file:///home/user/a",
        ] {
            let doc = readme(&format!("<p><a href='{url}'>x</a></p>"));
            let Block::Paragraph(text) = &doc.blocks[0] else {
                panic!("{doc:?}")
            };
            let link = text.spans[0].link.as_ref().unwrap();
            assert_eq!(&*link.url, url);
            assert!(!openable(&link.url));
        }
        // Decoded when stored, so the open policy sees the real scheme.
        let doc = readme("<p><a href='javascript&colon;alert(1)'>x</a></p>");
        let Block::Paragraph(text) = &doc.blocks[0] else {
            panic!("{doc:?}")
        };
        let link = text.spans[0].link.as_ref().unwrap();
        assert_eq!(&*link.url, "javascript:alert(1)");
        assert!(!openable(&link.url));
    }

    #[test]
    fn markdown_code_keeps_html_as_text() {
        let source = "`<b>x</b>`\n\n```html\n<h1>Title</h1>\n<!-- example -->\n```";
        assert_eq!(readme(source), Document::parse(source));
    }

    #[test]
    fn hostile_angles_and_deep_tags_stay_literal_within_budgets() {
        for source in [
            "<b>".repeat(100_000) + "x" + &"</b>".repeat(100_000),
            "<".repeat(100_000),
        ] {
            let started = Instant::now();
            let doc = readme(&source);
            let elapsed = started.elapsed();
            eprintln!("{} bytes in {elapsed:?}", source.len());
            // Linear work takes well under a second here, quadratic work minutes.
            assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
            let [Block::Paragraph(text)] = doc.blocks.as_slice() else {
                panic!("expected one paragraph")
            };
            assert!(text.spans.len() < MAX_NODES);
            assert_eq!(text.text(), source);
            assert!(source.len() < MAX_BYTES);
        }
    }

    #[test]
    fn an_untagged_block_over_the_node_limit_stays_literal() {
        // Two events per line, so the limit is passed halfway down the block. The
        // div is closed, so nothing else refuses it.
        let source = format!("<div></div>\n{}", "x\n".repeat(MAX_NODES));
        assert_eq!(readme(&source), Document::parse(&source));
    }
}
