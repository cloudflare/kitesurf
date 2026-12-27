// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

use super::{parse_selector_list, DocPresence, ElementState};
use crate::limits::StyleLimits;
use crate::properties::{packed_find_ci, packed_names, packed_values};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FilteredSelector {
    Dead,
    AllAlive,
    Filtered,
}

packed_values!(
    STATE_PSEUDO_NAMES,
    STATE_PSEUDO_OFFSETS,
    STATE_PSEUDO_LENS,
    STATE_PSEUDO_VALUES: ElementState;
    "hover" => ElementState::HOVER,
    "active" => ElementState::ACTIVE,
    "focus" => ElementState::FOCUS,
    "focus-within" => ElementState::FOCUS_WITHIN,
    "focus-visible" => ElementState::FOCUS_VISIBLE,
    "checked" => ElementState::CHECKED,
    "indeterminate" => ElementState::INDETERMINATE,
    "disabled" => ElementState::DISABLED,
    "enabled" => ElementState::ENABLED,
    "required" => ElementState::REQUIRED,
    "optional" => ElementState::OPTIONAL,
    "read-only" => ElementState::READ_ONLY,
    "read-write" => ElementState::READ_WRITE,
    "valid" => ElementState::VALID,
    "invalid" => ElementState::INVALID,
    "user-valid" => ElementState::USER_VALID,
    "user-invalid" => ElementState::USER_INVALID,
    "in-range" => ElementState::IN_RANGE,
    "out-of-range" => ElementState::OUT_OF_RANGE,
    "link" => ElementState::LINK,
    "visited" => ElementState::VISITED,
    "target" => ElementState::TARGET,
    "default" => ElementState::DEFAULT,
    "defined" => ElementState::DEFINED,
    "fullscreen" => ElementState::FULLSCREEN,
    "modal" => ElementState::MODAL,
    "popover-open" => ElementState::POPOVER_OPEN,
    "open" => ElementState::OPEN,
    "placeholder-shown" => ElementState::PLACEHOLDER_SHOWN,
    "autofill" => ElementState::AUTOFILL,
);

pub fn selector_text_may_match(raw: &str, presence: &DocPresence) -> bool {
    any_branch_may_match(raw, presence, 0)
}

pub fn filter_selector_list_text(
    raw: &str,
    presence: &DocPresence,
    out: &mut String,
) -> FilteredSelector {
    filter_selector_list_text_limits(raw, presence, &StyleLimits::default(), out)
}

pub fn filter_selector_list_text_limits(
    raw: &str,
    presence: &DocPresence,
    limits: &StyleLimits,
    out: &mut String,
) -> FilteredSelector {
    let bytes = raw.as_bytes();
    let (mut branch_alive, mut end) = branch_may_match_end(raw, 0, presence, 0);
    if end >= bytes.len() {
        return if branch_alive {
            FilteredSelector::AllAlive
        } else {
            FilteredSelector::Dead
        };
    }
    let mut total = 0usize;
    let mut start = 0usize;
    // Alive branch text stays in `raw` until a dead branch forces a rewrite.
    let mut kept: SmallVec<[&str; 8]> = SmallVec::new();
    let mut unchecked: SmallVec<[&str; 4]> = SmallVec::new();
    loop {
        total += 1;
        if branch_alive {
            kept.push(raw.get(start..end).unwrap_or("").trim_ascii());
        } else {
            let branch = raw.get(start..end).unwrap_or("");
            if !branch_known_valid(branch) {
                unchecked.push(branch);
            }
        }
        if end >= bytes.len() {
            break;
        }
        start = end + 1;
        (branch_alive, end) = branch_may_match_end(raw, start, presence, 0);
    }
    if kept.is_empty() {
        out.clear();
        return FilteredSelector::Dead;
    }
    if kept.len() == total {
        return FilteredSelector::AllAlive;
    }
    // One invalid branch drops the whole rule. This only matters when another branch is alive.
    let invalid = |branch: &&str| parse_selector_list(branch, limits).is_err();
    if unchecked.iter().any(invalid) {
        out.clear();
        return FilteredSelector::Dead;
    }
    out.clear();
    for (index, branch) in kept.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(branch);
    }
    FilteredSelector::Filtered
}

