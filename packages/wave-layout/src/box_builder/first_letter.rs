// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boxes for `::first-letter`. The DOM text node stays whole: its text box becomes one box per
//! piece, each with its offsets in the node, and the piece of the letter gets a box around it.

use std::ops::Range;

use style::selector_parser::PseudoElement;
use wave_dom::flat_tree::flat_parent;
use wave_dom::{Document, NodeId};
use wave_text::bidi_segment::{collapse_whitespace_into, WhiteSpaceMode};
use wave_text::first_letter::{find_first_letter, FirstLetter};

use super::Builder;
use crate::box_tree::{is_inline_level_box, BoxKind, PseudoSource, StyleId, TextSlice};
use crate::style_extract::{FloatSide, PositionKind};
use crate::BoxId;

/// A block container that still waits for its first letter. `line_start` and `inline_start` are
/// `child_stack` indices: of its line's first box, and of the inline box the search is inside.
#[derive(Clone, Copy)]
pub(super) struct Search {
    origin: NodeId,
    line_start: usize,
    inline_start: Option<usize>,
}

/// Boxes are built in document order, so the first letter of a line is the first text that
/// building meets, and one pending search is enough: an inner `::first-letter` hides an outer.
#[derive(Default)]
pub(super) struct FirstLetterState {
    has_rules: bool,
    search: Option<Search>,
    held_floats: Vec<(BoxId, usize)>,
}

impl FirstLetterState {
    pub(super) fn new(doc: &Document) -> Self {
        Self {
            has_rules: doc.has_pseudo_rules(sand::selectors::PseudoElement::FirstLetter),
            ..Self::default()
        }
    }

    pub(super) fn is_searching(&self) -> bool {
        self.search.is_some()
    }
}

/// What a box that was just built means to the search around it. `Aside` is out of flow, `Block`
/// may have held the first line, and `Atomic` put content on the line that has no letter.
pub(super) enum LetterScope {
    Unchanged,
    Inline { held_floats: usize },
    Aside(Option<Search>),
    Block(Option<Search>),
    Atomic,
}

