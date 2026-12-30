//! Text node storage and in-place text appends.
use crate::Document;
use crate::sand_damage::display_is_none;
use crate::{Damage, NodeId, NodeKind, TextSpan, always_makes_box, is_style_element};

impl Document {
    /// Borrow the text slice of a Text or Comment node.
    #[inline]
    pub fn text(&self, node: NodeId) -> Option<&str> {
        let links = self.links(node)?;
        if !matches!(links.kind, NodeKind::Text | NodeKind::Comment) {
            return None;
        }
        if let Some(inline) = links.inline_text() {
            return Some(inline);
        }
        let span = links.text_span()?;
        Some(self.text_buf.get(span))
    }

    /// Byte length of a Text or Comment node's text, without UTF-8 validation.
    pub fn text_len(&self, node: NodeId) -> usize {
        let Some(links) = self.links(node) else {
            return 0;
        };
        if links.is_inline_text() {
            return links.inline_len();
        }
        links.text_span().map_or(0, |span| span.len as usize)
    }

    fn store_text(
        &mut self,
        node: NodeId,
        text: &str,
        old_span: Option<TextSpan>,
        in_place: bool,
    ) -> bool {
        let new_span = if text.len() > 7 {
            Some(match old_span {
                Some(span) => {
                    let overwritten = if in_place {
                        self.text_buf.overwrite_in_place(span, text)
                    } else {
                        None
                    };
                    match overwritten {
                        Some(span) => span,
                        None => self.text_buf.replace(span, text),
                    }
                }
                None => self.text_buf.push(text),
            })
        } else {
            None
        };
        let Some(links) = self.links_mut(node) else {
            return false;
        };
        match new_span {
            Some(span) => links.set_text_span(span),
            None => {
                links.set_inline_text(text);
            }
        }
        true
    }

    /// Replace the text of a Text or Comment node.
    pub fn set_text(&mut self, node: NodeId, text: &str) -> bool {
        let Some(links) = self.links(node).cloned() else {
            return false;
        };
        if !matches!(links.kind, NodeKind::Text | NodeKind::Comment) {
            return false;
        }
        let parent = links.parent;
        let is_comment = links.kind == NodeKind::Comment;
        let old_span = links.text_span();
        let old_text = if let Some(inline) = links.inline_text() {
            inline
        } else if let Some(span) = old_span {
            self.text_buf.get(span)
        } else {
            return false;
        };
        if old_text == text {
            return true;
        }
        let old_is_empty = old_text.is_empty();
        let keeps_boxes = is_comment || (always_makes_box(old_text) && always_makes_box(text));
        let new_is_empty = text.is_empty();
        let is_space_change = !is_comment && !old_is_empty && !new_is_empty;
        let in_place = parent.is_none_or(|parent| !is_style_element(self, parent));
        if !self.store_text(node, text, old_span, in_place) {
            return false;
        }
        if old_is_empty == new_is_empty && self.changes_only_a_sheet(node) {
            return true;
        }
        if let Some(parent) = parent {
            self.styles.borrow_mut().note_text_change(self, parent);
        }
        if self.note_field_text(parent, node, old_is_empty != new_is_empty) {
            return true;
        }
        self.keep_damage();
        self.mark_node_dirty(node, true, true);
        self.damage.insert(Damage::TEXT);
        if let Some(parent) = parent {
            if !keeps_boxes && !(is_space_change && self.note_text_change(parent)) {
                self.damage.insert(Damage::CONSTRUCT_BOX);
            }
            let state_changed = self.refresh_element_state(parent);
            if old_is_empty != new_is_empty
                || state_changed
                || self.has_auto_dir_scope_above(parent)
            {
                self.mark_style_change_at(parent);
            } else {
                self.mark_node_dirty(parent, true, false);
            }
            if is_style_element(self, parent) {
                self.update_style_element(parent);
            }
        }
        true
    }

