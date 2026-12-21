// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Debug dumps of layout state, and test-only layout probes.

use std::fmt::Write as _;

use wasm_bindgen::prelude::*;
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::fragment::{FragmentTree, LineBox, LineItem};
use wave_layout::query;

use crate::layout::geometry::{bounding_rect_for_node, bounding_rect_for_node_with_scroll};
use crate::DomHandle;

fn debug_write_pseudo_child(
    handle: &DomHandle,
    doc: &Document,
    child_id: NodeId,
    out: &mut String,
) {
    let Some(links) = doc.links(child_id) else {
        return;
    };
    if links.kind == NodeKind::Text {
        let text = doc.text(child_id).unwrap_or("");
        let _ = writeln!(
            out,
            "    child #{}: text={:?}",
            handle.external_node_id(child_id),
            text
        );
    } else {
        let _ = writeln!(
            out,
            "    child #{}: (non-text)",
            handle.external_node_id(child_id)
        );
    }
}

fn node_display(styles: &style::properties::ComputedValues) -> String {
    format!("{:?}", *styles.get_display())
}

fn debug_write_line_items(
    handle: &DomHandle,
    doc: &Document,
    tree: &FragmentTree,
    line: &LineBox,
    out: &mut String,
) {
    for item in tree.line_items(line) {
        match item {
            LineItem::TextRun {
                node_id,
                x,
                y,
                width,
                source_start,
                source_end,
                ..
            } => {
                let ext = node_id.map(|id| handle.external_node_id(id)).unwrap_or(0);
                let text = node_id.and_then(|id| doc.text(id)).unwrap_or("");
                let _ = writeln!(
                    out,
                    "    text node #{}: x={:.2}, y={:.2}, width={:.2}, range={}..{}, text={:?}",
                    ext, x, y, width, source_start, source_end, text,
                );
            }
            LineItem::InlineBoxDecoration { node_id, rect, .. } => {
                let ext = node_id.map(|id| handle.external_node_id(id)).unwrap_or(0);
                let _ = writeln!(
                    out,
                    "    inline-box node #{}: ({:.2}, {:.2}) {:.2}x{:.2}",
                    ext, rect.x, rect.y, rect.width, rect.height,
                );
            }
            LineItem::AtomicBox { fragment_id, x, y } => {
                let ext = tree
                    .get(*fragment_id)
                    .and_then(|fragment| fragment.node_id)
                    .map(|id| handle.external_node_id(id))
                    .unwrap_or(0);
                let _ = writeln!(
                    out,
                    "    atomic fragment #{} node #{}: x={:.2}, y={:.2}",
                    fragment_id.index(),
                    ext,
                    x,
                    y,
                );
            }
        }
    }
}

#[cfg(test)]
fn collect_atomic_children(
    handle: &DomHandle,
    tree: &FragmentTree,
    fragment: &wave_layout::fragment::Fragment,
    out: &mut Vec<u32>,
) {
    for line in tree.lines_for(fragment) {
        for item in tree.line_items(line) {
            let LineItem::AtomicBox { fragment_id, .. } = item else {
                continue;
            };
            let Some(child_node) = tree.get(*fragment_id).and_then(|f| f.node_id) else {
                continue;
            };
            let ext = handle.external_node_id(child_node);
            if !out.contains(&ext) {
                out.push(ext);
            }
        }
    }
}

