// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Legacy vendor pseudo-element compat rewrites applied before Stylo parses CSS.

use crate::attr_references::AttrReferences;

const THUMB_PSEUDOS: [&str; 2] = ["::-webkit-slider-thumb", "::-moz-range-thumb"];

/// Whether either thumb pseudo-element ends at the `h` at `h_pos`.
#[inline]
fn matches_thumb_at_h(bytes: &[u8], h_pos: usize) -> bool {
    THUMB_PSEUDOS.iter().any(|pseudo| {
        h_pos + 4 >= pseudo.len()
            && bytes[h_pos + 4 - pseudo.len()..].starts_with(pseudo.as_bytes())
    })
}

/// What one scan of a sheet finds: where the thumb pseudo-elements start, and the attributes
/// that `attr()` reads.
pub(crate) struct SheetScan {
    pub thumb_at: Vec<usize>,
    pub attr_references: AttrReferences,
}

impl SheetScan {
    /// Scan the sheet once for both the thumb pseudo-elements and `attr(` calls.
    pub(crate) fn of(css: &str) -> Self {
        let mut scan = Self {
            thumb_at: Vec::new(),
            attr_references: AttrReferences::default(),
        };
        let bytes = css.as_bytes();
        let start;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use core::arch::wasm32::{i8x16_bitmask, i8x16_eq, i8x16_splat, u64x2};
            let h = i8x16_splat(b'h' as i8);
            let u = i8x16_splat(b'u' as i8);
            let paren = i8x16_splat(b'(' as i8);
            let mut prev_h = false;
            let mut offset = 0usize;
            for chunk in bytes.chunks_exact(16) {
                let Ok(arr) = <&[u8; 16]>::try_from(chunk) else {
                    break;
                };
                let lo = u64::from_le_bytes([
                    arr[0], arr[1], arr[2], arr[3], arr[4], arr[5], arr[6], arr[7],
                ]);
                let hi = u64::from_le_bytes([
                    arr[8], arr[9], arr[10], arr[11], arr[12], arr[13], arr[14], arr[15],
                ]);
                let v = u64x2(lo, hi);
                let mut parens = i8x16_bitmask(i8x16_eq(v, paren));
                while parens != 0 {
                    let pos = parens.trailing_zeros() as usize;
                    scan.paren(css, offset + pos);
                    parens &= parens - 1;
                }
                let h_mask = i8x16_bitmask(i8x16_eq(v, h));
                let u_mask = i8x16_bitmask(i8x16_eq(v, u));
                if prev_h && (u_mask & 1) != 0 && matches_thumb_at_h(bytes, offset - 1) {
                    scan.thumb_at.push(offset - 1);
                }
                let mut pairs = h_mask & (u_mask >> 1);
                while pairs != 0 {
                    let pos = pairs.trailing_zeros() as usize;
                    if matches_thumb_at_h(bytes, offset + pos) {
                        scan.thumb_at.push(offset + pos);
                    }
                    pairs &= pairs - 1;
                }
                prev_h = (h_mask & (1 << 15)) != 0;
                offset += 16;
            }
            start = if prev_h { offset - 1 } else { offset };
        }
        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            start = 0;
        }
        for i in start..bytes.len() {
            if bytes[i] == b'(' {
                scan.paren(css, i);
            }
            if bytes[i] == b'h' && bytes.get(i + 1) == Some(&b'u') && matches_thumb_at_h(bytes, i) {
                scan.thumb_at.push(i);
            }
        }
        scan
    }

    /// Record the `attr(` at `pos`, the index of its parenthesis.
    #[inline]
    fn paren(&mut self, css: &str, pos: usize) {
        let Some(start) = pos.checked_sub(4) else {
            return;
        };
        let Some(&[a, t1, t2, r]) = css.as_bytes().get(start..pos) else {
            return;
        };
        // Folding ASCII case with bit 5 matches `attr` exactly for these four letters.
        let window = u32::from_le_bytes([a, t1, t2, r]) | 0x2020_2020;
        if window != u32::from_le_bytes(*b"attr") {
            return;
        }
        self.attr_references.add(&css[pos + 1..]);
    }
}

/// Returns `None` when the sheet needs no rewrite, otherwise the original CSS with
/// synthesized `accent-color` rules appended.
pub(crate) fn rewrite_legacy_widget_pseudo_rules(css: &str, thumb_at: &[usize]) -> Option<String> {
    if thumb_at.is_empty() {
        return None;
    }
    let mut extra = String::new();
    let bytes = css.as_bytes();
    let mut last_brace = usize::MAX;
    let mut brace_cursor = 0usize;
    for &h in thumb_at {
        brace_cursor = brace_cursor.max(h);
        while brace_cursor < bytes.len() && !matches!(bytes[brace_cursor], b'{' | b'}') {
            brace_cursor += 1;
        }
        if brace_cursor >= bytes.len() {
            break;
        }
        if bytes[brace_cursor] == b'}' {
            continue;
        }
        let brace = brace_cursor;
        if brace == last_brace {
            continue;
        }
        last_brace = brace;
        let mut seg_start = 0usize;
        for i in (0..h).rev() {
            if matches!(bytes[i], b'{' | b'}') {
                seg_start = i + 1;
                break;
            }
        }
        let selector = css[seg_start..brace].trim();
        let body_start = brace + 1;
        // A nested rule ends the body too, so that nested thumbs do not each scan the whole sheet.
        let Some(rel_end) = css[body_start..].find(['}', '{']) else {
            break;
        };
        let body = &css[body_start..body_start + rel_end];
        process_rule(selector, body, &mut extra);
    }
    if extra.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(css.len() + extra.len());
    out.push_str(css);
    out.push_str(&extra);
    Some(out)
}

