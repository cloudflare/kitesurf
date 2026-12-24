// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Relayout of a block whose child list or style changed, then one splice into the records.

use style::selector_parser::PseudoElement;
use wave_dom::Document;

use super::dirty::{Marks, BELOW, CHILDREN, DIRTY, TEXT};
use super::flow::resolve_in;
use super::island::{Islands, OldLayout};
use super::kept::Kept;
use super::record::{BlockRecord, NO_RECORD};
use super::shift;
use super::styles::{Role, Styles};
use super::update::{self, Outcome};
use super::walk::{Records, State, Sweep};
use super::width_store::WidthStore;
use crate::fc::inline::LineFinder;
use crate::style_extract::PositionKind;

/// Whether the marks name a root whose children or style changed.
pub(super) fn wanted(marks: &Marks) -> bool {
    let [root] = marks.roots.as_slice() else {
        return false;
    };
    *root != 0
        && !marks.counters
        && marks
            .bytes
            .get(*root as usize)
            .is_some_and(|&byte| byte & (DIRTY | TEXT | CHILDREN) != 0)
}

enum Attempt {
    Done,
    Lift,
}

pub(super) fn apply<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    marks: &Marks,
    layout: OldLayout<'a>,
) -> Outcome {
    match run(records, doc, styles, finder, marks, layout) {
        Ok(()) => Outcome::Covered,
        Err(reason) => Outcome::NotCovered(reason),
    }
}

fn run<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    marks: &Marks,
    layout: OldLayout<'a>,
) -> Result<(), &'static str> {
    check(records, marks)?;
    if marks.roots.len() != 1 {
        return Err("multi");
    }
    let mut root = marks.roots[0];
    for _ in 0..8 {
        match attempt(records, doc, styles, finder, marks, layout, root)? {
            Attempt::Done => return Ok(()),
            Attempt::Lift => {
                let parent = records.blocks.get(root).ok_or("records")?.parent;
                if parent == NO_RECORD {
                    return Err("root");
                }
                root = parent;
            }
        }
    }
    Err("levels")
}

fn check(records: &Records, marks: &Marks) -> Result<(), &'static str> {
    if marks.counters {
        return Err("counters");
    }
    let mut seen = 0u32;
    for (index, &byte) in marks.bytes.iter().enumerate() {
        if byte & !(DIRTY | TEXT | CHILDREN | BELOW) != 0 {
            return Err("marksBits");
        }
        if byte & (DIRTY | TEXT | CHILDREN) != 0 {
            if !marks.roots.contains(&(index as u32)) {
                return Err("marksNonRoot");
            }
            seen += 1;
        }
    }
    if seen as usize != marks.roots.len() {
        return Err("marksRootCount");
    }
    if records.blocks.get(marks.roots[0]).is_none() {
        return Err("records");
    }
    Ok(())
}

fn attempt<'a>(
    records: &mut Records,
    doc: &'a Document,
    styles: &mut Styles<'a>,
    finder: &mut LineFinder<'a>,
    marks: &Marks,
    layout: OldLayout<'a>,
    root: u32,
) -> Result<Attempt, &'static str> {
    let block = *records.blocks.get(root).ok_or("records")?;
    if block.parent == NO_RECORD {
        return Err("root");
    }
    let el = doc.element(block.node).ok_or("block")?;
    if update::needs_flat(doc, block.node, el) {
        return Err("flat");
    }
    let style = styles.of(el).ok_or("block")?;
    if matches!(
        styles.get(style).style.position,
        PositionKind::Absolute | PositionKind::Fixed
    ) {
        return Err("positioned");
    }
    let parent = if styles.get(style).role == Role::Island {
        Some(update::flow_parent(doc, styles, records, block.parent)?)
    } else {
        None
    };
    let used = match parent {
        Some(parent) => resolve_in(
            &styles.get(style).style,
            parent.width.max(0.0),
            parent.height,
            parent.dir,
            parent.align,
        ),
        None => update::content_width(doc, styles, records, root, &block)?.1,
    };
    if parent.is_some() {
        update::check_island(styles, &block, style, &used)?;
    } else {
        update::check_block(styles, &block, style, &used)?;
    }
    update::check_style(doc, styles, block.node, style)?;
    if styles.pseudo(block.node, PseudoElement::Before).is_some()
        || styles.pseudo(block.node, PseudoElement::After).is_some()
    {
        return Err("generated");
    }
    update::check_ancestors(doc, styles, block.node)?;
    let old_end = block.end;
    let local_old = records.extract(root..old_end)?;
    let local_marks = marks.local(root, old_end);
    let mut kept = Kept::default();
    kept.start(local_old, finder.text.fonts.generation());
    let mut scratch = Records::default();
    let mut islands = Islands::new(layout);
    let mut state = State::default();
    let mut store = WidthStore::default();
    let mut sweep = Sweep::new(
        doc,
        styles,
        finder,
        &mut islands,
        &mut scratch,
        &mut state,
        &mut store,
    );
    sweep.kept = Some(&mut kept);
    sweep.marks = Some(&local_marks);
    let failed = match parent {
        Some(parent) => sweep
            .island_subtree(block.node, style, used, parent)
            .is_err(),
        None => sweep.subtree(block.node, style, used).is_err(),
    };
    if failed {
        return Err("subtree");
    }
    let mut new_root = *scratch.blocks.get(0).ok_or("subtree")?;
    if new_root.end != scratch.blocks.len() {
        return Err("subtree");
    }
    new_root.x = block.x;
    new_root.y = block.y;
    if let Some(slot) = scratch.blocks.get_mut(0) {
        *slot = new_root;
    }
    let same = |a: f32, b: f32| a.to_bits() == b.to_bits();
    if !same(new_root.width, block.width)
        || !same(new_root.margin_top, block.margin_top)
        || new_root.flags != block.flags
        || new_root.key != block.key
    {
        return Ok(Attempt::Lift);
    }
    let moved = !same(new_root.height, block.height)
        || !same(new_root.margin_bottom, block.margin_bottom)
        || !same(new_root.first_baseline, block.first_baseline)
        || !same(new_root.last_baseline, block.last_baseline)
        || !same(new_root.reach_top, block.reach_top)
        || !same(new_root.reach_bottom, block.reach_bottom);
    let patches = if moved {
        if block.parent == NO_RECORD {
            return Err("root");
        }
        Some(shift::propagate_block(
            records, doc, styles, root, &new_root,
        )?)
    } else {
        None
    };
    if let Some(patches) = patches {
        update::write_patches(records, patches);
    }
    records.splice(root..old_end, scratch)?;
    Ok(Attempt::Done)
}