// True when a dropped branch is only a sequence of known-valid simple tokens.
fn branch_known_valid(branch: &str) -> bool {
    let bytes = branch.as_bytes();
    let mut index = 0usize;
    // False at the start and after a combinator, where a compound has to follow.
    let mut compound = false;
    while let Some(&byte) = bytes.get(index) {
        if byte.is_ascii_whitespace() {
            index += 1;
        } else if matches!(byte, b'>' | b'+' | b'~') {
            if !compound {
                return false;
            }
            compound = false;
            index += 1;
        } else if byte == b'.' || byte == b'#' {
            let (next, escaped) = scan_ident(bytes, index + 1);
            if escaped || next == index + 1 {
                return false;
            }
            compound = true;
            index = next;
        } else if byte == b':' {
            let (next, escaped) = scan_ident(bytes, index + 1);
            if escaped || next == index + 1 || bytes.get(next) == Some(&b'(') {
                return false;
            }
            let name = branch.get(index + 1..next).unwrap_or("");
            let known = packed_find_ci(
                STATE_PSEUDO_NAMES,
                &STATE_PSEUDO_OFFSETS,
                &STATE_PSEUDO_LENS,
                name,
            )
            .is_some();
            if !known {
                return false;
            }
            compound = true;
            index = next;
        } else if IDENT_BYTE[byte as usize] & 2 != 0 {
            let (next, escaped) = scan_ident(bytes, index);
            if escaped || next == index || bytes.get(next) == Some(&b'|') {
                return false;
            }
            compound = true;
            index = next;
        } else {
            return false;
        }
    }
    compound
}

fn skip_quoted(bytes: &[u8], start: usize) -> usize {
    let quote = bytes.get(start).copied().unwrap_or(0);
    let mut index = start + 1;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'\\' {
            index += 2;
        } else if byte == quote {
            return index + 1;
        } else {
            index += 1;
        }
    }
    bytes.len()
}

fn find_branch_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    let mut depth = 0u32;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'"' || byte == b'\'' {
            index = skip_quoted(bytes, index);
        } else if byte == b'\\' {
            index += 2;
        } else if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index = skip_comment(bytes, index);
        } else if byte == b'(' || byte == b'[' {
            depth += 1;
            index += 1;
        } else if byte == b')' || byte == b']' {
            depth = depth.saturating_sub(1);
            index += 1;
        } else if byte == b',' && depth == 0 {
            return index;
        } else {
            index += 1;
        }
    }
    bytes.len()
}

fn skip_comment(bytes: &[u8], start: usize) -> usize {
    let base = (start + 2).min(bytes.len());
    let rest = &bytes[base..];
    let at = rest
        .windows(2)
        .position(|pair| pair[0] == b'*' && pair[1] == b'/');
    base + at.map_or(rest.len(), |pos| pos + 2)
}

fn group_end(bytes: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    let mut depth = 1u32;
    let mut index = start + 1;
    while let Some(&byte) = bytes.get(index) {
        if byte == b'"' || byte == b'\'' {
            index = skip_quoted(bytes, index);
        } else if byte == b'\\' {
            index += 2;
        } else if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index = skip_comment(bytes, index);
        } else if byte == open {
            depth += 1;
            index += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                return Some(index + 1);
            }
            index += 1;
        } else {
            index += 1;
        }
    }
    None
}

fn skip_group(bytes: &[u8], start: usize, open: u8, close: u8) -> usize {
    group_end(bytes, start, open, close).unwrap_or(bytes.len())
}

// Bit 0: CSS ident byte (ASCII alphanumeric, '-', '_', non-ASCII). Bit 1: ident
// start byte (an ident byte that is not an ASCII digit).
const IDENT_BYTE: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut byte = 0usize;
    while byte < 256 {
        let b = byte as u8;
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b >= 0x80 {
            table[byte] = if b.is_ascii_digit() { 1 } else { 3 };
        }
        byte += 1;
    }
    table
};

