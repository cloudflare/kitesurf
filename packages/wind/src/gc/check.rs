use crate::heap::bits::BitSet;
use crate::heap::{Edges, FLAG_CLEAN, Heap, ObjectKind, Trace, payload_index};
use super::mark::waiting_key;

    waiting: FxHashMap<Value, Vec<Value>>,
impl<'a> Reached<'a> {
    fn new(heap: &'a Heap) -> Self {
        Self {
            heap,
            seen: FxHashSet::default(),
            queue: Vec::new(),
            waiting: FxHashMap::default(),
        }
    }

    fn reach(&mut self, value: Value) {
        let value = waiting_key(value);
    fn settled(&self, key: Value) -> bool {
        let key = waiting_key(key);
        if let Some(id) = key.as_string() {
            return !id.is_gc_managed() || self.seen.contains(&key);
        }
        if let Some(id) = key.as_symbol() {
            return !id.is_gc_managed() || self.seen.contains(&key);
        }
        !key.is_gc_managed() || self.seen.contains(&key)
    }

    fn read_weak_map(&mut self, payload: u32) {
        let heap = self.heap;
        let Some(map) = heap.weak_maps.get_raw(payload) else {
            return;
        };
        for (&key, &value) in &map.entries {
            if self.settled(key) {
                self.reach(value);
            } else {
                self.waiting
                    .entry(waiting_key(key))
                    .or_default()
                    .push(value);
            }
        }
    }

    fn wake(&mut self, value: Value) {
        let Some(woken) = self.waiting.remove(&waiting_key(value)) else {
            return;
        };
        for value in woken {
            self.reach(value);
        }
    }

    fn run(&mut self) {
        while let Some(value) = self.queue.pop() {
            let heap = self.heap;
            if let Some(id) = value.as_object() {
                let header = heap.header(id);
                heap.trace_object(id, &header, self);
                if header.kind == ObjectKind::WeakMap {
                    self.read_weak_map(payload_index(&header));
                }
            } else if let Some(text) = value.as_string().and_then(|id| heap.strings.get(id)) {
                text.trace(self);
            } else if let Some(symbol) = value.as_symbol().and_then(|id| heap.symbol(id)) {
                symbol.trace(self);
            }
            if value.as_object().is_some() || value.as_symbol().is_some() {
                self.wake(value);
            }
        }
    }
}

impl Edges for Reached<'_> {
    fn value(&mut self, value: Value) {
        self.reach(value);
    }

    let mut reached = Reached::new(heap);
    for roots in [
        heap.roots.values(),
        extra_roots,
        heap.keep_during_job.as_slice(),
    ] {
        for &value in roots {
            reached.reach(value);
        }
    }
    reached.run();
}

/// Fails when the collector reaches an object that the gray graph does not cover.
/// WeakRef targets rooted for the export and non-object keys marked with a strong map can make
/// the union larger than what the collector reaches; that direction is safe.
pub(super) fn gray_graph_matches_collector(
    heap: &Heap,
    pins: &[ObjectId],
    strong: &BitSet,
    gray_nodes: &[ObjectId],
) {
    let mut reached = Reached::new(heap);
    for roots in [heap.roots.values(), heap.keep_during_job.as_slice()] {
        for &value in roots {
            reached.reach(value);
    for &pin in pins {
        reached.reach(Value::from_object(pin));
    }
    reached.run();
    let gray: FxHashSet<u32> = gray_nodes.iter().map(|id| id.raw()).collect();
    for &value in &reached.seen {
        let Some(id) = value.as_object() else {
            continue;
        };
        assert!(
            strong.contains(id.raw()) || gray.contains(&id.raw()),
            "collector reaches {id:?} but the gray graph does not"
        );
    }
