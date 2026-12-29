use crate::heap::{Heap, ObjHeader, ObjectKind, payload_index};
use super::mark::waiting_key;

        // A live WeakRef target can come back without a bridge touch point, so treat it as
        // a root for this export only.
        roots.extend(
            self.weak_refs
                .iter_live()
        );
        let ephemerons = !self.weak_maps.is_empty();
        let mut strong_maps = Vec::new();
        mark_gray_roots(self, &mut strong, &roots, &mut strong_maps, ephemerons);
        if ephemerons {
            builder.seed_strong_maps(self, &strong, &strong_maps);
        }
            builder.drain(self, &strong, ephemerons);
        #[cfg(test)]
        let gray_nodes = builder.nodes.clone();
        let snapshot = builder.finish();
        #[cfg(test)]
        super::check::gray_graph_matches_collector(self, external_roots, &strong, &gray_nodes);
        snapshot
fn mark_gray_roots(
    heap: &Heap,
    marks: &mut BitSet,
    roots: &[Value],
    strong_maps: &mut Vec<ObjectId>,
    ephemerons: bool,
) {
    let mut waiting: FxHashMap<Value, Vec<Value>> = FxHashMap::default();
        let header = heap.header(id);
        if ephemerons && header.kind == ObjectKind::WeakMap {
            strong_maps.push(id);
            mark_strong_entries(heap, &header, marks, &mut waiting, &mut stack);
        }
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
    pending: FxHashMap<u32, Vec<(ObjectId, ObjectId)>>,
            pending: FxHashMap::default(),
    /// Queues the entries of strong maps whose key is not known yet.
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

    fn drain(&mut self, heap: &Heap, strong: &BitSet, ephemerons: bool) {
            if ephemerons {
                if header.kind == ObjectKind::WeakMap {
                    self.add_map_entries(heap, strong, node, &header);
                }
                self.wake_pending(heap, strong, node);
            }
            crate::cold_sort::cold_sort_indices(edges, &mut |left, right| left.cmp(&right));
            crate::cold_sort::cold_sort_u64(owned);
