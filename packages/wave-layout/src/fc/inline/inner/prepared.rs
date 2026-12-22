// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collected and shaped inline content, shared by the measurements, trial layouts and final
//! layout of a box, and by later passes while the box stays clean.

use std::mem::size_of;

use super::*;

/// How much content outlives a pass. The first boxes of a longer page keep theirs.
const MAX_KEPT_BYTES: usize = 8 << 20;
/// Content beyond that is dropped as a whole at this size, and at the end of the pass.
const MAX_RECENT_BYTES: usize = 2 << 20;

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
    /// The pass that prepared it.
    prepared: u32,
    size_use: SizeUse,
    style_count: usize,
    text: Box<str>,
    generated: Box<[(u32, BoxId)]>,
    pieces: Box<[TextPiece]>,
    source_offsets: Box<[(u32, u32)]>,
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
        size_of::<Self>()
            + self.text.len()
            + self.raw.len() * size_of::<Raw>()
            + self.items.len() * size_of::<Item>()
            + self.parts.len() * size_of::<Part>()
            + self.glyphs.len() * size_of::<ShapedGlyph>()
            + self.styles.len() * size_of::<BoxStyle>()
    }
}

#[derive(Default)]
struct Store {
    contents: FxHashMap<BoxId, Content>,
    bytes: usize,
}

impl Store {
    fn insert(&mut self, root: BoxId, content: Content) {
        self.bytes += content.bytes();
        if let Some(old) = self.contents.insert(root, content) {
            self.bytes -= old.bytes();
        }
    }
    fn remove(&mut self, root: BoxId) {
        if let Some(old) = self.contents.remove(&root) {
            self.bytes -= old.bytes();
        }
    }
}

/// The prepared contents of a box tree. Style ids in them hold for as long as it does.
#[derive(Default)]
pub(crate) struct PreparedInlines {
    kept: Store,
    recent: Store,
    /// Style ids in the box tree by the address of the computed style. Only a layout pass has it:
    /// a restyle after the pass can free a style and give its address to another one.
    computed_styles: Option<FxHashMap<usize, StyleId>>,
}

impl std::fmt::Debug for PreparedInlines {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedInlines").field("bytes", &self.kept.bytes).finish_non_exhaustive()
    }
}

impl PreparedInlines {
    pub(crate) fn begin_pass(&mut self) {
        self.computed_styles = Some(FxHashMap::default());
    }

    pub(crate) fn computed_style(&self, key: usize) -> Option<StyleId> {
        self.computed_styles.as_ref()?.get(&key).copied()
    }

    pub(crate) fn remember_computed_style(&mut self, key: usize, id: StyleId) {
        if let Some(styles) = &mut self.computed_styles {
            styles.insert(key, id);
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.kept.contents.is_empty()
    }

    /// Forget contents that can hold the old style of `box_id`: its own and those of its ancestors.
    pub(crate) fn forget_around(&mut self, boxes: &BoxTree, box_id: BoxId) {
        let mut current = Some(box_id).filter(|_| !self.is_empty());
        while let Some(id) = current {
            self.kept.remove(id);
            current = boxes.get(id).and_then(|node| node.parent);
        }
    }

    /// Forget the content of a box whose text changed since. Those around it have none of it, so
    /// theirs can stay.
    pub(crate) fn forget(&mut self, root: BoxId) {
        self.kept.remove(root);
        self.recent.remove(root);
    }

    pub(crate) fn end_pass(&mut self) {
        self.computed_styles = None;
        self.recent = Store::default();
    }

    fn get(&self, root: BoxId) -> Option<&Content> {
        self.kept.contents.get(&root).or_else(|| self.recent.contents.get(&root))
    }

    fn insert(&mut self, root: BoxId, content: Content, can_outlive_pass: bool) {
        self.kept.remove(root);
        if can_outlive_pass && self.kept.bytes + content.bytes() <= MAX_KEPT_BYTES {
            self.recent.remove(root);
            self.kept.insert(root, content);
            return;
        }
        if self.recent.bytes > MAX_RECENT_BYTES {
            self.recent = Store::default();
        }
        self.recent.insert(root, content);
    }
}

/// Fill `s` with the shaped content of `root`, from an earlier use if one fits.
pub(super) fn prepare(
    ctx: &mut LayoutCtx<'_>,
    root: BoxId,
    space: &ConstraintSpace,
    key: ContentKey,
    s: &mut InlineScratch,
) {
    let style_count = ctx.boxes.style_count();
    if let Some(content) = ctx.cache.prepared.get(root) {
        if content.fits(&key, style_count) && ctx.cache.measures.holds(root, content.prepared) {
            restore(content, s);
            return;
        }
    }
    let space = ConstraintSpace {
        pct_inline: Some(key.basis),
        ..space.clone()
    };
    collect(ctx, root, &space, key.relative_block, s);
    shape_items(ctx, s, false, key.available, key.plaintext, key.base_rtl);
    let content = Content {
        key,
        prepared: ctx.cache.measures.pass(),
        size_use: s.size_use,
        style_count,
        text: s.collapsed_buf.as_str().into(),
        generated: s.generated_texts.as_slice().into(),
        pieces: s.text_pieces.as_slice().into(),
        source_offsets: s.source_offsets.as_slice().into(),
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
    // The first line gets its style from sources that every pass collects again.
    let can_outlive_pass = !ctx.first_line_sources.contains_key(&root);
    ctx.cache.prepared.insert(root, content, can_outlive_pass);
}

fn restore(content: &Content, s: &mut InlineScratch) {
    s.collapsed_buf.push_str(&content.text);
    s.generated_texts.extend_from_slice(&content.generated);
    s.text_pieces.extend_from_slice(&content.pieces);
    s.source_offsets.extend_from_slice(&content.source_offsets);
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