/// A selector with the first thumb pseudo-element removed, trimmed at both ends.
fn strip_thumb(sel: &str) -> Option<(&str, &str)> {
    for pseudo in THUMB_PSEUDOS {
        let Some(pos) = sel.find(pseudo) else {
            continue;
        };
        let left = &sel[..pos];
        let right = &sel[pos + pseudo.len()..];
        let (left, right) = trim_joined(left, right);
        return (!left.is_empty() || !right.is_empty()).then_some((left, right));
    }
    None
}

/// Trim the ends of `left` and `right` as if they were joined into one string.
fn trim_joined<'a>(left: &'a str, right: &'a str) -> (&'a str, &'a str) {
    let (left, right) = if left.trim().is_empty() {
        ("", right.trim_start())
    } else {
        (left.trim_start(), right)
    };
    if right.trim().is_empty() {
        (left.trim_end(), "")
    } else {
        (left, right.trim_end())
    }
}

fn process_rule(selector_list: &str, body: &str, extra: &mut String) {
    let Some(color) = extract_background_color(body) else {
        return;
    };
    let start = extra.len();
    extra.push('\n');
    let mut first = true;
    for sel in selector_list.split(',') {
        let Some((left, right)) = strip_thumb(sel.trim()) else {
            continue;
        };
        if !first {
            extra.push_str(", ");
        }
        first = false;
        extra.push_str(left);
        extra.push_str(right);
    }
    if first {
        extra.truncate(start);
        return;
    }
    extra.push_str(" { accent-color: ");
    extra.push_str(color);
    extra.push_str("; }");
}

/// Pull a usable color out of a thumb rule body.
fn extract_background_color(body: &str) -> Option<&str> {
    let mut shorthand: Option<&str> = None;
    for decl in body.split(';') {
        let Some((prop, value)) = decl.split_once(':') else {
            continue;
        };
        let prop = prop.trim();
        let value = value.trim().trim_end_matches("!important").trim();
        if value.is_empty() {
            continue;
        }
        if prop.eq_ignore_ascii_case("background-color") {
            return Some(value);
        }
        if prop.eq_ignore_ascii_case("background")
            && !value.contains("url(")
            && !value.contains("gradient")
            && !value.contains(' ')
        {
            shorthand = Some(value);
        }
    }
    shorthand
}

#[cfg(test)]
mod tests {
    use super::{rewrite_legacy_widget_pseudo_rules, SheetScan};

    #[test]
    fn repeated_thumb_pseudo_without_braces_stays_linear() {
        use std::time::Instant;
        let css = "::-webkit-slider-thumb".repeat(4_800);
        assert!(css.len() > 100_000);
        let scan = SheetScan::of(&css);
        assert_eq!(scan.thumb_at.len(), 4_800);
        let started = Instant::now();
        assert_eq!(
            rewrite_legacy_widget_pseudo_rules(&css, &scan.thumb_at),
            None
        );
        let elapsed = started.elapsed();
        assert!(elapsed.as_secs_f64() < 1.0, "brace scan took {elapsed:?}");
    }

    #[test]
    fn thumb_rule_rewrite_is_preserved() {
        let css = "input::-webkit-slider-thumb { background-color: red; }";
        let scan = SheetScan::of(css);
        let out = rewrite_legacy_widget_pseudo_rules(css, &scan.thumb_at).expect("rewrite");
        assert!(out.ends_with("\ninput { accent-color: red; }"), "{out}");
        assert_eq!(
            rewrite_legacy_widget_pseudo_rules("a { color: red }", &[]),
            None
        );
    }

    #[test]
    fn nested_thumb_rules_without_a_colour_add_nothing() {
        let css = "::-webkit-slider-thumb{".repeat(2_000) + "}";
        let scan = SheetScan::of(&css);
        assert_eq!(scan.thumb_at.len(), 2_000);
        assert_eq!(
            rewrite_legacy_widget_pseudo_rules(&css, &scan.thumb_at),
            None
        );
    }

    #[test]
    fn thumb_rule_inside_media_is_rewritten() {
        let css = "@media (min-width: 1px) { input::-webkit-slider-thumb \
            { background-color: red; } }";
        let scan = SheetScan::of(css);
        let out = rewrite_legacy_widget_pseudo_rules(css, &scan.thumb_at).expect("rewrite");
        assert!(out.ends_with("\ninput { accent-color: red; }"), "{out}");
    }
}
