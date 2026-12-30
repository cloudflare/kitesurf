//! Anonymous box allocation and child normalization.

use super::Builder;
use crate::box_tree::{is_inline_level_box, BoxKind, BoxNode, StyleId};
use crate::style_extract::{BoxStyle, DisplayMode, FloatSide, PositionKind};
use crate::BoxId;

impl Builder<'_> {
    #[inline(never)]
    pub(super) fn normalize_children(&mut self, kind: BoxKind, mark: usize, style: StyleId) {
        if self.child_stack.len() == mark || self.children_need_no_fixup(kind, mark, style) {
            return;
        }
        let children: Vec<BoxId> = self.child_stack[mark..].to_vec();
        let out = self.normalize_vec(kind, children, style);
        self.child_stack.truncate(mark);
        self.child_stack.extend(out);
    }

    /// Whether `normalize_vec` would leave the children from `mark` as they are. It reads the
    /// child kinds and styles without copying the list, which is the common case.
    fn children_need_no_fixup(&self, kind: BoxKind, mark: usize, style: StyleId) -> bool {
        if matches!(
            kind,
            BoxKind::Table | BoxKind::TableRow | BoxKind::TableColumn | BoxKind::TableColumnGroup
        ) || kind.is_table_section()
        {
            return false;
        }
        let ruby = self.is_ruby_container(style);
        if (matches!(kind, BoxKind::Inline | BoxKind::Block) && ruby)
            || (self.saw_ruby_text && !ruby)
        {
            return false;
        }
        let children = &self.child_stack[mark..];
        if children.iter().any(|&id| self.is_orphan_table_internal(id)) {
            return false;
        }
        if kind.wraps_mixed_children() {
            let mut has_block = self.tree.style_by_id(style).is_multicol();
            let mut has_inline = false;
            for &id in children {
                let Some(node) = self.tree.get(id) else {
                    has_block = true;
                    continue;
                };
                let child = self.tree.style_by_id(node.style_id);
                if matches!(child.position, PositionKind::Absolute | PositionKind::Fixed) {
                    continue;
                }
                if child.float != FloatSide::None || !is_inline_level_box(node.kind, child.display)
                {
                    has_block = true;
                } else {
                    has_inline = true;
                }
            }
            if has_block && has_inline {
                return false;
            }
        }
        if matches!(kind, BoxKind::Flex | BoxKind::Grid) {
            let mut prev_text = false;
            for &id in children {
                let is_text = self.box_kind(id) == Some(BoxKind::Text);
                if is_text && prev_text {
                    return false;
                }
                prev_text = is_text;
            }
        }
        true
    }

    fn normalize_vec(&mut self, kind: BoxKind, children: Vec<BoxId>, style: StyleId) -> Vec<BoxId> {
        if children.is_empty() {
            return children;
        }
        let mut out = match kind {
            kind if kind == BoxKind::Table || kind.is_table_section() => {
                self.fixup_table_children(children, style, kind)
            }
            BoxKind::TableRow => self.fixup_row_children(children, style),
            BoxKind::TableColumn => Vec::new(),
            BoxKind::TableColumnGroup => children
                .into_iter()
                .filter(|&id| self.box_kind(id) == Some(BoxKind::TableColumn))
                .collect(),
            BoxKind::Inline | BoxKind::Block if self.is_ruby_container(style) => {
                self.normalize_ruby_children(children, style, kind)
            }
            _ => self.wrap_orphan_table_children(children, style, kind),
        };
        if self.saw_ruby_text && !self.is_ruby_container(style) {
            out = self.wrap_orphan_annotations(out, style);
        }
        if kind.wraps_mixed_children() {
            out = self.wrap_mixed_children(out, style);
        }
        if matches!(kind, BoxKind::Flex | BoxKind::Grid) {
            out = self.merge_adjacent_text_items(out, style);
        }
        out
    }

    fn merge_adjacent_text_items(&mut self, children: Vec<BoxId>, style: StyleId) -> Vec<BoxId> {
        if !children
            .iter()
            .any(|&id| self.box_kind(id) == Some(BoxKind::Text))
        {
            return children;
        }
        let mut out = Vec::with_capacity(children.len());
        let mut read = 0usize;
        while read < children.len() {
            if self.box_kind(children[read]) != Some(BoxKind::Text) {
                out.push(children[read]);
                read += 1;
                continue;
            }
            let start = read;
            while read < children.len() && self.box_kind(children[read]) == Some(BoxKind::Text) {
                read += 1;
            }
            if read - start == 1 {
                out.push(children[start]);
                continue;
            }
            let wrapper = self.alloc_anonymous(BoxKind::Block, style);
            self.tree
                .append_children(wrapper, children[start..read].iter().copied());
            out.push(wrapper);
        }
        out
    }

    pub(super) fn alloc_anonymous(&mut self, kind: BoxKind, base_style: StyleId) -> BoxId {
        let display = match kind {
            BoxKind::Table => DisplayMode::Table,
            BoxKind::TableRow => DisplayMode::TableRow,
            BoxKind::TableCell => DisplayMode::TableCell,
            _ => DisplayMode::Block,
        };
        self.alloc_anonymous_display(kind, base_style, display)
    }

    pub(super) fn alloc_anonymous_display(
        &mut self,
        kind: BoxKind,
        base_style: StyleId,
        display: DisplayMode,
    ) -> BoxId {
        let style_id = if let Some(&cached) = self.anonymous_style_cache.get(&(base_style, display))
        {
            cached
        } else {
            let parent = self.tree.style_by_id(base_style);
            let mut style = BoxStyle::inherited_for_anonymous(parent, display);
            if kind == BoxKind::Table {
                style.set_border_collapse(parent.border_collapse());
                style.set_border_spacing(parent.border_spacing());
            }
            let id = self.tree.push_style(style);
            self.anonymous_style_cache.insert((base_style, display), id);
            id
        };
        self.tree.alloc_box(BoxNode::new(kind, None, style_id))
    }

    pub(super) fn wrap_box(&mut self, child: BoxId, kind: BoxKind, base_style: StyleId) -> BoxId {
        let wrapper = self.alloc_anonymous(kind, base_style);
        self.tree.append_child(wrapper, child);
        wrapper
    }
}