impl Builder<'_> {
    pub(super) fn enter_letter_scope(
        &mut self,
        node: Option<NodeId>,
        kind: BoxKind,
        style: StyleId,
    ) -> LetterScope {
        if !self.first_letter.has_rules {
            return LetterScope::Unchanged;
        }
        let style = self.tree.style_by_id(style);
        let is_aside = style.float != FloatSide::None
            || matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
        let outer = self.first_letter.search;
        let line_start = self.child_stack.len();
        if kind == BoxKind::Inline && !is_aside {
            return self.enter_inline_letter_scope(node, line_start);
        }
        let is_block = kind == BoxKind::Block && !is_aside;
        let own = node.filter(|&node| {
            kind.is_direct_inline_host()
                && self
                    .doc
                    .pseudo_id(node, sand::selectors::PseudoElement::FirstLetter)
                    .is_some()
        });
        let origin = own.or_else(|| outer.filter(|_| is_block).map(|search| search.origin));
        self.first_letter.search = origin.map(|origin| Search {
            origin,
            line_start,
            inline_start: None,
        });
        if is_aside {
            LetterScope::Aside(outer)
        } else if is_block {
            LetterScope::Block(outer)
        } else {
            LetterScope::Atomic
        }
    }

    fn enter_inline_letter_scope(&mut self, node: Option<NodeId>, start: usize) -> LetterScope {
        let is_line_break = node
            .and_then(|node| self.doc.element(node))
            .is_some_and(|el| &**self.doc.tag_name(el) == "br");
        if is_line_break {
            self.first_letter.search = None;
        }
        match &mut self.first_letter.search {
            Some(search) if search.inline_start.is_none() => {
                search.inline_start = Some(start);
                LetterScope::Inline {
                    held_floats: self.first_letter.held_floats.len(),
                }
            }
            _ => LetterScope::Unchanged,
        }
    }

    /// Like `enter_letter_scope`, for the box of a `::before` or `::after`. One that is empty and
    /// block-level, such as a clearfix table, leaves the first line to what follows it.
    pub(super) fn enter_generated_letter_scope(
        &mut self,
        kind: BoxKind,
        style: StyleId,
        content_empty: bool,
    ) -> LetterScope {
        let display = self.tree.style_by_id(style).display;
        if content_empty && !is_inline_level_box(kind, display) {
            return LetterScope::Unchanged;
        }
        self.enter_letter_scope(None, kind, style)
    }

    pub(super) fn leave_letter_scope(&mut self, scope: LetterScope) {
        let state = &mut self.first_letter;
        match scope {
            LetterScope::Unchanged => {}
            LetterScope::Inline { held_floats } => {
                if let Some(search) = &mut state.search {
                    search.inline_start = None;
                }
                for (letter, index) in state.held_floats.drain(held_floats..) {
                    self.child_stack.insert(index, letter);
                }
            }
            LetterScope::Aside(outer) => state.search = outer,
            LetterScope::Block(outer) => state.search = state.search.and(outer),
            LetterScope::Atomic => state.search = None,
        }
    }

    /// Text that no letter can come from, because its box cannot be split, still takes the first
    /// line. The text after it must not pass for the start of that line.
    pub(super) fn abandon_letter_search(&mut self) {
        self.first_letter.search = None;
    }

    fn take_letter(&mut self, text: &str, style: StyleId) -> Option<(Search, Range<usize>)> {
        let search = self.first_letter.search?;
        let white_space = self.tree.style_by_id(style).white_space;
        let found = find_first_letter(text, white_space);
        if found != FirstLetter::Blank {
            self.first_letter.search = None;
        }
        match found {
            FirstLetter::Letter(range) => Some((search, range)),
            FirstLetter::Blank | FirstLetter::LineEnd => None,
        }
    }

    /// Allocate the letter's box, and return it with the style for the text box inside.
    /// `parent` is what the letter inherits from, if not from the element of the rule.
    fn alloc_letter(
        &mut self,
        origin: NodeId,
        parent: Option<(NodeId, Option<PseudoElement>)>,
    ) -> Option<(BoxId, StyleId)> {
        let source = PseudoSource {
            origin,
            pseudo: PseudoElement::FirstLetter,
            parent,
        };
        let style = {
            let sand_style = source.sand_style_id(self.doc)?;
            let styles = self.doc.styles();
            crate::sand_style::box_style(&styles.pool, sand_style, self.fonts)
        };
        let kind = if style.float == FloatSide::None {
            BoxKind::Inline
        } else {
            BoxKind::Block
        };
        let style = self.tree.push_style(style);
        let letter = self.tree.alloc_first_letter(kind, style, source);
        Some((letter, self.text_style_for(style)))
    }

    /// Put the letter's box on the line. A floated one goes before all of the line and outside
    /// its inline boxes, because a float among them would break them and the line apart.
    fn push_letter(&mut self, search: Search, letter: BoxId) {
        if self.box_kind(letter) == Some(BoxKind::Inline) {
            self.child_stack.push(letter);
            return;
        }
        let mut index = search.inline_start.unwrap_or(self.child_stack.len());
        while index > search.line_start {
            let previous = self.child_stack[index - 1];
            if self.box_is_oof(previous) || !self.is_inline_level_box(previous) {
                break;
            }
            index -= 1;
        }
        if search.inline_start.is_some() {
            self.first_letter.held_floats.push((letter, index));
        } else {
            self.child_stack.insert(index, letter);
        }
    }

    pub(super) fn split_first_letter(&mut self, node: NodeId, text: &str, style: StyleId) -> bool {
        let Some((search, range)) = self.take_letter(text, style) else {
            return false;
        };
        let parent = flat_parent(self.doc, node).filter(|&parent| parent != search.origin);
        let parent = parent.map(|parent| (parent, None));
        let Some((letter, letter_style)) = self.alloc_letter(search.origin, parent) else {
            return false;
        };
        let white_space = self.tree.style_by_id(style).white_space;
        if range.start > 0 {
            let slice = text_slice(text, 0..range.start, white_space);
            let space = self.tree.alloc_text_slice(node, style, slice);
            self.child_stack.push(space);
        }
        let slice = text_slice(text, range.clone(), white_space);
        let letter_text = self.tree.alloc_text_slice(node, letter_style, slice);
        self.tree.append_child(letter, letter_text);
        self.push_letter(search, letter);
        if range.end < text.len() {
            let slice = text_slice(text, range.end..text.len(), white_space);
            let rest = self.tree.alloc_text_slice(node, style, slice);
            self.child_stack.push(rest);
        }
        true
    }

    /// Give `pseudo_box` its text, split like DOM text if the first letter is in it. Generated
    /// text has no offsets to keep, so its pieces are texts of their own.
    pub(super) fn append_generated_text(
        &mut self,
        pseudo_box: BoxId,
        content: String,
        style: StyleId,
        source: (NodeId, PseudoElement),
    ) {
        let parent = Some((source.0, Some(source.1)));
        let split = self
            .take_letter(&content, style)
            .and_then(|(search, range)| {
                let (letter, letter_style) = self.alloc_letter(search.origin, parent)?;
                Some((search, range, letter, letter_style))
            });
        let Some((search, range, letter, letter_style)) = split else {
            let text = self.tree.alloc_synthetic_text(content, style);
            self.tree.append_child(pseudo_box, text);
            return;
        };
        let mark = self.child_stack.len();
        let letter_text = content[range.clone()].to_string();
        let letter_text = self.tree.alloc_synthetic_text(letter_text, letter_style);
        self.tree.append_child(letter, letter_text);
        if range.start > 0 {
            let space = content[..range.start].to_string();
            let space = self.tree.alloc_synthetic_text(space, style);
            self.child_stack.push(space);
        }
        self.push_letter(search, letter);
        if range.end < content.len() {
            let rest = content[range.end..].to_string();
            let rest = self.tree.alloc_synthetic_text(rest, style);
            self.child_stack.push(rest);
        }
        if let Some((kind, own_style)) = self.tree.get(pseudo_box).map(|b| (b.kind, b.style_id)) {
            self.normalize_children(kind, mark, own_style);
        }
        self.tree
            .append_children(pseudo_box, self.child_stack[mark..].iter().copied());
        self.child_stack.truncate(mark);
    }
}

fn text_slice(text: &str, range: Range<usize>, white_space: WhiteSpaceMode) -> TextSlice {
    let mut before = String::new();
    collapse_whitespace_into(&text[..range.start], white_space, false, &mut before, None);
    let offset = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    TextSlice {
        start: offset(range.start),
        end: offset(range.end),
        collapsed_start: offset(before.len()),
        continues_word: before.ends_with(char::is_alphanumeric),
    }
}

#[cfg(test)]
mod tests;
