// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The graph of objects that no root of this heap reaches, for the cycle collector that decides
//! about references between this heap and V8.

use hashbrown::HashMap;
use rustc_hash::FxBuildHasher;

use crate::heap::bits::BitSet;
use crate::heap::{Heap, ObjectKind};
use crate::value::{ObjectId, Value};

/// Strong-edge snapshot matching `packages/core/src/js/boa_cc_graph.rs::condense`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrayGraphSnapshot {
    /// External pin id mapped to its local node index.
    pub gray_pins: Vec<(u64, usize)>,
    /// Per-node strong edges to unmarked object nodes.
    pub edges: Vec<Vec<usize>>,
    /// Per-node owned V8 host handle values.
    pub owned: Vec<Vec<u64>>,
}

/// Tuple of `(gray_pins, edges, owned)` accepted by the cycle collector's `condense`.
pub type GrayGraphParts = (Vec<(u64, usize)>, Vec<Vec<usize>>, Vec<Vec<u64>>);

impl GrayGraphSnapshot {
    /// Splits the snapshot into the argument tuple accepted by `condense`.
    pub fn into_parts(self) -> GrayGraphParts {
        (self.gray_pins, self.edges, self.owned)
    }
}

impl Heap {
    /// Exports strong edges from `external_roots` that no heap root already marks.
    pub fn export_gray_graph(&self, external_roots: &[ObjectId]) -> GrayGraphSnapshot {
        let mut strong = BitSet::with_len(self.cells.len());
        let mut roots: Vec<Value> = self.roots.values().to_vec();
        roots.extend_from_slice(&self.keep_during_job);
        mark_gray_roots(self, &mut strong, &roots);
        let mut builder = GrayBuilder::new();
        for &pin in external_roots {
            if !self.is_live(pin) || strong.contains(pin.raw()) {
                continue;
            }
            let start = builder.intern(pin);
            builder.gray_pins.push((u64::from(pin.raw()), start));
            builder.drain(self, &strong);
        }
        builder.finish()
    }
}

fn mark_gray_roots(heap: &Heap, marks: &mut BitSet, roots: &[Value]) {
    let mut stack: Vec<ObjectId> = Vec::new();
    for &value in roots {
        if let Some(id) = value.as_object() {
            stack.push(id);
        }
    }
    while let Some(id) = stack.pop() {
        if !marks.insert(id.raw()) {
            continue;
        }
        heap.visit_strong_values(id, &mut |child| {
            if let Some(object) = child.as_object() {
                stack.push(object);
            }
        });
    }
}

struct GrayBuilder {
    index: HashMap<u32, usize, FxBuildHasher>,
    nodes: Vec<ObjectId>,
    edges: Vec<Vec<usize>>,
    owned: Vec<Vec<u64>>,
    stack: Vec<usize>,
    gray_pins: Vec<(u64, usize)>,
}

impl GrayBuilder {
    fn new() -> Self {
        Self {
            index: HashMap::with_hasher(FxBuildHasher),
            nodes: Vec::new(),
            edges: Vec::new(),
            owned: Vec::new(),
            stack: Vec::new(),
            gray_pins: Vec::new(),
        }
    }

    fn intern(&mut self, id: ObjectId) -> usize {
        if let Some(&existing) = self.index.get(&id.raw()) {
            return existing;
        }
        let node = self.nodes.len();
        self.index.insert(id.raw(), node);
        self.nodes.push(id);
        self.edges.push(Vec::new());
        self.owned.push(Vec::new());
        self.stack.push(node);
        node
    }

    fn drain(&mut self, heap: &Heap, strong: &BitSet) {
        while let Some(node) = self.stack.pop() {
            let id = self.nodes[node];
            let header = heap.header(id);
            if header.kind == ObjectKind::Host {
                self.owned[node].push(u64::from(header.host_handle().raw()));
            }
            let mut children: Vec<ObjectId> = Vec::new();
            heap.visit_strong_values(id, &mut |value| {
                if let Some(object) = value.as_object() {
                    children.push(object);
                }
            });
            for child in children {
                if strong.contains(child.raw()) || !heap.is_live(child) {
                    continue;
                }
                let child_node = self.intern(child);
                self.edges[node].push(child_node);
            }
        }
    }

    fn finish(mut self) -> GrayGraphSnapshot {
        for edges in &mut self.edges {
            edges.sort_unstable();
            edges.dedup();
        }
        for owned in &mut self.owned {
            owned.sort_unstable();
            owned.dedup();
        }
        GrayGraphSnapshot {
            gray_pins: self.gray_pins,
            edges: self.edges,
            owned: self.owned,
        }
    }
}