#[wasm_bindgen]
impl DomHandle {
    #[wasm_bindgen(js_name = "debugDumpNodeChildren")]
    pub fn debug_dump_node_children(&self, node_id: u32) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return format!("no node #{}", node_id);
        };
        let doc = self.doc.borrow();
        let Some(links) = doc.links(internal_id) else {
            return format!("no node #{}", node_id);
        };
        let _ = links;
        let mut out = String::new();
        let _ = writeln!(out, "node #{} children:", node_id);
        let _ = writeln!(
            out,
            "  before: {:?}",
            doc.pe_by_index(internal_id, 1)
                .map(|id| self.external_node_id(id))
        );
        let _ = writeln!(
            out,
            "  after: {:?}",
            doc.pe_by_index(internal_id, 0)
                .map(|id| self.external_node_id(id))
        );
        let children: Vec<u32> = doc
            .children(internal_id)
            .iter()
            .map(|id| self.external_node_id(*id))
            .collect();
        let _ = writeln!(out, "  children: {:?}", children);
        let fragments: Vec<u32> = doc
            .layout
            .fragments()
            .fragments_for_node(internal_id)
            .iter()
            .map(|id| id.index())
            .collect();
        let _ = writeln!(out, "  fragments: {:?}", fragments);
        out
    }

    #[wasm_bindgen(js_name = "debugDumpNodeLayout")]
    pub fn debug_dump_node_layout(&self, node_id: u32) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return format!("no node #{}", node_id);
        };
        let doc = self.doc.borrow();
        let Some(_) = doc.links(internal_id) else {
            return format!("no node #{}", node_id);
        };
        let tree = doc.layout.fragments();
        let Some(frag_id) = tree.fragments_for_node(internal_id).first().copied() else {
            return format!("node #{}: no layout fragments", node_id);
        };
        let Some(fragment) = tree.get(frag_id) else {
            return format!("node #{}: no layout fragments", node_id);
        };
        let mut out = String::new();
        let rect = fragment.border_rect;
        let origin = query::doc_position(tree, frag_id).unwrap_or_default();
        let parent = fragment
            .parent
            .and_then(|id| tree.get(id))
            .and_then(|parent| parent.node_id)
            .map(|id| self.external_node_id(id));
        let _ = writeln!(
            out,
            "node #{}: location=({:.1},{:.1}), size={:.1}x{:.1}, absolute=({:.1},{:.1}), layout_parent={:?}",
            node_id, rect.x, rect.y, rect.width, rect.height, origin.x, origin.y, parent,
        );
        let border = fragment.border(tree);
        let padding = fragment.padding(tree);
        let _ = writeln!(
            out,
            "  border=({:.1},{:.1},{:.1},{:.1}) padding=({:.1},{:.1},{:.1},{:.1})",
            border.left,
            border.right,
            border.top,
            border.bottom,
            padding.left,
            padding.right,
            padding.top,
            padding.bottom,
        );
        if let Some(element) = doc.element(internal_id) {
            let _ = writeln!(out, "  tag=<{}>", element.local_name);
        }
        if let Some(styles) = doc.primary_styles(internal_id) {
            let position = *styles.get_box().get_position();
            let _ = writeln!(out, "  position={:?}", position);
        }
        out
    }

    #[wasm_bindgen(js_name = "debugDumpPseudoElements")]
    pub fn debug_dump_pseudo_elements(&self, node_id: u32) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return format!("no node #{}", node_id);
        };
        let doc = self.doc.borrow();
        let Some(_) = doc.links(internal_id) else {
            return format!("no node #{}", node_id);
        };
        let tree = doc.layout.fragments();
        let rect = tree
            .fragments_for_node(internal_id)
            .first()
            .and_then(|&id| tree.get(id))
            .map_or((0.0, 0.0, 0.0, 0.0), |fragment| {
                (
                    fragment.border_rect.x,
                    fragment.border_rect.y,
                    fragment.border_rect.width,
                    fragment.border_rect.height,
                )
            });
        let mut out = String::new();
        let _ = writeln!(
            out,
            "node #{} @ ({:.1}, {:.1}) {:.1}x{:.1} pseudo-elements:",
            node_id, rect.0, rect.1, rect.2, rect.3,
        );
        for (label, pe_id) in [
            ("::before", doc.pe_by_index(internal_id, 1)),
            ("::after", doc.pe_by_index(internal_id, 0)),
        ] {
            let Some(id) = pe_id else {
                let _ = writeln!(out, "  {}: none", label);
                continue;
            };
            let external_id = self.external_node_id(id);
            let _ = writeln!(out, "  {}: pe-node-id={}", label, external_id);
            if doc.links(id).is_none() {
                continue;
            }
            if let Some(&frag_id) = tree.fragments_for_node(id).first() {
                if let Some(fragment) = tree.get(frag_id) {
                    let r = fragment.border_rect;
                    let _ = writeln!(
                        out,
                        "    pe layout: ({:.1}, {:.1}) {:.1}x{:.1}",
                        r.x, r.y, r.width, r.height,
                    );
                }
            }
            let children: Vec<u32> = doc
                .children(id)
                .iter()
                .map(|child| self.external_node_id(*child))
                .collect();
            let _ = writeln!(out, "    children: {:?}", children);
            if let Some(styles) = doc.primary_styles(id) {
                let font = styles.get_font();
                let _ = writeln!(out, "    font-size={:?}", font.font_size.used_size.0.px());
                let _ = writeln!(out, "    display={}", node_display(&styles));
                let counters = styles.get_counters();
                let _ = writeln!(out, "    content={:?}", counters.content);
            } else {
                let _ = writeln!(out, "    no primary_styles");
            }
            for child_id in doc.children(id) {
                debug_write_pseudo_child(self, &doc.dom, child_id, &mut out);
            }
        }
        out
    }

    #[wasm_bindgen(js_name = "debugDumpBorderColors")]
    pub fn debug_dump_border_colors(&self, node_id: u32) -> String {
        let Some(internal_id) = self.resolve_node_id(node_id) else {
            return format!("no node #{}", node_id);
        };
        let doc = self.doc.borrow();
        let Some(_) = doc.links(internal_id) else {
            return format!("no node #{}", node_id);
        };
        let Some(primary) = doc.primary_styles(internal_id) else {
            return format!("node #{} has no primary_styles", node_id);
        };
        let current_color = *primary.get_color();
        let border = primary.get_border();
        let top = border.border_top_color.resolve_to_absolute(&current_color);
        let right = border
            .border_right_color
            .resolve_to_absolute(&current_color);
        let bottom = border
            .border_bottom_color
            .resolve_to_absolute(&current_color);
        let left = border.border_left_color.resolve_to_absolute(&current_color);
        let mut out = String::new();
        let _ = writeln!(out, "node #{} border colors:", node_id);
        let _ = writeln!(out, "  top    = {:?}", top);
        let _ = writeln!(out, "  right  = {:?}", right);
        let _ = writeln!(out, "  bottom = {:?}", bottom);
        let _ = writeln!(out, "  left   = {:?}", left);
        let _ = writeln!(out, "  border-top-style    = {:?}", border.border_top_style);
        let _ = writeln!(
            out,
            "  border-right-style  = {:?}",
            border.border_right_style
        );
        let _ = writeln!(
            out,
            "  border-bottom-style = {:?}",
            border.border_bottom_style
        );
        let _ = writeln!(
            out,
            "  border-left-style   = {:?}",
            border.border_left_style
        );
        out
    }

    #[wasm_bindgen(js_name = "debugDumpLineOffsets")]
    pub fn debug_dump_line_offsets(&self) -> String {
        self.ensure_layout();
        let doc = self.doc.borrow();
        let tree = doc.layout.fragments();
        let mut out = String::new();
        for (nid, _) in doc.iter_nodes() {
            let tag = doc
                .element(nid)
                .map_or_else(String::new, |element| element.local_name.to_string());
            for &frag_id in tree.fragments_for_node(nid) {
                let Some(fragment) = tree.get(frag_id) else {
                    continue;
                };
                for (idx, line) in tree.lines_for(fragment).iter().enumerate() {
                    let rect = line.rect;
                    let _ = writeln!(
                        out,
                        "node #{} <{}> line#{}: x={:.2}, y={:.2}, width={:.2}, height={:.2}, baseline={:.2}, ascent={:.2}, descent={:.2}",
                        self.external_node_id(nid),
                        tag,
                        idx,
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        line.baseline,
                        line.ascent,
                        line.descent,
                    );
                }
            }
        }
        out
    }

    #[cfg(test)]
    pub fn debug_dump_background_images(&self) -> String {
        let doc = self.doc.borrow();
        let mut out = String::new();
        for (id, _) in doc.iter_nodes() {
            let Some(styles) = doc.primary_styles(id) else {
                continue;
            };
            let mut states = Vec::new();
            for image in &styles.get_background().background_image.0 {
                let state = match image {
                    style::values::computed::Image::None => continue,
                    style::values::computed::Image::Url(url) => {
                        let url_str = url.url().map(|u| u.as_str().to_string());
                        match url_str {
                            Some(url)
                                if doc.bg_images.contains_key(&url)
                                    || doc.image_cache_has(&url) =>
                            {
                                "Some"
                            }
                            _ => "None",
                        }
                    }
                    _ => "Some",
                };
                states.push(state);
            }
            if states.is_empty() {
                continue;
            }
            let _ = writeln!(
                out,
                "node {} bg_images: [{}]",
                self.external_node_id(id),
                states.join(", ")
            );
        }
        out
    }

    #[wasm_bindgen(js_name = "debugDumpInlineLayouts")]
    pub fn debug_dump_inline_layouts(&self) -> String {
        self.ensure_layout();
        let doc = self.doc.borrow();
        let tree = doc.layout.fragments();
        let mut out = String::new();
        for (nid, _) in doc.iter_nodes() {
            let tag = doc
                .element(nid)
                .map_or_else(String::new, |element| element.local_name.to_string());
            for &frag_id in tree.fragments_for_node(nid) {
                let Some(fragment) = tree.get(frag_id) else {
                    continue;
                };
                let lines = tree.lines_for(fragment);
                if lines.is_empty() {
                    continue;
                }
                let rect = fragment.border_rect;
                let display = doc
                    .primary_styles(nid)
                    .map_or_else(|| "?".to_string(), |styles| node_display(&styles));
                let text_align = doc.primary_styles(nid).map_or_else(
                    || "?".to_string(),
                    |styles| format!("{:?}", *styles.get_text_align()),
                );
                let text = doc.text_content(nid);
                let _ = writeln!(
                    out,
                    "node #{} <{}> @ ({:.1}, {:.1}) {:.1}x{:.1}: display={}, text-align={}, {} line(s), text={:?}",
                    self.external_node_id(nid),
                    tag,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    display,
                    text_align,
                    lines.len(),
                    text,
                );
                for (line_idx, line) in lines.iter().enumerate() {
                    let lr = line.rect;
                    let _ = writeln!(
                        out,
                        "  line#{}: x={:.2}, y={:.2}, width={:.2}, height={:.2}, baseline={:.2}",
                        line_idx, lr.x, lr.y, lr.width, lr.height, line.baseline,
                    );
                    debug_write_line_items(self, &doc.dom, tree, line, &mut out);
                }
            }
        }
        let boxes = doc.layout.boxes();
        for index in 0..boxes.len() as u32 {
            let Some(id) = wave_layout::BoxId::from_index(index) else {
                continue;
            };
            let Some(node) = boxes.get(id) else {
                continue;
            };
            if let Some(text) = boxes.synthetic_text_of(node) {
                let _ = writeln!(out, "synthetic text: {:?}", text);
            }
        }
        out
    }
}

