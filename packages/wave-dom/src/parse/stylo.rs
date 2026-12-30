// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Inline style attributes used by the tree sink. Sand reads their text on demand, and one
//! with a `url()` or escape is read at once so its base URL is the one in effect now.

use html5ever::interface::QuirksMode;
use html5ever::local_name;
use style::context::QuirksMode as StyleQuirksMode;

use crate::element::NamespaceId;
use crate::sand_inline::needs_eager_parse;
use crate::{Document, NodeId};

use super::sink::ParsedAttrName;

pub(super) fn map_quirks_mode(mode: QuirksMode) -> StyleQuirksMode {
    match mode {
        QuirksMode::Quirks => StyleQuirksMode::Quirks,
        QuirksMode::LimitedQuirks => StyleQuirksMode::LimitedQuirks,
        QuirksMode::NoQuirks => StyleQuirksMode::NoQuirks,
    }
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
    if is_style && needs_eager_parse(value) {
        doc.flush_pending_inline_style(node);
    }
}
