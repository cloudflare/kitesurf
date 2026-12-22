// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collected and shaped inline content, shared by the measurements, trial layouts and final
//! layout of a box within one pass, so that its text is shaped once.

use std::mem::size_of;

use super::*;

/// Dropped as a whole beyond this size: a pass may measure far more text than it keeps.
const MAX_BYTES: usize = 8 << 20;

/// What the content of a box depends on besides the box.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct ContentKey {
    pub(super) mode: WritingMode,
    pub(super) quirks: bool,
    pub(super) plaintext: bool,
    pub(super) base_rtl: bool,
    pub(super) central_baseline: bool,
    /// Bases of percentages and relative offsets. Compared only for content that uses them.
    pub(super) basis: f32,
    pub(super) relative_block: Option<f32>,
    /// Room for the text, which decides where `overflow-wrap` splits words.
    pub(super) available: Option<f32>,
}

/// How far the content in the scratch buffers depends on the room it was given.
#[derive(Clone, Copy, Default)]
pub(super) struct SizeUse {
    pub(super) basis: bool,
    /// A word was split.
    pub(super) split: bool,
    /// The widest word that would be split in less room.
    pub(super) widest_word: f32,
}

struct Content {
    key: ContentKey,
    size_use: SizeUse,
    style_count: usize,
    text: Box<str>,
    generated: Box<[(u32, BoxId)]>,
    pieces: Box<[TextPiece]>,
    raw: Box<[Raw]>,
    items: Box<[Item]>,
    parts: Box<[Part]>,
    glyphs: Box<[ShapedGlyph]>,
    para_bidi: Box<[BidiRun]>,
    para_base: Box<[(u32, bool)]>,
    owners: FxHashMap<NodeId, RelativeOwner>,
    styles: Vec<BoxStyle>,
    breakable: Box<[(u32, Clusters)]>,
}

impl Content {
    fn fits(&self, key: &ContentKey, style_count: usize) -> bool {
        let own = &self.key;
        let same_room = own.available == key.available
            || (!self.size_use.split
                && key.available.is_none_or(|room| room >= self.size_use.widest_word));
        let same_basis = !self.size_use.basis
            || (own.basis == key.basis && own.relative_block == key.relative_block);
        same_room
            && same_basis
            && own.mode == key.mode
            && own.quirks == key.quirks
            && own.plaintext == key.plaintext
            && own.base_rtl == key.base_rtl
            && own.central_baseline == key.central_baseline
            // Ids of styles outside the box tree count on from those in it.
            && (self.styles.is_empty() || self.style_count == style_count)
    }

    fn bytes(&self) -> usize {
        self.text.len()
            + self.raw.len() * size_of::<Raw>()
            + self.items.len() * size_of::<Item>()
            + self.parts.len() * size_of::<Part>()
            + self.glyphs.len() * size_of::<ShapedGlyph>()
            + self.styles.len() * size_of::<BoxStyle>()
    }
}

/// The contents prepared in this pass.
#[derive(Default)]
pub(crate) struct PreparedInlines {
    contents: FxHashMap<BoxId, Content>,
    bytes: usize,
}

/// Fill `s` with the shaped content of `root`, from an earlier use in this pass if one fits.
pub(super) fn prepare(
    ctx: &mut LayoutCtx<'_>,
    root: BoxId,
    space: &ConstraintSpace,
    key: ContentKey,
    s: &mut InlineScratch,
) {
    let style_count = ctx.boxes.style_count();
    if let Some(content) = ctx.prepared.contents.get(&root) {
        if content.fits(&key, style_count) {
            restore(content, s);
            return;
        }
    }
    collect(ctx, root, space, key.relative_block, s);
    shape_items(ctx, s, false, key.available, key.plaintext, key.base_rtl);
    let content = Content {
        key,
        size_use: s.size_use,
        style_count,
        text: s.collapsed_buf.as_str().into(),
        generated: s.generated_texts.as_slice().into(),
        pieces: s.text_pieces.as_slice().into(),
        raw: s.raw.as_slice().into(),
        items: s.items.as_slice().into(),
        parts: s.parts_pool.as_slice().into(),
        glyphs: s.shaped.glyphs.as_slice().into(),
        para_bidi: s.para_bidi.as_slice().into(),
        para_base: s.para_base.as_slice().into(),
        owners: s.relative_owners.clone(),
        styles: s.dom_styles.clone(),
        breakable: s.breakable.as_slice().into(),
    };
    let prepared = &mut ctx.prepared;
    if prepared.bytes > MAX_BYTES {
        *prepared = PreparedInlines::default();
    }
    prepared.bytes += content.bytes();
    if let Some(old) = prepared.contents.insert(root, content) {
        prepared.bytes -= old.bytes();
    }
}

fn restore(content: &Content, s: &mut InlineScratch) {
    s.collapsed_buf.push_str(&content.text);
    s.generated_texts.extend_from_slice(&content.generated);
    s.text_pieces.extend_from_slice(&content.pieces);
    s.raw.extend_from_slice(&content.raw);
    s.items.extend_from_slice(&content.items);
    s.parts_pool.extend_from_slice(&content.parts);
    s.shaped.glyphs.extend_from_slice(&content.glyphs);
    s.para_bidi.extend_from_slice(&content.para_bidi);
    s.para_base.extend_from_slice(&content.para_base);
    s.relative_owners.extend(content.owners.iter().map(|(node, owner)| (*node, owner.clone())));
    s.dom_styles.extend_from_slice(&content.styles);
    s.breakable.extend_from_slice(&content.breakable);
    s.size_use = content.size_use;
}
