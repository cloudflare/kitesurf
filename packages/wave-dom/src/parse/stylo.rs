// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stylo inline style parsing used by the tree sink.

use html5ever::interface::QuirksMode;
use html5ever::local_name;
use servo_arc::Arc as ServoArc;
use style::context::QuirksMode as StyleQuirksMode;
use style::properties::parse_style_attribute as parse_style;
use style::stylesheets::CssRuleType as Rule;

use crate::element::NamespaceId;
use crate::{Document, NodeId};

use super::sink::ParsedAttrName;

pub(super) fn map_quirks_mode(mode: QuirksMode) -> StyleQuirksMode {
    match mode {
        QuirksMode::Quirks => StyleQuirksMode::Quirks,
        QuirksMode::LimitedQuirks => StyleQuirksMode::LimitedQuirks,
        QuirksMode::NoQuirks => StyleQuirksMode::NoQuirks,
    }
}
fn style_attr_needs_eager_parse(style: &str) -> bool {
    let bytes = style.as_bytes();
    if bytes.contains(&b'\\') {
        return true;
    }
    for (i, &b) in bytes.iter().enumerate() {
        let lo = b | 0x20;
        if lo == b'u'
            && bytes
                .get(i + 1..i + 3)
                .is_some_and(|rest| rest.eq_ignore_ascii_case(b"rl"))
        {
            return true;
        }
        if lo == b'i'
            && bytes
                .get(i + 1..i + 5)
                .is_some_and(|rest| rest.eq_ignore_ascii_case(b"mage"))
        {
            return true;
        }
    }
    false
}

pub(super) fn set_attr_with_style(
    doc: &mut Document,
    node: NodeId,
    name: ParsedAttrName,
    value: &str,
    fresh: bool,
) {
    let is_style = name.ns == NamespaceId::None && name.local == local_name!("style");
    if fresh {
        let slot = doc.push_fresh_attr(node, name.local, name.ns, name.prefix, value);
        if name.ns == NamespaceId::Custom {
            doc.attr_pool.set_custom_attr_ns(slot, name.m5_ns);
        }
    } else if name.ns == NamespaceId::Custom {
        doc.set_attr_with_custom_ns(
            node,
            name.local,
            name.ns,
            name.prefix,
            Some(&name.m5_ns),
            value,
        );
    } else {
        doc.set_attr(node, name.local, name.ns, name.prefix, value);
    }
    if is_style && style_attr_needs_eager_parse(value) {
        let url = &doc.url_extra_data;
        let quirks = doc.quirks_mode;
        let block = parse_style(value, url, None, quirks, Rule::Style);
        let locked = doc.shared_lock.wrap(block);
        if let Some(el) = doc.element_mut(node) {
            el.set_inline_style(Some(ServoArc::new(locked)));
        }
    }
}
