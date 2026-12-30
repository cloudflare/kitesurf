// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Copying a cell subtree with the writing mode of its table, and grouping its inline children.

use crate::box_tree::{BoxKind, BoxNode, BoxTree};
use crate::geometry::WritingMode;
use crate::style_extract::{BoxStyle, DisplayMode, PositionKind};
use crate::BoxId;

pub(super) fn cell_needs_inline_grouping(boxes: &BoxTree, cell_id: BoxId) -> bool {
    let (mut has_block, mut has_inline) = (false, false);
    for child in boxes.children(cell_id) {
        let Some(cnode) = boxes.get(child) else {
            continue;
        };
        let cstyle = boxes.style_by_id(cnode.style_id);
        if matches!(
            cstyle.position,
            PositionKind::Absolute | PositionKind::Fixed
        ) {
            continue;
        }
        if crate::box_tree::is_inline_level_box(cnode.kind, cstyle.display) {
            has_inline = true;
        } else {
            has_block = true;
        }
    }
    has_block && has_inline
}

/// Depth limit for copying a cell subtree; deeper boxes are not copied.
pub(super) const MAX_COPY_DEPTH: usize = 512;

pub(super) fn copy_cell_subtree(
    src: &BoxTree,
    id: BoxId,
    dst: &mut BoxTree,
    table_mode: WritingMode,
    orig_mode: WritingMode,
    map: &mut Vec<(BoxId, BoxId)>,
    normalize: bool,
    depth: usize,
) -> Option<BoxId> {
    if crate::fc::stack_is_low() || depth >= MAX_COPY_DEPTH {
        return None;
    }
    let Some(node) = src.get(id) else {
        return None;
    };
    let mut style = src.style_by_id(node.style_id).clone();
    if style.writing_mode == orig_mode {
        style.writing_mode = table_mode;
    }
    let style_id = dst.push_style(style);
    let meta = *src.meta_of(id, node);
    let mut extra = dst.push_meta(meta);
    let mut new_node = BoxNode::new(node.kind, node.node_id, style_id);
    new_node.flags = node.flags;
    if let Some(slice) = src.text_slice(id, node) {
        extra = dst.push_text_slice(slice);
    }
    let new_id = dst.alloc_box_with_extra(new_node, extra);
    map.push((id, new_id));
    let children: Vec<BoxId> = src.children(id).collect();
    if !normalize {
        let mut added = Vec::new();
        for child in children {
            let new_child = copy_cell_subtree(
                src,
                child,
                dst,
                table_mode,
                orig_mode,
                map,
                false,
                depth + 1,
            );
            if let Some(new_child) = new_child {
                added.push(new_child);
            }
        }
        dst.append_children(new_id, added);
        return Some(new_id);
    }
    let mut copied: Vec<(BoxId, BoxId)> = Vec::with_capacity(children.len());
    for child in children {
        let new_child = copy_cell_subtree(
            src,
            child,
            dst,
            table_mode,
            orig_mode,
            map,
            false,
            depth + 1,
        );
        if let Some(new_child) = new_child {
            copied.push((child, new_child));
        }
    }
    let is_inline = |child: BoxId| {
        let Some(cnode) = src.get(child) else {
            return false;
        };
        let cstyle = src.style_by_id(cnode.style_id);
        if matches!(
            cstyle.position,
            PositionKind::Absolute | PositionKind::Fixed
        ) {
            return false;
        }
        crate::box_tree::is_inline_level_box(cnode.kind, cstyle.display)
    };
    let has_block = copied.iter().any(|(child, _)| {
        src.get(*child).is_some_and(|cnode| {
            let cstyle = src.style_by_id(cnode.style_id);
            !matches!(
                cstyle.position,
                PositionKind::Absolute | PositionKind::Fixed
            ) && !is_inline(*child)
        })
    });
    let has_inline = copied.iter().any(|(child, _)| is_inline(*child));
    if !(has_block && has_inline) {
        dst.append_children(new_id, copied.into_iter().map(|(_, child)| child));
        return Some(new_id);
    }
    let mut added = Vec::with_capacity(copied.len());
    let mut index = 0usize;
    while index < copied.len() {
        let (src_child, new_child) = copied[index];
        if !is_inline(src_child) {
            added.push(new_child);
            index += 1;
            continue;
        }
        let block_style =
            BoxStyle::inherited_for_anonymous(dst.style_by_id(style_id), DisplayMode::Block);
        let block_style_id = dst.push_style(block_style);
        let block_node = BoxNode::new(BoxKind::AnonymousBlock, None, block_style_id);
        let wrapper = dst.alloc_box(block_node);
        let start = index;
        while index < copied.len() && is_inline(copied[index].0) {
            index += 1;
        }
        dst.append_children(
            wrapper,
            copied[start..index].iter().map(|&(_, child)| child),
        );
        added.push(wrapper);
    }
    dst.append_children(new_id, added);
    Some(new_id)
}
