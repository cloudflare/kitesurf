//! Table anonymous box fixups for children.

use super::Builder;
use crate::box_tree::{BoxKind, StyleId};
use crate::style_extract::DisplayMode;
use crate::BoxId;

impl Builder<'_> {
    fn is_valid_table_container_child(&self, id: BoxId, container: BoxKind) -> bool {
        if container == BoxKind::Table {
            self.is_valid_table_child(id)
        } else {
            matches!(self.box_kind(id), Some(BoxKind::TableRow))
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn fixup_table_children(
        &mut self,
        children: Vec<BoxId>,
        style: StyleId,
        container: BoxKind,
    ) -> Vec<BoxId> {
        let mut out = Vec::with_capacity(children.len());
        let mut i = 0usize;
        while i < children.len() {
            let child = children[i];
            if self.is_valid_table_container_child(child, container) {
                out.push(child);
                i += 1;
                continue;
            }
            let start = i;
            while i < children.len() && !self.is_valid_table_container_child(children[i], container)
            {
                i += 1;
            }
            let mut cells = Vec::new();
            self.group_row_cells(&children[start..i], style, &mut cells);
            if cells.is_empty() {
                continue;
            }
            let row = self.alloc_anonymous(BoxKind::TableRow, style);
            self.tree.append_children(row, cells);
            out.push(row);
        }
        out
    }

    fn is_valid_table_child(&self, id: BoxId) -> bool {
        self.box_kind(id).is_some_and(BoxKind::is_table_internal)
    }

    fn trim_collapsible_table_whitespace<'b>(&self, mut run: &'b [BoxId]) -> &'b [BoxId] {
        while let Some(&first) = run.first() {
            if !self.is_collapsible_table_whitespace(first) {
                break;
            }
            run = &run[1..];
        }
        while let Some(&last) = run.last() {
            if !self.is_collapsible_table_whitespace(last) {
                break;
            }
            run = &run[..run.len() - 1];
        }
        run
    }

    fn group_row_cells(&mut self, children: &[BoxId], style: StyleId, out: &mut Vec<BoxId>) {
        let mut i = 0usize;
        while i < children.len() {
            let child = children[i];
            if matches!(self.box_kind(child), Some(BoxKind::TableCell)) {
                out.push(child);
                i += 1;
                continue;
            }
            let start = i;
            while i < children.len()
                && !matches!(self.box_kind(children[i]), Some(BoxKind::TableCell))
            {
                i += 1;
            }
            let run: Vec<BoxId> = children[start..i]
                .iter()
                .copied()
                .filter(|&child| !self.is_collapsible_table_whitespace(child))
                .collect();
            if run.is_empty() {
                continue;
            }
            let cell = self.alloc_anonymous(BoxKind::TableCell, style);
            for &child in &run {
                self.inline_invalid_replaced(child);
            }
            let children = self.wrap_orphan_table_children(run.to_vec(), style, BoxKind::TableCell);
            let children = self.wrap_mixed_children(children, style);
            self.tree.append_children(cell, children);
            out.push(cell);
        }
    }

    fn inline_invalid_replaced(&mut self, child: BoxId) {
        if self.box_kind(child) != Some(BoxKind::Replaced) {
            return;
        }
        let Some(node) = self.tree.get(child) else {
            return;
        };
        let style_id = node.style_id;
        let display = self.tree.style_by_id(style_id).display;
        let table_internal = matches!(
            display,
            DisplayMode::Table
                | DisplayMode::InlineTable
                | DisplayMode::TableRowGroup
                | DisplayMode::TableHeaderGroup
                | DisplayMode::TableFooterGroup
                | DisplayMode::TableRow
                | DisplayMode::TableCell
                | DisplayMode::TableColumn
                | DisplayMode::TableColumnGroup
                | DisplayMode::TableCaption
        );
        if !table_internal {
            return;
        }
        let mut cloned = self.tree.style_by_id(style_id).clone();
        cloned.display = DisplayMode::Inline;
        let text_box = cloned.text_box().without_trim();
        cloned.set_text_box(text_box);
        let sid = self.tree.push_style(cloned);
        if let Some(node) = self.tree.get_mut(child) {
            node.style_id = sid;
        }
    }

    pub(super) fn fixup_row_children(
        &mut self,
        children: Vec<BoxId>,
        style: StyleId,
    ) -> Vec<BoxId> {
        let mut out = Vec::with_capacity(children.len());
        self.group_row_cells(&children, style, &mut out);
        out
    }

    pub(super) fn wrap_orphan_table_children(
        &mut self,
        children: Vec<BoxId>,
        style: StyleId,
        parent_kind: BoxKind,
    ) -> Vec<BoxId> {
        let has_orphans = children
            .iter()
            .any(|&child| self.is_orphan_table_internal(child));
        if !has_orphans {
            return children;
        }
        let inline_parent = parent_kind == BoxKind::Inline
            || matches!(self.tree.style_by_id(style).display, DisplayMode::Inline);
        let mut out = Vec::with_capacity(children.len());
        let mut i = 0usize;
        while i < children.len() {
            let child = children[i];
            if !self.is_orphan_table_internal(child) {
                out.push(child);
                i += 1;
                continue;
            }
            // Merge orphan table internals across collapsible whitespace between them; the
            // loop also skips the run after the last orphan, which is dropped with the group.
            let start = i;
            let mut last_orphan = i;
            i += 1;
            while i < children.len() {
                let next = children[i];
                if self.is_orphan_table_internal(next) {
                    last_orphan = i;
                    i += 1;
                } else if self.is_collapsible_table_whitespace(next) {
                    i += 1;
                } else {
                    break;
                }
            }
            let display = if inline_parent {
                DisplayMode::InlineTable
            } else {
                DisplayMode::Table
            };
            let table = self.alloc_anonymous_display(BoxKind::Table, style, display);
            self.append_orphan_table_items(&children[start..=last_orphan], table, style);
            if inline_parent {
                out.push(table);
            } else {
                let wrapper = self.wrap_box(table, BoxKind::AnonymousTableWrapper, style);
                out.push(wrapper);
            }
        }
        out
    }

    fn append_orphan_table_items(&mut self, items: &[BoxId], table: BoxId, style: StyleId) {
        let mut j = 0usize;
        let mut added = Vec::new();
        while j < items.len() {
            let item = items[j];
            if self.is_collapsible_table_whitespace(item) {
                j += 1;
                continue;
            }
            if matches!(self.box_kind(item), Some(BoxKind::TableCell)) {
                let row = self.alloc_anonymous(BoxKind::TableRow, style);
                let mut cells = Vec::new();
                while j < items.len() {
                    let cell = items[j];
                    if self.is_collapsible_table_whitespace(cell) {
                        j += 1;
                        continue;
                    }
                    if !matches!(self.box_kind(cell), Some(BoxKind::TableCell)) {
                        break;
                    }
                    cells.push(cell);
                    j += 1;
                }
                self.tree.append_children(row, cells);
                added.push(row);
                continue;
            }
            if self.is_orphan_table_internal(item) {
                added.push(item);
                j += 1;
                continue;
            }
            let start = j;
            while j < items.len() {
                let next = items[j];
                if self.is_collapsible_table_whitespace(next) {
                    j += 1;
                    continue;
                }
                if self.is_orphan_table_internal(next) {
                    break;
                }
                j += 1;
            }
            let run = self.trim_collapsible_table_whitespace(&items[start..j]);
            if run.is_empty() {
                continue;
            }
            let row = self.alloc_anonymous(BoxKind::TableRow, style);
            let cell = self.alloc_anonymous(BoxKind::TableCell, style);
            for &child in run {
                self.inline_invalid_replaced(child);
            }
            let children = self.wrap_orphan_table_children(run.to_vec(), style, BoxKind::TableCell);
            let children = self.wrap_mixed_children(children, style);
            self.tree.append_children(cell, children);
            self.tree.append_child(row, cell);
            added.push(row);
        }
        self.tree.append_children(table, added);
    }

    pub(super) fn is_collapsible_table_whitespace(&self, id: BoxId) -> bool {
        let Some(node) = self.tree.get(id) else {
            return false;
        };
        if node.kind != BoxKind::Text {
            return false;
        }
        let ws = self.tree.style_by_id(node.style_id).white_space;
        if !ws.collapses_spaces() {
            return false;
        }
        let Some(node_id) = node.node_id else {
            return false;
        };
        let Some(text) = self.doc.text(node_id) else {
            return false;
        };
        if text.is_empty() {
            return false;
        }
        if ws.preserves_newlines() {
            text.bytes().all(|byte| matches!(byte, b' ' | b'\t' | 0x0C))
        } else {
            text.bytes()
                .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
        }
    }

    pub(super) fn is_orphan_table_internal(&self, id: BoxId) -> bool {
        self.box_kind(id)
            .is_some_and(|kind| kind == BoxKind::TableCell || kind.is_table_internal())
    }
}