    /// Append text to an existing text node in place when it sits at the chunk tail.
    pub fn append_text_in_place(&mut self, node: NodeId, extra: &str) -> bool {
        let Some(links) = self.links(node).cloned() else {
            return false;
        };
        if links.kind != NodeKind::Text {
            return false;
        }
        let parent = links.parent;
        let old_span = links.text_span();
        let (old_is_empty, keeps_boxes) = if let Some(inline) = links.inline_text() {
            (inline.is_empty(), always_makes_box(inline))
        } else if let Some(span) = old_span {
            let old_text = self.text_buf.get(span);
            (old_text.is_empty(), always_makes_box(old_text))
        } else {
            return false;
        };
        let new_is_empty = if let Some(span) = old_span {
            let new_span = self.text_buf.append_in_place(span, extra);
            if let Some(links) = self.links_mut(node) {
                links.set_text_span(new_span);
            }
            self.text_buf.get(new_span).is_empty()
        } else {
            let old_text = links.inline_text().unwrap_or("");
            let new_is_empty = old_is_empty && extra.is_empty();
            let appended_inline = self
                .links_mut(node)
                .is_some_and(|links| links.append_inline_text(extra));
            if !appended_inline {
                let mut combined = String::with_capacity(old_text.len() + extra.len());
                combined.push_str(old_text);
                combined.push_str(extra);
                let span = self.text_buf.push(&combined);
                if let Some(links) = self.links_mut(node) {
                    links.set_text_span(span);
                }
            }
            new_is_empty
        };
        if old_is_empty == new_is_empty && self.changes_only_a_sheet(node) {
            return true;
        }
        if let Some(parent) = parent {
            self.styles.borrow_mut().note_text_change(self, parent);
        }
        if self.note_field_text(parent, node, old_is_empty != new_is_empty) {
            return true;
        }
        self.keep_damage();
        self.mark_node_dirty(node, true, true);
        self.damage.insert(Damage::TEXT);
        let is_space_change = !old_is_empty && !new_is_empty;
        if let Some(parent) = parent {
            if !keeps_boxes && !(is_space_change && self.note_text_change(parent)) {
                self.damage.insert(Damage::CONSTRUCT_BOX);
            }
            let state_changed = self.refresh_element_state(parent);
            if old_is_empty != new_is_empty
                || state_changed
                || self.has_auto_dir_scope_above(parent)
            {
                self.mark_style_change_at(parent);
            } else {
                self.mark_node_dirty(parent, true, false);
            }
            if is_style_element(self, parent) {
                self.update_style_element(parent);
            }
        }
        true
    }

    /// Note the new text of a `<style>` as a change of its sheet and nothing else. That is wrong
    /// if the page shows the element, or if it became empty or stopped, which selectors can see.
    fn changes_only_a_sheet(&mut self, text: NodeId) -> bool {
        let parent = self.links(text).and_then(|links| links.parent);
        let Some(style) = parent.filter(|&parent| is_style_element(self, parent)) else {
            return false;
        };
        if !self.is_hidden(style) {
            return false;
        }
        self.update_style_element(style);
        true
    }

    /// Whether the nearest element with a style, from `node` upwards, has `display: none`. What is
    /// inside such an element has no style of its own.
    pub fn is_hidden(&self, node: NodeId) -> bool {
        let parent = |&id: &NodeId| self.links(id)?.parent;
        std::iter::successors(Some(node), parent)
            .find_map(|id| {
                let style = self.style_id(id)?;
                let styles = self.styles();
                Some(display_is_none(&styles.pool, style))
            })
            .unwrap_or(false)
    }

    pub(crate) fn append_fresh_text_in_place(&mut self, node: NodeId, extra: &str) -> bool {
        let Some(links) = self.links(node).cloned() else {
            return false;
        };
        if links.kind != NodeKind::Text {
            return false;
        }
        if let Some(span) = links.text_span() {
            let new_span = self.text_buf.append_in_place(span, extra);
            if let Some(links) = self.links_mut(node) {
                links.set_text_span(new_span);
            }
        } else {
            let old_text = links.inline_text().unwrap_or("");
            let appended_inline = self
                .links_mut(node)
                .is_some_and(|links| links.append_inline_text(extra));
            if !appended_inline {
                let mut combined = String::with_capacity(old_text.len() + extra.len());
                combined.push_str(old_text);
                combined.push_str(extra);
                let span = self.text_buf.push(&combined);
                if let Some(links) = self.links_mut(node) {
                    links.set_text_span(span);
                }
            }
        }
        if let Some(parent) = self.links(node).and_then(|links| links.parent) {
            self.mark_control_dirty_for_parent(parent);
            if is_style_element(self, parent) {
                self.bump_style_text_epoch();
            }
        }
        true
    }
}
