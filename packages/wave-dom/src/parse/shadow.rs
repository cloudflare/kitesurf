// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Declarative shadow root attachment for parsed templates.

use html5ever::interface::Attribute;
use html5ever::{LocalName, local_name};

use crate::element::{ShadowRootMode, ShadowRootOptions};
use crate::{Document, NodeId, NodeKind};

pub(super) fn declarative_shadow_mode_from_attrs(attrs: &[Attribute]) -> Option<ShadowRootMode> {
    let attr = attrs
        .iter()
        .find(|attr| attr.name.local == local_name!("shadowrootmode"))?;
    shadow_mode_from_value(attr.value.as_ref())
}

fn shadow_mode_from_value(value: &str) -> Option<ShadowRootMode> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("open") {
        Some(ShadowRootMode::Open)
    } else if value.eq_ignore_ascii_case("closed") {
        Some(ShadowRootMode::Closed)
    } else {
        None
    }
}

fn declarative_shadow_mode_for_element(doc: &Document, node: NodeId) -> Option<ShadowRootMode> {
    let value = doc.attr(node, &local_name!("shadowrootmode"))?;
    shadow_mode_from_value(value)
}

pub(super) fn declared_shadow_options(has_attr: impl Fn(&LocalName) -> bool) -> ShadowRootOptions {
    ShadowRootOptions {
        delegates_focus: has_attr(&local_name!("shadowrootdelegatesfocus")),
        serializable: has_attr(&local_name!("shadowrootserializable")),
        clonable: has_attr(&local_name!("shadowrootclonable")),
    }
}

pub(super) fn try_attach_declarative_shadow(
    doc: &mut Document,
    node: NodeId,
    parent: NodeId,
) -> bool {
    let Some(mode) = declarative_shadow_mode_for_element(doc, node) else {
        return false;
    };
    let options = declared_shadow_options(|name| doc.attr(node, name).is_some());
    let Some(shadow) = doc.attach_shadow(parent, mode) else {
        return false;
    };
    doc.set_shadow_root_options(shadow, options);
    if let Some(contents) = doc.element(node).and_then(|el| el.template_contents()) {
        while let Some(child) = doc.links(contents).and_then(|links| links.first_child()) {
            doc.append_child(shadow, child);
        }
        doc.set_template_contents(node, None);
        doc.remove_node(contents);
    }
    doc.remove_node(node);
    true
}

pub(super) fn attach_pending_declarative_shadows(doc: &mut Document) {
    let mut stack = vec![doc.root()];
    let mut templates = Vec::new();
    while let Some(id) = stack.pop() {
        let Some(links) = doc.links(id).cloned() else {
            continue;
        };
        if links.kind == NodeKind::Element
            && doc
                .element(id)
                .is_some_and(|el| el.ns().is_html() && *doc.tag_name(el) == local_name!("template"))
        {
            templates.push(id);
        }
        let mut child = links.first_child();
        while let Some(child_id) = child {
            child = doc.links(child_id).and_then(|links| links.next_sibling);
            stack.push(child_id);
        }
    }
    for template in templates {
        let Some(links) = doc.links(template).cloned() else {
            continue;
        };
        let Some(parent) = links.parent else {
            continue;
        };
        let Some(mode) = declarative_shadow_mode_for_element(doc, template) else {
            continue;
        };
        let options = declared_shadow_options(|name| doc.attr(template, name).is_some());
        let Some(shadow) = doc.attach_shadow(parent, mode) else {
            continue;
        };
        doc.set_shadow_root_options(shadow, options);
        if let Some(contents) = doc.element(template).and_then(|el| el.template_contents()) {
            while let Some(child) = doc.links(contents).and_then(|links| links.first_child()) {
                doc.append_child(shadow, child);
            }
            doc.set_template_contents(template, None);
            doc.remove_node(contents);
        }
        doc.remove_node(template);
    }
}
