// SPDX-License-Identifier: MIT OR Apache-2.0
// Copyright 2026 Mark Constable <mc@mixviu.ai>
//! Middle elision for file names and paths, measured with the real font.

use unicode_segmentation::UnicodeSegmentation;

/// `text` shortened in the middle to fit `width`, as `measure` measures it.
/// Balance the stem on either side of the ellipsis and reserve space for
/// up to 12 graphemes of the extension. Prefer the last path segment.
pub fn middle(text: &str, width: f32, mut measure: impl FnMut(&str) -> f32) -> String {
    if text.is_empty() || !width.is_finite() || width <= 0.0 {
        return String::new();
    }
    if measure(text) <= width {
        return text.to_owned();
    }
    let ellipsis_width = measure("…");
    if ellipsis_width > width {
        return String::new();
    }
    let boundaries: Vec<_> = text
        .grapheme_indices(true)
        .map(|(i, _)| i)
        .chain(std::iter::once(text.len()))
        .collect();
    let count = boundaries.len() - 1;
    let name_byte = text.rfind('/').map_or(0, |slash| slash + 1);
    let extension = text
        .rfind('.')
        .filter(|i| *i > name_byte && *i + 1 < text.len())
        .filter(|_| !text[name_byte..].starts_with('.'))
        .and_then(|i| boundaries.binary_search(&i).ok());

    let name = boundaries.binary_search(&name_byte).unwrap_or(0);
    if name > 0 && name < count {
        if name > 1 {
            let tail = &text[boundaries[name - 1]..];
            let mut best = format!("…{tail}");
            if measure(&best) <= width {
                longest_fit(0, name - 2, |keep| {
                    let candidate = format!("{}…{tail}", &text[..boundaries[keep]]);
                    let fits = measure(&candidate) <= width;
                    if fits {
                        best = candidate;
                    }
                    fits
                });
                return best;
            }
        }
        let file = format!("…{}", &text[boundaries[name]..]);
        if measure(&file) <= width {
            return file;
        }
    }
    let name = if name == count { 0 } else { name };
    let stem = extension.unwrap_or(count);
    let max_keep = (stem - name).saturating_sub(1);

    let extension_len = count - stem;
    let ending = |keep, keep_dot| {
        if keep == 0 {
            String::new()
        } else if keep_dot {
            format!(".{}", &text[boundaries[count - keep]..])
        } else {
            text[boundaries[count - keep]..].to_owned()
        }
    };
    let mut base_width = ellipsis_width;
    let mut best = String::from("…");
    let max_extension = extension_len.min(12);
    let mut fit_extension = |keep_dot| {
        let mut fits = |keep| {
            let candidate = format!("…{}", ending(keep, keep_dot));
            let measured_width = measure(&candidate);
            if measured_width <= width {
                base_width = measured_width;
                best = candidate;
                true
            } else {
                false
            }
        };
        if max_extension > 0 && fits(max_extension) {
            max_extension
        } else {
            longest_fit(0, max_extension.saturating_sub(1), fits)
        }
    };
    let mut keep_dot = extension_len > 12;
    let mut keep_extension = fit_extension(keep_dot);
    if keep_dot && keep_extension == 0 {
        keep_dot = false;
        keep_extension = fit_extension(keep_dot);
    }
    let ending = ending(keep_extension, keep_dot);
    let candidate = |left, right| {
        format!(
            "{}…{}{ending}",
            &text[boundaries[name]..boundaries[name + left]],
            &text[boundaries[stem - right]..boundaries[stem]]
        )
    };

    // Fit the end into half the remaining width, then give the start the
    // rest. This gives the start the extra grapheme when widths are equal.
    let half_width = base_width + (width - base_width) / 2.0;
    let mut right_width = base_width;
    let right = longest_fit(0, max_keep, |keep| {
        let candidate = candidate(0, keep);
        let measured_width = measure(&candidate);
        if measured_width <= half_width {
            right_width = measured_width;
            best = candidate;
            true
        } else {
            false
        }
    });
    let mut used_width = right_width;
    let left = longest_fit(0, max_keep - right, |keep| {
        let candidate = candidate(keep, right);
        let measured_width = measure(&candidate);
        if measured_width <= width {
            used_width = measured_width;
            best = candidate;
            true
        } else {
            false
        }
    });
    if used_width - right_width < half_width - base_width {
        longest_fit(right, max_keep - left, |keep| {
            let candidate = candidate(left, keep);
            let fits = measure(&candidate) <= width;
            if fits {
                best = candidate;
            }
            fits
        });
    }
    best
}

