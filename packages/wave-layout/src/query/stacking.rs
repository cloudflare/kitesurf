// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Stacking-order walk over the fragment tree.

use crate::fragment::{Fragment, FragmentTree};
use crate::sort::{sort_keyed, stable_by};
use crate::FragmentId;

/// Blocks, floats, then inline.
struct FlowOrder([Vec<FragmentId>; 3]);

impl FlowOrder {
    fn slot(&mut self, is_float: bool) -> &mut Vec<FragmentId> {
        &mut self.0[if is_float { 1 } else { 2 }]
    }
    fn extend_into(self, out: &mut Vec<FragmentId>) {
        for part in self.0 {
            out.extend(part);
        }
    }
}

enum ZeroEntry<C> {
    Stack(FragmentId, C),
    Auto(FlowOrder),
}

#[derive(Default)]
struct StackingBuckets<C> {
    neg: Vec<(i32, usize, FragmentId, C)>,
    pos0: Vec<(usize, ZeroEntry<C>)>,
    pos: Vec<(i32, usize, FragmentId, C)>,
}

/// How a stacking-order walk reaches its children and records them.
pub(crate) trait StackingWalk {
    type Context: Copy + Default;
    fn for_children(
        &self,
        tree: &FragmentTree,
        parent: FragmentId,
        _: Self::Context,
        visit: &mut impl FnMut(FragmentId),
    ) {
        for child in tree.children(parent) {
            visit(child);
        }
    }
    fn enter_child(
        &self,
        context: Self::Context,
        _: FragmentId,
        _: &Fragment,
    ) -> (Self::Context, bool) {
        (context, true)
    }
    fn order(&self, counter: usize, _: FragmentId, fragment: &Fragment) -> usize {
        let fallback = (u32::MAX as usize).saturating_add(counter);
        fragment
            .node_id
            .map_or(fallback, |node| node.index() as usize)
    }
    fn splits_flow(&self, _: &Fragment) -> bool {
        false
    }
    fn emit_root(&self, _: Self::Context) -> bool {
        true
    }
}

struct StackingRun<'a, W: StackingWalk> {
    tree: &'a FragmentTree,
    walk: &'a W,
    counter: usize,
    buckets: StackingBuckets<W::Context>,
}

impl<W: StackingWalk> StackingRun<'_, W> {
    fn participants(&mut self, parent: FragmentId, context: W::Context, flow: &mut FlowOrder) {
        if crate::fc::stack_is_low() {
            return;
        }
        let (tree, walk) = (self.tree, self.walk);
        walk.for_children(tree, parent, context, &mut |child| {
            let Some(fragment) = tree.get(child) else {
                return;
            };
            let (child_context, near) = walk.enter_child(context, child, fragment);
            let order = walk.order(self.counter, child, fragment);
            self.counter += 1;
            if fragment.is_stacking_context() {
                let zval = fragment.z_index(tree).unwrap_or(0);
                if zval < 0 {
                    self.buckets.neg.push((zval, order, child, child_context));
                } else if zval > 0 {
                    self.buckets.pos.push((zval, order, child, child_context));
                } else {
                    let entry = ZeroEntry::Stack(child, child_context);
                    self.buckets.pos0.push((order, entry));
                }
            } else {
                let positioned = fragment.is_positioned();
                let split = !positioned && walk.splits_flow(fragment);
                let mut sub = FlowOrder([Vec::new(), Vec::new(), Vec::new()]);
                if positioned {
                    sub.0[0].extend(near.then_some(child));
                } else if split {
                    flow.slot(fragment.is_float()).extend(near.then_some(child));
                } else {
                    flow.0[0].extend(near.then_some(child));
                }
                let use_sub = positioned || split;
                let child_flow = if use_sub { &mut sub } else { &mut *flow };
                if fragment.first_child.is_some() {
                    self.participants(child, child_context, child_flow);
                }
                if positioned && sub.0.iter().any(|part| !part.is_empty()) {
                    self.buckets.pos0.push((order, ZeroEntry::Auto(sub)));
                } else if split {
                    sub.extend_into(flow.slot(fragment.is_float()));
                }
            }
        });
    }
}

pub(crate) fn collect_stacking_order<W: StackingWalk>(
    tree: &FragmentTree,
    walk: &W,
    root: FragmentId,
    context: W::Context,
    out: &mut Vec<FragmentId>,
) {
    if walk.emit_root(context) {
        out.push(root);
    }
    if crate::fc::stack_is_low() {
        return;
    }
    let mut run = StackingRun {
        tree,
        walk,
        counter: 0,
        buckets: StackingBuckets::default(),
    };
    let mut flow = FlowOrder([Vec::new(), Vec::new(), Vec::new()]);
    run.participants(root, context, &mut flow);
    let mut buckets = run.buckets;
    stable_by(&mut buckets.neg, &mut |a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    for (_, _, id, context) in buckets.neg {
        collect_stacking_order(tree, walk, id, context, out);
    }
    flow.extend_into(out);
    sort_keyed(&mut buckets.pos0, &mut |(order, _)| (*order, 0));
    for (_, entry) in buckets.pos0 {
        match entry {
            ZeroEntry::Stack(id, context) => collect_stacking_order(tree, walk, id, context, out),
            ZeroEntry::Auto(flow) => flow.extend_into(out),
        }
    }
    stable_by(&mut buckets.pos, &mut |a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    for (_, _, id, context) in buckets.pos {
        collect_stacking_order(tree, walk, id, context, out);
    }
}

impl StackingWalk for () {
    type Context = ();
}

pub(crate) fn collect_stacking(tree: &FragmentTree, root: FragmentId, out: &mut Vec<FragmentId>) {
    collect_stacking_order(tree, &(), root, (), out);
}
