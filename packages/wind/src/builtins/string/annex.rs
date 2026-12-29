// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Annex B HTML wrapper methods and the `escape`/`unescape` globals.

use alloc::vec::Vec;

use super::extra::uri_global;
use super::{this_string_id, with_string};
use crate::builtins::meta::{self, MethodSpec};
use crate::builtins::uri;
use crate::builtins::{Host, R, arg, global_fn, to_str};
use crate::string::{MAX_STRING_UNITS, check_string_limit};
use crate::value::Value;
use crate::vm::Vm;

const HTML_TAGS: [(&str, Option<&str>); 13] = [
    ("big", None),
    ("blink", None),
    ("b", None),
    ("tt", None),
    ("i", None),
    ("small", None),
    ("strike", None),
    ("sub", None),
    ("sup", None),
    ("a", Some("name")),
    ("font", Some("color")),
    ("font", Some("size")),
    ("a", Some("href")),
];

const QUOT: &[u8] = b"&quot;";
const QUOTE: u16 = b'"' as u16;

fn push_ascii(out: &mut Vec<u16>, text: &str) {
    out.extend(text.bytes().map(u16::from));
}

fn push_escaped_attribute(out: &mut Vec<u16>, value: &[u16]) {
    for &unit in value {
        if unit == QUOTE {
            out.extend(QUOT.iter().map(|&byte| u16::from(byte)));
        } else {
            out.push(unit);
        }
    }
}

fn create_html(tag: &str, attribute: Option<(&str, &[u16])>, content: &[u16]) -> Vec<u16> {
    let mut capacity = content.len().saturating_add(tag.len() * 2 + 5);
    if let Some((name, value)) = attribute {
        capacity = capacity.saturating_add(name.len() + value.len().saturating_mul(6) + 4);
    }
    let mut out = Vec::with_capacity(capacity);
    out.push(u16::from(b'<'));
    push_ascii(&mut out, tag);
    if let Some((name, value)) = attribute {
        out.push(u16::from(b' '));
        push_ascii(&mut out, name);
        push_ascii(&mut out, "=\"");
        push_escaped_attribute(&mut out, value);
        out.push(u16::from(b'"'));
    }
    out.push(u16::from(b'>'));
    out.extend_from_slice(content);
    push_ascii(&mut out, "</");
    push_ascii(&mut out, tag);
    out.push(u16::from(b'>'));
    out
}

fn html_wrapper(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value], magic: u16) -> R<Value> {
    let index = usize::from(magic).checked_sub(1);
    let Some(&(tag, attribute_name)) = index.and_then(|index| HTML_TAGS.get(index)) else {
        unreachable!("invalid HTML wrapper magic");
    };
    let Some(attribute_name) = attribute_name else {
        let id = this_string_id(vm, host, this)?;
        let content = vm.heap.strings.code_units(id);
        let units = create_html(tag, None, &content);
        check_string_limit(units.len(), MAX_STRING_UNITS as usize)?;
        return Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)));
    };
    with_string(vm, host, this, true, |vm, host, id| {
        let attribute_id = to_str(vm, host, arg(args, 0))?;
        let content = vm.heap.strings.code_units(id);
        let attribute = vm.heap.strings.code_units(attribute_id);
        let units = create_html(tag, Some((attribute_name, &attribute)), &content);
        check_string_limit(units.len(), MAX_STRING_UNITS as usize)?;
        Ok(Value::from_string(vm.heap.strings.intern_utf16(&units)))
    })
}

const HTML_METHODS: &[MethodSpec] = &[
    MethodSpec::magic("big", html_wrapper, 1),
    MethodSpec::magic("blink", html_wrapper, 2),
    MethodSpec::magic("bold", html_wrapper, 3),
    MethodSpec::magic("fixed", html_wrapper, 4),
    MethodSpec::magic("italics", html_wrapper, 5),
    MethodSpec::magic("small", html_wrapper, 6),
    MethodSpec::magic("strike", html_wrapper, 7),
    MethodSpec::magic("sub", html_wrapper, 8),
    MethodSpec::magic("sup", html_wrapper, 9),
    MethodSpec::magic("anchor", html_wrapper, 10),
    MethodSpec::magic("fontcolor", html_wrapper, 11),
    MethodSpec::magic("fontsize", html_wrapper, 12),
    MethodSpec::magic("link", html_wrapper, 13),
];

uri_global!(g_escape, uri::escape_id, "escape");
uri_global!(g_unescape, uri::unescape_id, "unescape");

#[optimize(size)]
#[inline(never)]
pub(super) fn install(vm: &mut Vm, host: Host<'_>, proto: Value) {
    meta::install_methods(vm, host, proto, HTML_METHODS);
    let _ = global_fn(vm, "escape", g_escape);
    let _ = global_fn(vm, "unescape", g_unescape);
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::string::String;

    fn u(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn t(units: &[u16]) -> String {
        String::from_utf16_lossy(units)
    }

    #[test]
    fn html_tags_match_annex_b_magic_order() {
        let expected: [(&str, Option<&str>); 13] = [
            ("big", None),
            ("blink", None),
            ("b", None),
            ("tt", None),
            ("i", None),
            ("small", None),
            ("strike", None),
            ("sub", None),
            ("sup", None),
            ("a", Some("name")),
            ("font", Some("color")),
            ("font", Some("size")),
            ("a", Some("href")),
        ];
        for (index, entry) in expected.into_iter().enumerate() {
            assert_eq!(HTML_TAGS[index], entry);
        }
    }

    #[test]
    fn simple_wrappers_match_annex_b_tags() {
        let content = u("x");
        for &(tag, _) in &HTML_TAGS[..9] {
            let wrapped = create_html(tag, None, &content);
            assert_eq!(t(&wrapped), format!("<{0}>x</{0}>", tag));
        }
        assert_eq!(t(&create_html("b", None, &[])), "<b></b>");
    }

    #[test]
    fn attribute_wrappers_escape_only_double_quotes() {
        let content = u("x");
        assert_eq!(
            t(&create_html("a", Some(("name", &u("a\"b&c<d>"))), &content)),
            "<a name=\"a&quot;b&c<d>\">x</a>"
        );
        assert_eq!(
            t(&create_html("a", Some(("href", &u("u\"v"))), &content)),
            "<a href=\"u&quot;v\">x</a>"
        );
        assert_eq!(
            t(&create_html("font", Some(("color", &u("red"))), &content)),
            "<font color=\"red\">x</font>"
        );
        assert_eq!(
            t(&create_html("font", Some(("size", &u("7"))), &content)),
            "<font size=\"7\">x</font>"
        );
        let mut escaped = Vec::new();
        push_escaped_attribute(&mut escaped, &u("a\"b&<"));
        assert_eq!(escaped, u("a&quot;b&<"));
    }

    #[test]
    fn content_surrogates_and_quotes_roundtrip() {
        let content = [0xD800, b'"' as u16, 0xD83D, 0xDE00];
        let wrapped = create_html("a", Some(("name", &[b'x' as u16])), &content);
        let prefix = u("<a name=\"x\">");
        assert!(wrapped.starts_with(&prefix));
        assert!(wrapped.ends_with(&u("</a>")));
        assert_eq!(
            wrapped.len(),
            prefix.len() + content.len() + u("</a>").len()
        );
        let mut escaped = Vec::new();
        push_escaped_attribute(&mut escaped, &[b'"' as u16, 0xD800]);
        let mut expected = u("&quot;");
        expected.push(0xD800);
        assert_eq!(escaped, expected);
    }
}