/// Search an inclusive range whose lower bound is already known to fit.
/// Each step halves the range and measures at most one candidate.
fn longest_fit(mut low: usize, mut high: usize, mut fits: impl FnMut(usize) -> bool) -> usize {
    while low < high {
        let keep = low + (high - low).div_ceil(2);
        if fits(keep) {
            low = keep;
        } else {
            high = keep - 1;
        }
    }
    low
}

/// [`middle`] measured with `font` in `ui`.
pub fn fit(ui: &egui::Ui, text: &str, font: &egui::FontId, width: f32) -> String {
    let painter = ui.painter();
    middle(text, width, |s| {
        painter
            .layout_no_wrap(s.to_owned(), font.clone(), egui::Color32::PLACEHOLDER)
            .size()
            .x
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One unit per grapheme.
    fn chars(s: &str) -> f32 {
        s.graphemes(true).count() as f32
    }

    #[test]
    fn balances_the_stem_and_keeps_the_extension() {
        assert_eq!(middle("short.txt", 20.0, chars), "short.txt");
        let name = "abcdefghijklmnopqrstuvwxyz.txt";
        assert_eq!(middle(name, 12.0, chars), "abcd…xyz.txt");
        assert_eq!(middle(name, 13.0, chars), "abcd…wxyz.txt");
        assert_eq!(
            middle("alphabet.123456789012", 18.0, chars),
            "al…et.123456789012"
        );
    }

    #[test]
    fn keeps_distinguishing_ends() {
        assert_eq!(
            middle("requester-01234567801.txt", 13.0, chars),
            "requ…7801.txt"
        );
        assert_eq!(
            middle("requester-01234567802.txt", 13.0, chars),
            "requ…7802.txt"
        );
    }

    #[test]
    fn balances_measured_widths() {
        let measure = |s: &str| s.chars().map(|c| if c == 'W' { 3.0 } else { 1.0 }).sum();
        assert_eq!(middle("WWWWiiiiiiii", 13.0, measure), "WW…iiiiii");
    }

    #[test]
    fn names_without_an_extension() {
        assert_eq!(middle("abcdefghijkl", 6.0, chars), "abc…kl");
        assert_eq!(middle(".config.local", 6.0, chars), ".co…al");
    }

    #[test]
    fn keeps_the_tail_of_a_long_extension() {
        assert_eq!(middle("alphabet.abcdefghijklmnop", 2.0, chars), "…p");
        assert_eq!(
            middle("alphabet.abcdefghijklmnop", 18.0, chars),
            "al…et.efghijklmnop"
        );
    }

    #[test]
    fn degenerate_widths() {
        assert_eq!(middle("abc", 0.0, chars), "");
        assert_eq!(middle("", 10.0, chars), "");
        assert_eq!(middle("abcdef", 0.5, chars), "");
        assert_eq!(middle("abcdef", 1.0, chars), "…");
        assert_eq!(middle("long-name.txt", 2.0, chars), "…t");
        assert_eq!(middle("abc", f32::NAN, chars), "");
    }

    #[test]
    fn graphemes_are_never_split() {
        assert_eq!(
            middle("👩‍👩‍👧‍👦e\u{301}abcd👩‍💻.png", 8.0, chars),
            "👩‍👩‍👧‍👦e\u{301}…👩‍💻.png"
        );
    }

    #[test]
    fn paths_prefer_the_last_segment() {
        let path = "/home/user/dir.d/file.txt";
        assert_eq!(middle(path, 13.0, chars), "/ho…/file.txt");
        assert_eq!(middle(path, 9.0, chars), "…file.txt");
        assert_eq!(
            middle("/home/user/dir.d/long-name-without-ext", 12.0, chars),
            "long-n…t-ext"
        );
    }

    #[test]
    fn balances_a_2000_grapheme_name() {
        let name = "a".repeat(998) + &"z".repeat(998) + ".txt";
        assert_eq!(middle(&name, 16.0, chars), "aaaaaa…zzzzz.txt");
    }

    #[test]
    fn limits_measurements_on_long_names() {
        let mut calls = 0;
        let name = "a".repeat(50_000) + &"z".repeat(50_000) + ".txt";
        let result = middle(&name, 50.0, |s| {
            calls += 1;
            chars(s)
        });
        // Three initial measurements and two searches of at most 17 steps.
        assert!(calls <= 37, "{calls}");
        assert_eq!(result, format!("{}…{}.txt", "a".repeat(23), "z".repeat(22)));
    }
}
