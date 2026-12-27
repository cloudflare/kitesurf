// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The graph of objects that no root of this heap reaches, for the cycle collector that decides
//! about references between this heap and V8.

use hashbrown::HashMap;
use rustc_hash::{FxBuildHasher, FxHashMap};

use crate::heap::bits::BitSet;
use crate::heap::{Heap, ObjHeader, ObjectKind, payload_index};
use crate::value::{ObjectId, Value};

use super::mark::waiting_key;

/// Strong-edge snapshot matching `packages/core/src/js/wind_cc.rs::condense`.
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
    #[optimize(size)]
    pub fn export_gray_graph(&self, external_roots: &[ObjectId]) -> GrayGraphSnapshot {
        let mut strong = BitSet::with_len(self.cells.len());
        let mut roots: Vec<Value> = self.roots.values().to_vec();
        roots.extend_from_slice(&self.keep_during_job);
        // A live WeakRef target can come back without a bridge touch point, so treat it as
        // a root for this export only.
        roots.extend(
            self.weak_refs
                .iter_live()
                .filter_map(|(_, data)| data.target)
                .filter(|target| target.as_object().is_none_or(|id| self.is_live(id))),
        );
        let ephemerons = !self.weak_maps.is_empty();
        let mut strong_maps = Vec::new();
        mark_gray_roots(self, &mut strong, &roots, &mut strong_maps, ephemerons);
        let mut builder = GrayBuilder::new();
        if ephemerons {
            builder.seed_strong_maps(self, &strong, &strong_maps);
        }
        for &pin in external_roots {
            if !self.is_live(pin) || strong.contains(pin.raw()) {
                continue;
            }
            let start = builder.intern(pin);
            builder.gray_pins.push((u64::from(pin.raw()), start));
            builder.drain(self, &strong, ephemerons);
        }
        #[cfg(test)]
        let gray_nodes = builder.nodes.clone();
        let snapshot = builder.finish();
        #[cfg(test)]
        super::check::gray_graph_matches_collector(self, external_roots, &strong, &gray_nodes);
        snapshot
    }
}

#[optimize(size)]
fn mark_gray_roots(
    heap: &Heap,
    marks: &mut BitSet,
    roots: &[Value],
    strong_maps: &mut Vec<ObjectId>,
    ephemerons: bool,
) {
    let mut stack: Vec<ObjectId> = Vec::new();
    let mut waiting: FxHashMap<Value, Vec<Value>> = FxHashMap::default();
    for &value in roots {
        if let Some(id) = value.as_object() {
            stack.push(id);
        }
    }
    while let Some(id) = stack.pop() {
        if !marks.insert(id.raw()) {
            continue;
        }
        let header = heap.header(id);
        if ephemerons && header.kind == ObjectKind::WeakMap {
            strong_maps.push(id);
            mark_strong_entries(heap, &header, marks, &mut waiting, &mut stack);
        }
        heap.visit_strong_values(id, &mut |child| {
            if let Some(object) = child.as_object() {
                stack.push(object);
            }
        });
        let key = waiting_key(Value::from_object(id));
        if let Some(values) = waiting.remove(&key) {
            for value in values {
                if let Some(object) = value.as_object() {
                    stack.push(object);
                }
            }
        }
    }
}

/// Marks the values of a strong map whose key is strong, or whose key is not an object.
/// A key that is not an object is treated as strong while the map is strong, which is safe.
#[optimize(size)]
fn mark_strong_entries(
    heap: &Heap,
    header: &ObjHeader,
    marks: &BitSet,
    waiting: &mut FxHashMap<Value, Vec<Value>>,
    stack: &mut Vec<ObjectId>,
) {
    let raw = payload_index(header);
    let Some(data) = heap.weak_maps.get_raw(raw) else {
        return;
    };
    for (&key, &value) in &data.entries {
        let Some(value_id) = value.as_object() else {
            continue;
        };
        let Some(key_id) = key.as_object() else {
            stack.push(value_id);
            continue;
        };
        if marks.contains(key_id.raw()) {
            stack.push(value_id);
        } else {
            waiting.entry(waiting_key(key)).or_default().push(value);
        }
    }
}

struct GrayBuilder {
    index: HashMap<u32, usize, FxBuildHasher>,
    nodes: Vec<ObjectId>,
    edges: Vec<Vec<usize>>,
    owned: Vec<Vec<u64>>,
    stack: Vec<usize>,
    gray_pins: Vec<(u64, usize)>,
    pending: FxHashMap<u32, Vec<(ObjectId, ObjectId)>>,
}

impl GrayBuilder {
    #[optimize(size)]
    fn new() -> Self {
        Self {
            index: HashMap::with_hasher(FxBuildHasher),
            nodes: Vec::new(),
            edges: Vec::new(),
            owned: Vec::new(),
            stack: Vec::new(),
            gray_pins: Vec::new(),
            pending: FxHashMap::default(),
        }
    }

