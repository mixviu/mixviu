// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Resolve scene tooltip ports and hand the selected card to the layer host.

use egui::{Id, Rect, Vec2};
use serde_json::Value;
use std::time::Duration;
use toolkit::tooltip::{Dwell, Line, Visibility};

/// The most detail lines a card shows.
pub const MAX_LINES: usize = 8;

/// A live preview of a window on the card (Plasma's task tips): the window's
/// `{id, generation}` fence and its size (for the box's aspect).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Thumbnail {
    pub id: u64,
    pub generation: u64,
    pub w: f32,
    pub h: f32,
}

/// What a tip says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tip {
    pub title: String,
    pub subtitle: String,
    pub lines: Vec<String>,
    pub thumbnail: Option<Thumbnail>,
}

impl Tip {
    /// The tip a `tooltip` port value describes, read leniently: a string is
    /// a title; an object gives `title`, `subtitle` and `lines` (strings;
    /// anything else is ignored), and `thumbnail` ({id, generation, w, h}, a
    /// window to preview). `None` when nothing would show.
    pub fn from_port(value: &Value) -> Option<Tip> {
        let clean = |s: &str| -> String {
            s.chars()
                .filter(|c| !c.is_control())
                .take(400)
                .collect::<String>()
                .trim()
                .to_owned()
        };
        let tip = match value {
            Value::String(title) => Tip {
                title: clean(title),
                ..Tip::default()
            },
            Value::Object(map) => Tip {
                title: map
                    .get("title")
                    .and_then(Value::as_str)
                    .map(clean)
                    .unwrap_or_default(),
                subtitle: map
                    .get("subtitle")
                    .and_then(Value::as_str)
                    .map(clean)
                    .unwrap_or_default(),
                lines: map
                    .get("lines")
                    .and_then(Value::as_array)
                    .map(|lines| {
                        lines
                            .iter()
                            .filter_map(Value::as_str)
                            .map(clean)
                            .filter(|line| !line.is_empty())
                            .take(MAX_LINES)
                            .collect()
                    })
                    .unwrap_or_default(),
                thumbnail: map.get("thumbnail").and_then(Thumbnail::from_port),
            },
            _ => return None,
        };
        (!tip.title.is_empty() || !tip.subtitle.is_empty() || !tip.lines.is_empty()).then_some(tip)
    }
}

impl Thumbnail {
    /// `{id, generation, w, h, decorated?}`: whole non-negative ids, a
    /// positive content size. `decorated: true` (server-side chrome) grows the
    /// size by the installed theme's chrome, so the box has the frame's
    /// aspect, which is what viud fits into it.
    fn from_port(value: &Value) -> Option<Thumbnail> {
        let id = value.get("id")?.as_f64()?;
        let generation = value.get("generation")?.as_f64()?;
        let w = value.get("w")?.as_f64()? as f32;
        let h = value.get("h")?.as_f64()? as f32;
        let whole = |v: f64| v >= 0.0 && v.fract() == 0.0 && v < 9.0e15;
        if !(whole(id) && whole(generation) && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0)
        {
            return None;
        }
        let decorated = value.get("decorated").and_then(Value::as_bool) == Some(true);
        let (w, h) = if decorated {
            framed(
                w,
                h,
                decor::window::installed().map(|t| decor::DecoExtents::of(&t.deco)),
            )
        } else {
            (w, h)
        };
        Some(Thumbnail {
            id: id as u64,
            generation: generation as u64,
            w,
            h,
        })
    }
}

/// A window's content size grown by its server-side chrome `extents` (none
/// without an installed theme): the frame a thumbnail shows.
fn framed(w: f32, h: f32, extents: Option<decor::DecoExtents>) -> (f32, f32) {
    extents.map_or((w, h), |e| (w + e.left + e.right, h + e.top + e.bottom))
}

impl Thumbnail {
    /// Fit the window inside the preview bounds at its original aspect ratio.
    pub fn fitted(&self, style: &design::ResolvedStyle) -> (f32, f32) {
        let s = (style.tooltip_preview_width as f32 / self.w)
            .min(style.tooltip_preview_height as f32 / self.h);
        ((self.w * s).round().max(1.0), (self.h * s).round().max(1.0))
    }
}

/// A scene-local anchor and its tooltip content.
#[derive(Clone, Debug, PartialEq)]
pub struct TipAt {
    pub tip: Tip,
    pub anchor: Rect,
}

impl Tip {
    pub fn layout(&self, ctx: &egui::Context, width: f32, scale: f32) -> toolkit::tooltip::Card {
        let rich = !self.subtitle.is_empty() || !self.lines.is_empty() || self.thumbnail.is_some();
        let lines = [
            Line {
                text: &self.title,
                bold: rich,
                gap_before: false,
            },
            Line {
                text: &self.subtitle,
                bold: false,
                gap_before: false,
            },
        ]
        .into_iter()
        .chain(self.lines.iter().enumerate().map(|(index, text)| Line {
            text,
            bold: false,
            gap_before: index == 0 && (!self.title.is_empty() || !self.subtitle.is_empty()),
        }));
        let preview = self.thumbnail.as_ref().map(|preview| {
            let (w, h) = preview.fitted(&toolkit::chrome::Chrome::of(ctx).style);
            Vec2::new(w, h)
        });
        toolkit::tooltip::Card::layout(ctx, width, scale, lines, preview)
    }
}

