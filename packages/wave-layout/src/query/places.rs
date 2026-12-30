// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Where the fragments of a page are, sorted by their tops. A caret is in one place, and a walk
//! through the whole page for each step would take longer the longer the page is.

use rustc_hash::FxHashMap;

use super::{collect_stacking, fragment_to_viewport, is_sticky, ScrollState};
use crate::box_tree::BoxTree;
use crate::fragment::{Fragment, FragmentPayload, FragmentTree};
use crate::query_ext::has_vertical_lines;
use crate::sort::{ordered_f32, reverse_u32, sort_keyed};
use crate::FragmentId;

#[cfg(test)]
mod tests;

/// The first and the last of some rows.
pub(crate) type Rows = (f32, f32);
pub(crate) const EVERYWHERE: Rows = (f32::NEG_INFINITY, f32::INFINITY);

/// Offsets are added up in another order here than in a query, and far down a long page the two
/// sums are not quite the same. A query still tests what it gets, so more of it does no harm.
const TOLERANCE: f32 = 2.0;

#[derive(Clone, Copy, Debug)]
struct Row {
    top: f32,
    bottom: f32,
    id: FragmentId,
    /// Fragments with a higher rank are on top of the others.
    rank: u32,
}

/// Fragments that scrolling only moves together. Their tops count from the one of `anchor`, so its
/// place is all that has to be found out.
#[derive(Debug, Default)]
struct Layer {
    anchor: Option<FragmentId>,
    /// The top of a child of the box that scrolls the layer is its `y` and this.
    offset: f32,
    rows: Vec<Row>,
    /// For each row, how far down any of those go that `visit` searches from it.
    reach: Vec<f32>,
    /// Layers in this one that can also move on their own.
    inner: Vec<usize>,
}

impl Layer {
    fn sort(&mut self) {
        sort_keyed(&mut self.rows, &mut |row| (ordered_f32(row.top), 0));
        self.reach = vec![0.0; self.rows.len()];
        self.measure(0, self.rows.len());
    }

    fn measure(&mut self, start: usize, end: usize) -> f32 {
        if start == end {
            return f32::NEG_INFINITY;
        }
        let middle = start + (end - start) / 2;
        let before = self.measure(start, middle);
        let after = self.measure(middle + 1, end);
        let reach = before.max(after).max(self.rows[middle].bottom);
        self.reach[middle] = reach;
        reach
    }

    /// Search the rows from `start` to `end` from the one in the middle. Neither a half that ends
    /// above the wanted rows nor one that starts below them is looked at.
    fn visit(&self, start: usize, end: usize, wanted: Rows, found: &mut impl FnMut(&Row)) {
        let middle = start + (end - start) / 2;
        if start == end || self.reach[middle] < wanted.0 {
            return;
        }
        self.visit(start, middle, wanted, found);
        let row = &self.rows[middle];
        if row.top > wanted.1 {
            return;
        }
        if row.bottom >= wanted.0 {
            found(row);
        }
        self.visit(middle + 1, end, wanted, found);
    }
}

/// A fragment near a place, with the rows of the viewport that the boxes around it show.
pub(crate) struct Placed {
    pub(crate) id: FragmentId,
    pub(crate) clip: Rows,
    rank: u32,
}

#[derive(Debug, Default)]
pub(crate) struct Places {
    layers: Vec<Layer>,
    /// The layers in the boxes that clip. What is in one only shows where the box is.
    contents: FxHashMap<FragmentId, usize>,
    unclipped: Vec<usize>,
    has_vertical_text: bool,
}

impl Places {
    pub(crate) fn of(tree: &FragmentTree, boxes: Option<&BoxTree>) -> Self {
        let mut places = Self::default();
        let Some(root) = tree.root() else {
            return places;
        };
        let mut order = Vec::new();
        collect_stacking(tree, root, &mut order);
        let mut ranks = vec![0; tree.slot_count()];
        for (rank, id) in order.into_iter().enumerate() {
            ranks[id.index() as usize] = rank as u32;
        }
        let first = places.add_layer(Some(root));
        places.unclipped.push(first);
        let mut stack = vec![(root, first, 0.0)];
        while let Some((id, layer, top)) = stack.pop() {
            #[cfg(test)]
            crate::lookup_steps::record();
            let Some(fragment) = tree.get(id) else {
                continue;
            };
            let (above, below) = extent(tree, fragment);
            places.layers[layer].rows.push(Row {
                top: top + above,
                bottom: top + below,
                id,
                rank: ranks[id.index() as usize],
            });
            places.has_vertical_text |= is_vertical(tree, boxes, fragment);
            if fragment.first_child.is_none() || fragment.skips_contents() {
                continue;
            }
            let is_root = id == root;
            let scrolls = is_root || fragment.clips_overflow();
            let inside = if scrolls {
                places.add_layer(None)
            } else {
                layer
            };
            if is_root {
                places.unclipped.push(inside);
            } else if scrolls {
                places.contents.insert(id, inside);
            }
            let start = (!scrolls).then_some(top);
            for child in tree.children(id) {
                stack.extend(places.place(tree, child, inside, start));
            }
        }
        for layer in &mut places.layers {
            layer.sort();
        }
        places
    }

    fn add_layer(&mut self, anchor: Option<FragmentId>) -> usize {
        self.layers.push(Layer {
            anchor,
            ..Layer::default()
        });
        self.layers.len() - 1
    }