    #[optimize(size)]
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

    /// Queues the entries of strong maps whose key is not known yet.
    #[optimize(size)]
    fn seed_strong_maps(&mut self, heap: &Heap, strong: &BitSet, maps: &[ObjectId]) {
        for &map in maps {
            let header = heap.header(map);
            let raw = payload_index(&header);
            let Some(data) = heap.weak_maps.get_raw(raw) else {
                continue;
            };
            for (&key, &value) in &data.entries {
                let Some(value_id) = value.as_object() else {
                    continue;
                };
                if strong.contains(value_id.raw()) || !heap.is_live(value_id) {
                    continue;
                }
                let Some(key_id) = key.as_object() else {
                    continue;
                };
                if strong.contains(key_id.raw()) {
                    continue;
                }
                self.wait_or_edge(heap, strong, map, key_id, value_id);
            }
        }
    }

    #[optimize(size)]
    fn wait_or_edge(
        &mut self,
        heap: &Heap,
        strong: &BitSet,
        map: ObjectId,
        key: ObjectId,
        value: ObjectId,
    ) {
        if strong.contains(value.raw()) || !heap.is_live(value) {
            return;
        }
        if let Some(&key_node) = self.index.get(&key.raw()) {
            let value_node = self.intern(value);
            self.edges[key_node].push(value_node);
            if let Some(&map_node) = self.index.get(&map.raw()) {
                self.edges[map_node].push(value_node);
            }
        } else {
            self.pending
                .entry(key.raw())
                .or_default()
                .push((map, value));
        }
    }

    /// Adds the ephemeron edges of a gray map, holding entries whose object key is not known.
    #[optimize(size)]
    fn add_map_entries(&mut self, heap: &Heap, strong: &BitSet, node: usize, header: &ObjHeader) {
        let map = self.nodes[node];
        let raw = payload_index(header);
        let Some(data) = heap.weak_maps.get_raw(raw) else {
            return;
        };
        for (&key, &value) in &data.entries {
            let Some(value_id) = value.as_object() else {
                continue;
            };
            if strong.contains(value_id.raw()) || !heap.is_live(value_id) {
                continue;
            }
            let Some(key_id) = key.as_object() else {
                let value_node = self.intern(value_id);
                self.edges[node].push(value_node);
                continue;
            };
            if strong.contains(key_id.raw()) {
                let value_node = self.intern(value_id);
                self.edges[node].push(value_node);
            } else if self.index.contains_key(&key_id.raw()) {
                // With both gray, either parent keeps the value. That holds it longer than the
                // collector would while only one is alive, which is safe.
                let value_node = self.intern(value_id);
                if let Some(&key_node) = self.index.get(&key_id.raw()) {
                    self.edges[key_node].push(value_node);
                }
                self.edges[node].push(value_node);
            } else {
                self.pending
                    .entry(key_id.raw())
                    .or_default()
                    .push((map, value_id));
            }
        }
    }

    /// Adds edges for entries that waited for this key to become gray.
    #[optimize(size)]
    fn wake_pending(&mut self, heap: &Heap, strong: &BitSet, node: usize) {
        let key = self.nodes[node];
        let Some(entries) = self.pending.remove(&key.raw()) else {
            return;
        };
        for (map, value) in entries {
            if strong.contains(value.raw()) || !heap.is_live(value) {
                continue;
            }
            let value_node = self.intern(value);
            self.edges[node].push(value_node);
            if let Some(&map_node) = self.index.get(&map.raw()) {
                self.edges[map_node].push(value_node);
            }
        }
    }

    #[optimize(size)]
    fn drain(&mut self, heap: &Heap, strong: &BitSet, ephemerons: bool) {
        while let Some(node) = self.stack.pop() {
            let id = self.nodes[node];
            let header = heap.header(id);
            if header.kind == ObjectKind::Host {
                self.owned[node].push(u64::from(header.host_handle().raw()));
            }
            if ephemerons {
                if header.kind == ObjectKind::WeakMap {
                    self.add_map_entries(heap, strong, node, &header);
                }
                self.wake_pending(heap, strong, node);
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

    #[optimize(size)]
    fn finish(mut self) -> GrayGraphSnapshot {
        for edges in &mut self.edges {
            crate::cold_sort::cold_sort_indices(edges, &mut |left, right| left.cmp(&right));
            edges.dedup();
        }
        for owned in &mut self.owned {
            crate::cold_sort::cold_sort_u64(owned);
            owned.dedup();
        }
        GrayGraphSnapshot {
            gray_pins: self.gray_pins,
            edges: self.edges,
            owned: self.owned,
        }
    }
}
