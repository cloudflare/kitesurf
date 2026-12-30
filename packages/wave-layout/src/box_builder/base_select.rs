// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A closed `<select>` with `appearance: base-select`. It is an ordinary container with two
//! children: the label of the selected option, or the page's own button, and the picker icon.

use markup5ever::local_name;
use style::selector_parser::PseudoElement;
use wave_dom::element::{ElementData, FormControlState};
use wave_dom::flat_tree::light_children;
use wave_dom::{Document, NodeId};
use wave_text::bidi_segment::WhiteSpaceMode;

use super::{listbox_rows, Builder};
use crate::box_tree::{BoxKind, BoxNode, BoxTree, StyleId};
use crate::fc::inline::text_field_box;
use crate::fc::DISCLOSURE_MARKER_EM;
use crate::style_extract::{layout_length, BoxStyle, DisplayMode, LengthPctAuto, ListStyleType};
use crate::BoxId;

const MIN_SIZE: f32 = 24.0;
const ICON: &str = "\u{25BE}";

pub(super) fn is_base_select(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    if *doc.tag_name(el) != local_name!("select") || !el.ns().is_html() {
        return false;
    }
    let Some(style) = doc.style_id(node) else {
        return false;
    };
    let is_base = {
        let styles = doc.styles();
        crate::sand_style::box_inputs::is_base_select_appearance(&styles.pool, style)
    };
    is_base && listbox_rows(doc, node, el).is_none()
}

/// The button that a page puts first in a select shows in place of the label.
fn own_button(doc: &Document, select: NodeId) -> Option<NodeId> {
    let first = light_children(doc, select).find(|&child| doc.element(child).is_some())?;
    let el = doc.element(first)?;
    (el.ns().is_html() && *doc.tag_name(el) == local_name!("button")).then_some(first)
}

fn selected_label(doc: &Document, select: NodeId) -> String {
    let default;
    let state = match doc.form_control_state(select) {
        Some(state) => Some(state),
        None => {
            default = doc.default_form_control_state(select);
            default.as_ref()
        }
    };
    match state {
        Some(FormControlState::Select { label, .. }) => label.clone(),
        _ => String::new(),
    }
}

/// Whether the boxes of a base select show another label than its selected option has now.
pub(super) fn has_old_label(tree: &BoxTree, doc: &Document, id: BoxId, select: NodeId) -> bool {
    if own_button(doc, select).is_some() {
        return false;
    }
    let mut children = tree.children(id);
    let label = children.find(|&child| {
        let is_anonymous = tree.get(child).is_some_and(|node| node.node_id.is_none());
        is_anonymous && tree.pseudo_box(child).is_none()
    });
    let Some(label) = label else {
        return false;
    };
    let text = tree.children(label).next();
    let shown = match text.and_then(|id| Some((id, tree.get(id)?))) {
        Some((id, node)) => match tree.synthetic_text_of(id, node) {
            Some(text) => text,
            None => return false,
        },
        None => "",
    };
    shown != selected_label(doc, select)
}

impl Builder<'_> {
    /// The smallest size of the control holds together with its automatic minimum as a flex item.
    #[inline(never)]
    pub(super) fn base_select_style(&mut self, base: StyleId) -> StyleId {
        let computed = self.tree.style_by_id(base);
        let floors = [
            computed.min_width().is_auto(),
            computed.min_height().is_auto(),
        ];
        if floors == [false, false] {
            return base;
        }
        let mut style = computed.clone();
        if floors[0] {
            style.rare_mut().min_width = LengthPctAuto::Px(layout_length(MIN_SIZE));
        }
        if floors[1] {
            let line = style
                .line_height
                .unwrap_or_else(|| text_field_box(self.fonts, &style).3);
            style.rare_mut().min_height = LengthPctAuto::Px(layout_length(line.max(MIN_SIZE)));
        }
        style.set_keeps_auto_min(floors);
        self.tree.push_style(style)
    }

    /// Push the boxes inside a base select. False for any other element.
    #[inline(never)]
    pub(super) fn push_base_select(&mut self, node: NodeId, style: StyleId, kind: BoxKind) -> bool {
        let doc = self.doc;
        let is_base = doc
            .element(node)
            .is_some_and(|el| is_base_select(doc, node, el));
        if !is_base {
            return false;
        }
        if let Some(button) = own_button(doc, node) {
            self.build_node(button, style, kind);
        } else {
            self.push_select_label(selected_label(doc, node), style);
        }
        self.push_picker_icon(node);
        true
    }

    /// The label has a box even without text, so that the gap in front of the icon stays.
    fn push_select_label(&mut self, label: String, style: StyleId) {
        let parent = self.tree.style_by_id(style);
        let block_style = BoxStyle::inherited_for_anonymous(parent, DisplayMode::Block);
        let block_style = self.tree.push_style(block_style);
        let block = BoxNode::new(BoxKind::Block, None, block_style);
        let block = self.tree.alloc_box(block);
        if !label.is_empty() {
            let text_style = self.text_style_for(block_style);
            let text = self.tree.alloc_synthetic_text(label, text_style);
            self.tree.append_child(block, text);
        }
        self.child_stack.push(block);
    }

    fn push_picker_icon(&mut self, node: NodeId) {
        let Some(probed) = self
            .doc
            .pseudo_id(node, sand::selectors::PseudoElement::PickerIcon)
        else {
            return;
        };
        let mut icon = {
            let styles = self.doc.styles();
            crate::sand_style::box_style(&styles.pool, probed.style, self.fonts)
        };
        if icon.display == DisplayMode::None || icon.content_none() {
            return;
        }
        let own_text = icon.content_text().map(str::to_owned);
        if own_text.is_none() {
            let is_vertical = icon.writing_mode.is_vertical();
            let advance = LengthPctAuto::Px(layout_length(icon.font_size * DISCLOSURE_MARKER_EM));
            let size = if is_vertical {
                &mut icon.height
            } else {
                &mut icon.width
            };
            if size.is_auto() {
                *size = advance;
            }
            icon.white_space = WhiteSpaceMode::Pre;
            icon.rare_mut().list_style_type = ListStyleType::DisclosureOpen;
        } else {
            icon.rare_mut().list_style_type = ListStyleType::None;
        }
        let text = own_text.unwrap_or_else(|| ICON.to_owned());
        let icon_style = self.tree.push_style(icon);
        let text_style = self.text_style_for(icon_style);
        let text = self.tree.alloc_synthetic_text(text, text_style);
        let icon = BoxNode::new(BoxKind::Block, None, icon_style);
        let icon = self.tree.alloc_box(icon);
        for id in [text, icon] {
            self.tree
                .set_pseudo_source(id, node, PseudoElement::PickerIcon);
        }
        self.tree.append_child(icon, text);
        self.child_stack.push(icon);
    }
}