    /// Give a child its layer and its top there. `start` is the top of the box around it. If that
    /// scrolls it is in another layer, and the one of its content counts from the first child.
    fn place(
        &mut self,
        tree: &FragmentTree,
        child: FragmentId,
        layer: usize,
        start: Option<f32>,
    ) -> Option<(FragmentId, usize, f32)> {
        let fragment = tree.get(child)?;
        let is_unclipped = ignores_clips(fragment);
        let moves = is_sticky(fragment) || fragment.is_anchored();
        if is_unclipped || moves || tree.transform(child).is_some() {
            let own = self.add_layer(Some(child));
            let siblings = if is_unclipped {
                &mut self.unclipped
            } else {
                &mut self.layers[layer].inner
            };
            siblings.push(own);
            return Some((child, own, 0.0));
        }
        let y = fragment.border_rect.y;
        let outer = &mut self.layers[layer];
        if outer.anchor.is_none() {
            outer.anchor = Some(child);
            outer.offset = -y;
        }
        Some((child, layer, start.unwrap_or(outer.offset) + y))
    }

    /// The fragments that reach into some rows of the viewport. What a box clips only counts where
    /// the box is, except for the boxes in `opened`, whose whole content does.
    pub(crate) fn in_rows(
        &self,
        tree: &FragmentTree,
        scroll: &ScrollState,
        rows: Rows,
        opened: &[FragmentId],
    ) -> Vec<Placed> {
        let mut found = Vec::new();
        let opened_layers = opened.iter().filter_map(|id| self.contents.get(id));
        let layers = self.unclipped.iter().chain(opened_layers);
        let mut stack: Vec<(usize, Rows)> = layers.map(|&layer| (layer, EVERYWHERE)).collect();
        while let Some((index, clip)) = stack.pop() {
            #[cfg(test)]
            crate::lookup_steps::record();
            let layer = &self.layers[index];
            stack.extend(layer.inner.iter().map(|&inner| (inner, clip)));
            let place = |id| fragment_to_viewport(tree, id, Some(scroll));
            let Some([_, b, c, scale, _, y]) = layer.anchor.and_then(place) else {
                continue;
            };
            // The rows of a layer that is turned are not rows of the viewport, so all of it counts.
            let is_level = b == 0.0 && c == 0.0 && scale != 0.0;
            let wanted = if is_level {
                let (first, last) = intersection(rows, clip);
                let (top, bottom) = sorted((first - y) / scale, (last - y) / scale);
                (top - TOLERANCE, bottom + TOLERANCE)
            } else {
                EVERYWHERE
            };
            layer.visit(0, layer.rows.len(), wanted, &mut |row| {
                #[cfg(test)]
                crate::lookup_steps::record();
                let (id, rank) = (row.id, row.rank);
                found.push(Placed { id, clip, rank });
                let content = self.contents.get(&id);
                if let Some(&content) = content.filter(|_| !opened.contains(&id)) {
                    let shown = sorted(row.top * scale + y, row.bottom * scale + y);
                    let clip = if is_level {
                        intersection(clip, shown)
                    } else {
                        clip
                    };
                    stack.push((content, clip));
                }
            });
        }
        found
    }

    /// The fragments in the row of a point, from the topmost one down. A line of vertical text also
    /// has a caret for a point above or below it, and that is in another row.
    pub(crate) fn at_row(
        &self,
        tree: &FragmentTree,
        scroll: &ScrollState,
        y: f32,
    ) -> Vec<FragmentId> {
        let rows = if self.has_vertical_text {
            EVERYWHERE
        } else {
            (y, y)
        };
        let mut placed = self.in_rows(tree, scroll, rows, &[]);
        sort_keyed(&mut placed, &mut |placed| (reverse_u32(placed.rank), 0));
        placed.into_iter().map(|placed| placed.id).collect()
    }
}

/// From where to where a fragment goes, seen from its top. Lines can stick out of the box of their
/// text, and text without lines knows from an earlier layout how far they do.
fn extent(tree: &FragmentTree, fragment: &Fragment) -> Rows {
    let (mut top, mut bottom) = (0.0_f32, fragment.border_rect.height);
    let has_text = matches!(
        fragment.payload(),
        FragmentPayload::LineRange { .. } | FragmentPayload::EvictedInline { .. }
    );
    if !has_text {
        return (top, bottom);
    }
    bottom = bottom.max(fragment.scroll_overflow(tree).height);
    let lines = tree.lines_for(fragment).iter().map(|line| line.rect);
    for rect in lines.chain([fragment.ink_overflow(tree)]) {
        top = top.min(rect.y);
        bottom = bottom.max(rect.y + rect.height);
    }
    (top, bottom)
}

/// Whether the boxes around a fragment do not clip it, as `point_in_clipping_ancestors` has it.
fn ignores_clips(fragment: &Fragment) -> bool {
    fragment.is_fixed_position()
        || (fragment.offset_root() && fragment.is_positioned() && !fragment.is_body())
}

fn is_vertical(tree: &FragmentTree, boxes: Option<&BoxTree>, fragment: &Fragment) -> bool {
    let style = boxes.and_then(|boxes| boxes.style(fragment.box_id));
    style.is_some_and(|style| style.writing_mode.is_vertical())
        || has_vertical_lines(tree, fragment)
}

fn sorted(a: f32, b: f32) -> Rows {
    (a.min(b), a.max(b))
}

fn intersection(a: Rows, b: Rows) -> Rows {
    (a.0.max(b.0), a.1.min(b.1))
}
