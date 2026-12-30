// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Serialized computed-value comparison over every property both engines serialize.

use std::sync::OnceLock;

use rustc_hash::FxHashMap;
use sand::computed::{StyleId, StylePool};
use style::properties::{ComputedValues, NonCustomPropertyId};
use style::servo_arc::Arc as ServoArc;

/// One property whose serialized computed values differ.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SerializedDiff {
    pub property: &'static str,
    pub expected: String,
    pub actual: String,
}

/// One pair of styles: how many properties were compared and which of them differ.
#[derive(Clone, Debug, Default)]
pub(crate) struct PairDiff {
    pub compared: usize,
    pub diffs: Vec<SerializedDiff>,
}

/// Mismatches per unique (Sand style, Stylo style) pair, so pages share the work.
#[derive(Default)]
pub(crate) struct SerializedCache {
    pairs: FxHashMap<(u32, usize), (ServoArc<ComputedValues>, PairDiff)>,
}

impl SerializedCache {
    pub(crate) fn pair(
        &mut self,
        cv: &ServoArc<ComputedValues>,
        sid: StyleId,
        pool: &StylePool,
    ) -> &PairDiff {
        let key = (sid.0, (&**cv as *const ComputedValues) as usize);
        let entry = self
            .pairs
            .entry(key)
            .or_insert_with(|| (cv.clone(), compare_pair(cv, sid, pool)));
        &entry.1
    }
}

fn compare_pair(cv: &ComputedValues, sid: StyleId, pool: &StylePool) -> PairDiff {
    let mut pair = PairDiff::default();
    for &name in shared_properties() {
        let Some(expected) = crate::coverage::stylo_property_value(cv, name) else {
            continue;
        };
        let Some(actual) = pool.serialize_property(sid, name) else {
            continue;
        };
        pair.compared += 1;
        let expected = normalize_serialized(&expected);
        let actual = normalize_serialized(&actual);
        if expected != actual {
            pair.diffs.push(SerializedDiff {
                property: name,
                expected,
                actual,
            });
        }
    }
    pair
}

/// Names both engines serialize, minus the properties with dedicated comparators.
pub(crate) fn shared_properties() -> &'static [&'static str] {
    static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let skipped = skipped_properties();
        NonCustomPropertyId::iter()
            .filter_map(|id| id.as_longhand())
            .map(|longhand| longhand.name())
            .filter(|name| sand::properties::lookup_property(name).is_some())
            .filter(|name| !skipped.contains(name))
            .collect()
    })
}

fn skipped_properties() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = DEDICATED.split_whitespace().collect();
    for family in sand::properties::ext::FAMILIES {
        for row in *family {
            names.push(sand::properties::property_meta(row.id).name());
        }
    }
    names
}

/// Formatting-only canonicalization of a serialized value: whitespace runs outside quoted
/// strings become one space and the ends are trimmed. Anything else stays distinct.
pub(crate) fn normalize_serialized(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut pending_space = false;
    for ch in value.chars() {
        if let Some(open) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == open {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_ascii_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    normalize_zero_lengths(&out)
}

/// Fold a standalone `0px` to `0`, since the serializers disagree only in text format.
fn normalize_zero_lengths(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if let Some(open) = quote {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == open {
                quote = None;
            }
            i += 1;
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '0' && i + 2 < chars.len() && chars[i + 1] == 'p' && chars[i + 2] == 'x' {
            let before = i.checked_sub(1).map(|j| chars[j]);
            let after = chars.get(i + 3).copied();
            if before.is_none_or(is_boundary) && after.is_none_or(is_boundary) {
                out.push('0');
                i += 3;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }
    out
}

fn is_boundary(ch: char) -> bool {
    !ch.is_ascii_alphanumeric() && ch != '_' && ch != '.'
}

/// Properties the dedicated comparators already report, with their own tolerances.
const DEDICATED: &str = "display position float clear box-sizing writing-mode direction width \
    height min-width min-height max-width max-height top right bottom left overflow-x overflow-y \
    font-size font-weight font-style line-height text-align white-space color background-color \
    opacity visibility z-index flex-direction flex-wrap flex-grow flex-shrink flex-basis order \
    align-items align-self align-content justify-content justify-items justify-self row-gap \
    column-gap outline-width letter-spacing word-spacing text-indent tab-size word-break \
    overflow-wrap table-layout border-collapse caption-side list-style-type mix-blend-mode \
    grid-auto-flow grid-template-columns grid-template-rows grid-column-start grid-column-end \
    grid-row-start grid-row-end grid-template-areas clip-path content margin-top margin-right \
    margin-bottom margin-left padding-top padding-right padding-bottom padding-left \
    border-top-width border-right-width border-bottom-width border-left-width border-top-style \
    border-right-style border-bottom-style border-left-style";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_properties_cover_new_longhands_and_skip_dedicated() {
        let names = shared_properties();
        for name in [
            "aspect-ratio",
            "border-top-left-radius",
            "font-family",
            "orphans",
        ] {
            assert!(names.contains(&name), "missing {name}");
        }
        for name in ["display", "margin-top", "content", "grid-template-columns"] {
            assert!(!names.contains(&name), "dedicated property {name} listed");
        }
    }

    #[test]
    fn normalization_folds_spacing_but_keeps_value_differences() {
        assert_eq!(normalize_serialized("  rgb(1,  2, 3) "), "rgb(1, 2, 3)");
        assert_eq!(normalize_serialized("\"a  b\""), "\"a  b\"");
        assert_ne!(normalize_serialized("4px"), normalize_serialized("5px"));
    }
}