fn scan_ident(bytes: &[u8], start: usize) -> (usize, bool) {
    let mut end = start;
    while let Some(&byte) = bytes.get(end) {
        if IDENT_BYTE[byte as usize] & 1 == 0 {
            break;
        }
        end += 1;
    }
    (end, bytes.get(end) == Some(&b'\\'))
}

fn ident_may_match(raw: &str, range: core::ops::Range<usize>, presence: &DocPresence) -> bool {
    raw.get(range).is_none_or(|ident| {
        ident.is_empty()
            || presence
                .doc_bloom
                .as_ref()
                .is_none_or(|b| b.contains_str(ident))
    })
}

fn check_attr(raw: &str, start: usize, presence: &DocPresence) -> (bool, usize) {
    let bytes = raw.as_bytes();
    let mut name_start = start + 1;
    name_start += bytes
        .get(name_start..)
        .unwrap_or(&[])
        .iter()
        .take_while(|b| b.is_ascii_whitespace())
        .count();
    let (name_end, escaped) = scan_ident(bytes, name_start);
    let next = skip_group(bytes, start, b'[', b']');
    if escaped || bytes.get(name_end) == Some(&b'|') {
        return (true, next);
    }
    let ok = ident_may_match(raw, name_start..name_end, presence);
    (ok, next)
}

const MAX_FUNC_DEPTH: u8 = 3;

fn any_branch_may_match(raw: &str, presence: &DocPresence, depth: u8) -> bool {
    let bytes = raw.as_bytes();
    let mut start = 0usize;
    loop {
        let (alive, end) = branch_may_match_end(raw, start, presence, depth);
        if alive {
            return true;
        }
        if end >= bytes.len() {
            return false;
        }
        start = end + 1;
    }
}

packed_names!(
    SUPPORTED_PSEUDO_ELEMENT_NAMES,
    SUPPORTED_PSEUDO_ELEMENT_OFFSETS,
    SUPPORTED_PSEUDO_ELEMENT_LENS;
    "before", "after", "marker",
);

fn is_supported_pseudo_element(name: &str) -> bool {
    packed_find_ci(
        SUPPORTED_PSEUDO_ELEMENT_NAMES,
        &SUPPORTED_PSEUDO_ELEMENT_OFFSETS,
        &SUPPORTED_PSEUDO_ELEMENT_LENS,
        name,
    )
    .is_some()
}

fn check_pseudo(raw: &str, start: usize, presence: &DocPresence, depth: u8) -> (bool, usize) {
    let bytes = raw.as_bytes();
    let double = bytes.get(start + 1) == Some(&b':');
    let ident_start = start + 1 + usize::from(double);
    let (ident_end, escaped) = scan_ident(bytes, ident_start);
    let name = raw.get(ident_start..ident_end).unwrap_or("");
    let element_alive = !double
        || depth > 0
        || escaped
        || ident_end == ident_start
        || is_supported_pseudo_element(name);
    if bytes.get(ident_end) == Some(&b'(') {
        let Some(end) = group_end(bytes, ident_end, b'(', b')') else {
            return (element_alive, bytes.len().max(start + 2));
        };
        if !element_alive {
            return (false, end.max(start + 2));
        }
        let is_any = name.eq_ignore_ascii_case("is")
            || name.eq_ignore_ascii_case("where")
            || name.eq_ignore_ascii_case("has");
        if !double && depth < MAX_FUNC_DEPTH && is_any {
            let inner = raw.get(ident_end + 1..end - 1).unwrap_or("");
            if !any_branch_may_match(inner, presence, depth + 1) {
                return (false, end.max(start + 2));
            }
        }
        return (true, end.max(start + 2));
    }
    if !element_alive {
        return (false, ident_end.max(start + 1));
    }
    if double || escaped || ident_end == ident_start {
        return (true, ident_end.max(start + 1));
    }
    let ok = packed_find_ci(
        STATE_PSEUDO_NAMES,
        &STATE_PSEUDO_OFFSETS,
        &STATE_PSEUDO_LENS,
        name,
    )
    .and_then(|index| STATE_PSEUDO_VALUES.get(index).copied())
    .is_none_or(|state| (presence.state_mask.0 & state.0) != 0);
    (ok, ident_end)
}