#[cfg(test)]
impl DomHandle {
    /// getBoundingClientRect's rect as `(x, y, width, height)`, with no
    /// catch_unwind, so a panic in the geometry fails the test.
    pub fn test_bounding_rect(&self, node_id: u32) -> (f32, f32, f32, f32) {
        self.ensure_layout();
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return (0.0, 0.0, 0.0, 0.0);
        };
        let doc = self.doc.borrow();
        let rect = bounding_rect_for_node(&doc, node_id);
        (rect.x, rect.y, rect.width, rect.height)
    }

    /// The containing block that claimed an out-of-flow box, or `None`
    /// for an in-flow box.
    pub fn test_containing_block(&self, node_id: u32) -> Option<u32> {
        use style::properties::generated::longhands::position::computed_value::T as Position;
        let node_id = self.resolve_node_id(node_id)?;
        let doc = self.doc.try_borrow().ok()?;
        let position = doc
            .primary_styles(node_id)
            .map_or(Position::Static, |styles| *styles.get_box().get_position());
        if !matches!(position, Position::Absolute | Position::Fixed) {
            return None;
        }
        let tree = doc.layout.fragments();
        let frag_id = tree.fragments_for_node(node_id).first().copied()?;
        let parent = tree.get(frag_id)?.parent?;
        let parent_node = tree.get(parent)?.node_id?;
        Some(self.external_node_id(parent_node))
    }

    /// Every `(out-of-flow box, containing block)` claim, sorted.
    pub fn test_oof_containing_blocks(&self) -> Vec<(u32, u32)> {
        use style::properties::generated::longhands::position::computed_value::T as Position;
        let Ok(doc) = self.doc.try_borrow() else {
            return Vec::new();
        };
        let tree = doc.layout.fragments();
        let mut claims: Vec<(u32, u32)> = doc
            .iter_nodes()
            .filter_map(|(node_id, _)| {
                let position = doc
                    .primary_styles(node_id)
                    .map_or(Position::Static, |styles| *styles.get_box().get_position());
                if !matches!(position, Position::Absolute | Position::Fixed) {
                    return None;
                }
                let frag_id = tree.fragments_for_node(node_id).first().copied()?;
                let parent = tree.get(frag_id)?.parent?;
                let parent_node = tree.get(parent)?.node_id?;
                Some((
                    self.external_node_id(node_id),
                    self.external_node_id(parent_node),
                ))
            })
            .collect();
        claims.sort_unstable();
        claims
    }

    /// A node's resolved layout children.
    pub fn test_layout_children(&self, node_id: u32) -> Vec<u32> {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return Vec::new();
        };
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return Vec::new(),
        };
        let tree = doc.layout.fragments();
        let Some(frag_id) = tree.fragments_for_node(node_id).first().copied() else {
            return Vec::new();
        };
        let mut children = Vec::new();
        for child in tree.children(frag_id) {
            if let Some(child_node) = tree.get(child).and_then(|f| f.node_id) {
                let ext = self.external_node_id(child_node);
                if !children.contains(&ext) {
                    children.push(ext);
                }
            }
        }
        if let Some(fragment) = tree.get(frag_id) {
            collect_atomic_children(self, tree, fragment, &mut children);
        }
        children
    }

    pub fn test_placed_floats(&self, node_id: u32) -> bool {
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return false;
        };
        let Ok(doc) = self.doc.try_borrow() else {
            return false;
        };
        let tree = doc.layout.fragments();
        let Some(frag_id) = tree.fragments_for_node(node_id).first().copied() else {
            return false;
        };
        let mut stack: Vec<_> = tree.children(frag_id).collect();
        while let Some(id) = stack.pop() {
            let Some(fragment) = tree.get(id) else {
                continue;
            };
            if fragment.is_float() {
                return true;
            }
            stack.extend(tree.children(id));
        }
        false
    }

    pub fn test_rehomed_paint_children(&self, _node_id: u32) -> Vec<u32> {
        Vec::new()
    }

    pub fn test_rehomed_reach(&self, _node_id: u32) -> Option<(f32, f32, f32, f32)> {
        None
    }

    pub fn test_get_inline_aware_rect(&self, node_id: u32) -> (f32, f32, f32, f32) {
        self.ensure_layout();
        let Some(node_id) = self.resolve_node_id(node_id) else {
            return (0.0, 0.0, 0.0, 0.0);
        };
        let doc = match self.doc.try_borrow() {
            Ok(doc) => doc,
            Err(_) => return (0.0, 0.0, 0.0, 0.0),
        };
        let tree = doc.layout.fragments();
        let mut scroll = query::ScrollState::default();
        if let Some(root) = tree.root() {
            scroll.set(root, doc.layout.scroll().get(root));
        }
        let rect = bounding_rect_for_node_with_scroll(&doc, node_id, &scroll);
        let round = |value: f32| (value * 1000.0).round() / 1000.0;
        (
            round(rect.x),
            round(rect.y),
            round(rect.width),
            round(rect.height),
        )
    }
}