/// A hovered node that has a tip, as one paint pass found it.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub key: String,
    pub rect: Rect,
    pub tip: Tip,
}

/// The view's tip state between passes.
#[derive(Debug, Default)]
pub struct Hover {
    dwell: Dwell,
    sent: Option<TipAt>,
}

/// What a pass asks of the host and the clock.
#[derive(Debug, PartialEq)]
pub enum Outcome {
    /// Nothing changes.
    Same,
    /// Show (or move/replace) the tip.
    Show(TipAt),
    /// Hide the tip.
    Hide,
    /// Nothing to show yet: wake the view again after this long. `hide` when
    /// the last tip is still up, because its row scrolled away.
    Wait { after: Duration, hide: bool },
}

impl Hover {
    /// `scrolled` as for [`Dwell::pass`].
    pub fn pass(
        &mut self,
        now: f64,
        candidate: Option<Candidate>,
        pressed: bool,
        scrolled: bool,
    ) -> Outcome {
        let subject = candidate
            .as_ref()
            .map(|candidate| Id::unique(&candidate.key));
        match (self.dwell.pass(now, subject, pressed, scrolled), candidate) {
            (Visibility::Visible, Some(candidate)) => {
                let at = TipAt {
                    tip: candidate.tip,
                    anchor: candidate.rect,
                };
                if self.sent.as_ref() == Some(&at) {
                    return Outcome::Same;
                }
                self.sent = Some(at.clone());
                Outcome::Show(at)
            }
            (Visibility::Waiting(after), _) => Outcome::Wait {
                after,
                hide: self.sent.take().is_some(),
            },
            _ if self.sent.take().is_some() => Outcome::Hide,
            _ => Outcome::Same,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_tip_goes_when_its_row_scrolls_away_and_the_next_one_waits() {
        let row = |key: &str| {
            Some(Candidate {
                key: key.into(),
                rect: Rect::from_min_size(egui::Pos2::ZERO, Vec2::splat(20.0)),
                tip: Tip {
                    title: key.into(),
                    ..Tip::default()
                },
            })
        };
        let wait = |after, hide| Outcome::Wait {
            after: Duration::from_millis(after),
            hide,
        };
        let mut hover = Hover::default();
        assert_eq!(hover.pass(0.0, row("a"), false, false), wait(600, false));
        assert!(matches!(
            hover.pass(0.6, row("a"), false, false),
            Outcome::Show(_)
        ));
        assert_eq!(hover.pass(1.0, row("b"), false, true), wait(600, true));
        assert!(matches!(
            hover.pass(1.1, row("b"), false, true),
            Outcome::Wait { hide: false, .. }
        ));
        let Outcome::Show(shown) = hover.pass(1.7, row("b"), false, false) else {
            panic!("the row that stays shows its tip");
        };
        assert_eq!(shown.tip.title, "b");
        // A row that scrolls away leaves nothing to hand over.
        assert!(matches!(hover.pass(2.0, None, false, true), Outcome::Hide));
        assert_eq!(hover.pass(2.1, row("a"), false, false), wait(600, false));
    }

    /// A decorated window's box takes its frame's size: content plus chrome.
    #[test]
    fn a_decorated_thumbnail_is_sized_from_its_frame() {
        let extents = decor::DecoExtents {
            left: 1.0,
            right: 1.0,
            top: 30.0,
            bottom: 1.0,
        };
        assert_eq!(framed(800.0, 600.0, Some(extents)), (802.0, 631.0));
        assert_eq!(framed(800.0, 600.0, None), (800.0, 600.0));
        // Without an installed theme (here) `decorated` changes nothing.
        let port = json!({"id": 1, "generation": 2, "w": 800, "h": 600, "decorated": true});
        let t = Thumbnail::from_port(&port).unwrap();
        assert_eq!((t.w, t.h), (800.0, 600.0));
    }

    #[test]
    fn ports_read_leniently() {
        assert_eq!(
            Tip::from_port(&json!("Mail")).unwrap().title,
            "Mail",
            "a string is a title"
        );
        let tip = Tip::from_port(&json!({"title": " Term ", "subtitle": "~/src",
            "lines": ["one", 2, "", "two"], "extra": true}))
        .unwrap();
        assert_eq!(
            (tip.title.as_str(), tip.subtitle.as_str(), tip.lines),
            ("Term", "~/src", vec!["one".to_owned(), "two".to_owned()])
        );
        assert_eq!(Tip::from_port(&json!({"title": "", "lines": []})), None);
        assert_eq!(Tip::from_port(&json!(3)), None);
        assert_eq!(
            Tip::from_port(&json!({"title": "a\nb\u{7}c"}))
                .unwrap()
                .title,
            "abc",
            "control characters are dropped"
        );
        let many = json!({"lines": (0..20).map(|i| i.to_string()).collect::<Vec<_>>()});
        assert_eq!(Tip::from_port(&many).unwrap().lines.len(), MAX_LINES);
    }
}