/// Tests the branch at `start` and returns whether it may match with the index of the
/// comma that ends it, or the text length.
fn branch_may_match_end(
    raw: &str,
    start: usize,
    presence: &DocPresence,
    depth: u8,
) -> (bool, usize) {
    let bytes = raw.as_bytes();
    let mut index = start;
    while let Some(&byte) = bytes.get(index) {
        let flags = IDENT_BYTE[byte as usize];
        if flags & 2 != 0 {
            let (next, escaped) = scan_ident(bytes, index);
            if escaped {
                return (true, find_branch_end(bytes, next));
            }
            if bytes.get(next) == Some(&b'|') {
                index = next + 1;
            } else if ident_may_match(raw, index..next, presence) {
                index = next;
            } else {
                return (false, find_branch_end(bytes, next));
            }
        } else if flags & 1 != 0 || byte.is_ascii_whitespace() {
            index += 1;
        } else if byte == b'.' || byte == b'#' {
            let (next, escaped) = scan_ident(bytes, index + 1);
            if escaped {
                return (true, find_branch_end(bytes, next));
            }
            if !ident_may_match(raw, index + 1..next, presence) {
                return (false, find_branch_end(bytes, next));
            }
            index = next;
        } else if byte == b':' {
            let (ok, next) = check_pseudo(raw, index, presence, depth);
            if !ok {
                return (false, find_branch_end(bytes, next));
            }
            index = next;
        } else if byte == b'[' {
            let (ok, next) = check_attr(raw, index, presence);
            if !ok {
                return (false, find_branch_end(bytes, next));
            }
            index = next;
        } else if byte == b'(' {
            index = skip_group(bytes, index, b'(', b')');
        } else if byte == b'/' && bytes.get(index + 1) == Some(&b'*') {
            index = skip_comment(bytes, index);
        } else if byte == b'"' || byte == b'\'' {
            index = skip_quoted(bytes, index);
        } else if byte == b'\\' {
            return (true, find_branch_end(bytes, index));
        } else if byte == b',' {
            return (true, index);
        } else {
            index += 1;
        }
    }
    (true, bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{DomView, TestDom};
    use crate::selectors::scan_doc_presence;

    fn presence(state: ElementState) -> DocPresence {
        let mut dom = TestDom::new();
        let root = dom.root();
        let span = dom.create_element("span");
        dom.set_attr(span, "id", "main");
        dom.set_attr(span, "class", "present sm:flex");
        dom.set_attr(span, "data-role", "hero");
        dom.set_state(span, state);
        dom.append_child(root, span);
        scan_doc_presence(&dom)
    }

    #[test]
    fn rejects_missing_tokens() {
        let p = presence(ElementState::HOVER);
        assert!(selector_text_may_match(".present", &p));
        assert!(selector_text_may_match("#main", &p));
        assert!(selector_text_may_match("span", &p));
        assert!(selector_text_may_match("[data-role]", &p));
        assert!(!selector_text_may_match(".missing", &p));
        assert!(!selector_text_may_match("div", &p));
    }

    #[test]
    fn keeps_negated_and_functional_pseudos() {
        let p = presence(ElementState::HOVER);
        assert!(selector_text_may_match(":not(.missing)", &p));
        assert!(selector_text_may_match(":is(.present, .missing)", &p));
        assert!(selector_text_may_match("/* .missing */ .present", &p));
        assert!(!selector_text_may_match(":has(.missing)", &p));
        assert!(!selector_text_may_match(":is(.missing, .other)", &p));
        assert!(!selector_text_may_match(":where(.missing, .other)", &p));
        assert!(selector_text_may_match(
            ":is(.present, :where(.missing, .other))",
            &p
        ));
        assert!(!selector_text_may_match(
            ":is(:where(.missing, .other), .also-missing)",
            &p
        ));
    }

    fn presence_with_class(tag: &str, class: &str, state: ElementState) -> DocPresence {
        let mut dom = TestDom::new();
        let root = dom.root();
        let element = dom.create_element(tag);
        dom.set_attr(element, "id", "main");
        dom.set_attr(element, "class", class);
        dom.set_state(element, state);
        dom.append_child(root, element);
        scan_doc_presence(&dom)
    }

    #[test]
    fn prefilters_inside_has() {
        let mut out = String::new();
        let warning = presence_with_class("body", "doc-floating-warning", ElementState::EMPTY);
        let plain = presence_with_class("body", "other", ElementState::EMPTY);
        let sel = "body:has(.doc-floating-warning) [id]";
        let status = filter_selector_list_text(sel, &warning, &mut out);
        assert_eq!(status, FilteredSelector::AllAlive);
        let status = filter_selector_list_text(sel, &plain, &mut out);
        assert_eq!(status, FilteredSelector::Dead);
        let btn = presence_with_class("span", "btn", ElementState::HOVER);
        let status = filter_selector_list_text(".btn:has(:focus-visible)", &btn, &mut out);
        assert_eq!(status, FilteredSelector::Dead);
        let focused = presence_with_class("span", "btn", ElementState::FOCUS_VISIBLE);
        let status = filter_selector_list_text(".btn:has(:focus-visible)", &focused, &mut out);
        assert_eq!(status, FilteredSelector::AllAlive);
        let card = presence_with_class("div", "card present", ElementState::EMPTY);
        let dead = ".card:has(> .missing, + .also-missing)";
        let status = filter_selector_list_text(dead, &card, &mut out);
        assert_eq!(status, FilteredSelector::Dead);
        let mixed = ".card:has(> .missing, > .present)";
        let status = filter_selector_list_text(mixed, &card, &mut out);
        assert_eq!(status, FilteredSelector::AllAlive);
        let negated = ".card:not(:has(> .missing))";
        let status = filter_selector_list_text(negated, &card, &mut out);
        assert_eq!(status, FilteredSelector::AllAlive);
    }

    #[test]
    fn doc_bloom_rejects_absent_classes() {
        use crate::selectors::DocBloom;

        let mut bloom = DocBloom::new();
        for index in 0..1500 {
            bloom.insert_str(&format!("class-{index}"));
        }
        let mut rejected = 0usize;
        for index in 0..4000 {
            if !bloom.contains_str(&format!("absent-{index}")) {
                rejected += 1;
            }
        }
        assert!(rejected * 100 > 4000 * 95, "rejected {rejected}/4000");
    }

    #[test]
    fn keeps_escaped_idents() {
        let p = presence(ElementState::HOVER);
        assert!(selector_text_may_match(".sm\\:flex", &p));
        assert!(selector_text_may_match(".missing\\:x", &p));
    }

    #[test]
    fn rejects_absent_states() {
        let p = presence(ElementState::HOVER);
        assert!(selector_text_may_match(".present:hover", &p));
        assert!(!selector_text_may_match(".present:focus", &p));
        let plain = presence(ElementState::EMPTY);
        assert!(!selector_text_may_match(".present:hover", &plain));
    }

    #[test]
    fn filters_selector_lists() {
        let p = presence(ElementState::HOVER);
        let mut out = String::new();
        let status = filter_selector_list_text("div.missing, span.present", &p, &mut out);
        assert_eq!(status, FilteredSelector::Filtered);
        assert_eq!(out, "span.present");
        let status = filter_selector_list_text("span.present, .present", &p, &mut out);
        assert_eq!(status, FilteredSelector::AllAlive);
        let status = filter_selector_list_text(".missing, #other", &p, &mut out);
        assert_eq!(status, FilteredSelector::Dead);
    }

    #[test]
    fn respects_quotes_and_namespaces() {
        let p = presence(ElementState::HOVER);
        let mut out = String::new();
        let raw = r#"[data-role="a,b"], .missing"#;
        let status = filter_selector_list_text(raw, &p, &mut out);
        assert_eq!(status, FilteredSelector::Filtered);
        assert_eq!(out, r#"[data-role="a,b"]"#);
        assert!(!selector_text_may_match("svg|missing", &p));
    }

    #[test]
    fn drops_unsupported_pseudo_elements() {
        let p = presence_with_class("li", "foo", ElementState::HOVER);
        let status = |raw: &str| {
            let mut out = String::new();
            filter_selector_list_text(raw, &p, &mut out)
        };
        let dead = ["input::placeholder", "::-webkit-scrollbar", "::selection"];
        assert!(dead.iter().all(|raw| status(raw) == FilteredSelector::Dead));
        let alive = [".foo::before", ".foo::after", "li::marker"];
        assert!(alive
            .iter()
            .all(|raw| status(raw) == FilteredSelector::AllAlive));
        assert!(selector_text_may_match(":not(::placeholder)", &p));
    }

    #[test]
    fn splits_lists_only_at_top_level_commas() {
        let p = presence(ElementState::HOVER);
        let mut out = String::new();
        let status = filter_selector_list_text(".present /* , */, .missing", &p, &mut out);
        assert_eq!(status, FilteredSelector::Filtered);
        assert_eq!(out, ".present /* , */");
        let status = filter_selector_list_text(":is(.present, .missing), .missing", &p, &mut out);
        assert_eq!(status, FilteredSelector::Filtered);
        assert_eq!(out, ":is(.present, .missing)");
        let status = filter_selector_list_text(":not(.missing, .other), .missing", &p, &mut out);
        assert_eq!(status, FilteredSelector::Filtered);
        assert_eq!(out, ":not(.missing, .other)");
        assert!(selector_text_may_match(".present/* .missing */", &p));
        assert!(selector_text_may_match(
            r#":is([data-role="a,b"], .missing)"#,
            &p
        ));
        assert!(!selector_text_may_match(
            r#":is([data-role="a,b"].missing)"#,
            &p
        ));
    }

    #[test]
    fn unterminated_selectors_stay_alive() {
        let p = presence(ElementState::HOVER);
        let mut out = String::new();
        assert!(selector_text_may_match(".present:is(.missing", &p));
        assert!(selector_text_may_match("[data-role=\"a,b", &p));
        assert!(selector_text_may_match(".present /* open", &p));
        assert!(selector_text_may_match(":not(.present, .missing", &p));
        let status = filter_selector_list_text(".present, .missing:is(.x", &p, &mut out);
        assert_eq!(status, FilteredSelector::Dead);
    }

    #[test]
    fn dropped_branches_must_be_valid() {
        let p = presence_with_class("div", "present", ElementState::EMPTY);
        let mut out = String::new();
        let status = filter_selector_list_text("div, .absent:unknown", &p, &mut out);
        assert_eq!(status, FilteredSelector::Dead);
        let status = filter_selector_list_text("div, ::nonexistent", &p, &mut out);
        assert_eq!(status, FilteredSelector::Dead);
        for invalid in ["div, .absent >", "div, > .absent", "div, .absent > > .b"] {
            let status = filter_selector_list_text(invalid, &p, &mut out);
            assert_eq!(status, FilteredSelector::Dead, "{invalid}");
        }
        let status = filter_selector_list_text("div, .absent > .b + p", &p, &mut out);
        assert_eq!(status, FilteredSelector::Filtered);
        let status = filter_selector_list_text("div, .absent", &p, &mut out);
        assert_eq!(status, FilteredSelector::Filtered);
        assert_eq!(out, "div");
    }

    #[test]
    fn keeps_escaped_branches_in_lists() {
        let p = presence(ElementState::HOVER);
        let mut out = String::new();
        let status = filter_selector_list_text("", &p, &mut out);
        assert_eq!(status, FilteredSelector::AllAlive);
        let status = filter_selector_list_text(",", &p, &mut out);
        assert_eq!(status, FilteredSelector::AllAlive);
        let status = filter_selector_list_text(" .present , .present ", &p, &mut out);
        assert_eq!(status, FilteredSelector::AllAlive);
        let status = filter_selector_list_text(".missing,.missing", &p, &mut out);
        assert_eq!(status, FilteredSelector::Dead);
        let status = filter_selector_list_text(".sm\\:flex, .missing", &p, &mut out);
        assert_eq!(status, FilteredSelector::Filtered);
        assert_eq!(out, ".sm\\:flex");
        let status = filter_selector_list_text(".missing, .sm\\:flex", &p, &mut out);
        assert_eq!(status, FilteredSelector::Filtered);
        assert_eq!(out, ".sm\\:flex");
    }
}
