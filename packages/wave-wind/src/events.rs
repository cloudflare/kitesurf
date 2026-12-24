// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Native Rust rare-arena EventTarget listener storage and capture/target/bubble dispatch.
//! Untouched nodes pay 0 bytes; nodes with listeners get a slot index in their reflector's aux_u32
//! plus a 32-bit event-category bitmask so bubbling skips listener-free ancestors in O(1).

use rustc_hash::FxHashMap;
use wave_dom::{Document, NodeId};
use wind::error::JsError;
use wind::host::HostHooks;
use wind::Atom;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

/// Event target identity: either a Wave DOM node, Window (0), or a standalone EventTarget object.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TargetKey {
    Window,
    Node(NodeId),
    Object(ObjectId),
}

#[derive(Clone, Copy, Debug)]
pub struct Listener {
    pub event_type: Atom,
    pub callback: Value,
    pub capture: bool,
    pub once: bool,
    pub passive: bool,
}

#[derive(Default)]
pub struct ListenerBucket {
    pub mask: u32,
    pub entries: Vec<Listener>,
}

/// Rare-arena event listener registry.
#[derive(Default)]
pub struct EventRegistry {
    /// TargetKey -> 1-based slot index into `buckets` (0 = no listeners).
    target_to_slot: FxHashMap<TargetKey, u32>,
    /// Inline `on*` event handler properties per target: `(TargetKey, event_atom) -> Value`.
    inline_handlers: FxHashMap<(TargetKey, Atom), Value>,
    buckets: Vec<ListenerBucket>,
    /// Dense per-node-index slot cache: `(raw NodeId, 1-based slot)`.
    node_slots: Vec<(u32, u32)>,
    /// Dense bitset indexed by `NodeId::index()`; a set bit means that node index has a
    /// non-empty listener bucket, so `has_listeners` for nodes is a single bit test.
    has_listener_bits: Vec<u64>,
    /// Number of buckets that currently hold at least one listener.
    live_buckets: usize,
    /// Currently dispatched event (for `window.event`).
    pub current_event: Value,
}

/// Maps common event type names to a fast 32-bit category mask so capture/bubble skips nodes
/// that have no matching listeners without scanning their listener Vec.
#[inline]
pub fn event_category_bit(event_type: &str) -> u32 {
    match event_type {
        "click" | "dblclick" | "auxclick" | "contextmenu" => 1 << 0,
        "mousedown" | "mouseup" | "mousemove" | "mouseover" | "mouseout" | "mouseenter"
        | "mouseleave" => 1 << 1,
        "keydown" | "keyup" | "keypress" => 1 << 2,
        "input" | "beforeinput" | "change" => 1 << 3,
        "focus" | "blur" | "focusin" | "focusout" => 1 << 4,
        "submit" | "reset" => 1 << 5,
        "pointerdown" | "pointerup" | "pointermove" | "pointerover" | "pointerout"
        | "pointerenter" | "pointerleave" | "pointercancel" => 1 << 6,
        "touchstart" | "touchend" | "touchmove" | "touchcancel" => 1 << 7,
        "scroll" | "wheel" | "resize" => 1 << 8,
        "load" | "DOMContentLoaded" | "readystatechange" | "error" => 1 << 9,
        "hashchange" | "popstate" | "message" | "storage" => 1 << 10,
        "animationstart" | "animationend" | "transitionend" => 1 << 11,
        _ => 1 << 31,
    }
}

impl EventRegistry {
    #[inline]
    fn node_has_bit(&self, index: u32) -> bool {
        let idx = index as usize;
        self.has_listener_bits
            .get(idx >> 6)
            .is_some_and(|&word| word & (1u64 << (idx & 63)) != 0)
    }

    #[inline]
    fn set_node_bit(&mut self, index: u32) {
        let idx = index as usize;
        let word = idx >> 6;
        if self.has_listener_bits.len() <= word {
            self.has_listener_bits.resize(word + 1, 0);
        }
        self.has_listener_bits[word] |= 1u64 << (idx & 63);
    }

    /// Recomputes the node-index bit after a bucket empties, because stale generations of the
    /// same arena index may still hold listeners.
    fn refresh_node_bit(&mut self, index: u32) {
        let any = self.target_to_slot.iter().any(|(key, &slot)| {
            slot != 0
                && matches!(key, TargetKey::Node(node) if node.index() == index)
                && self
                    .buckets
                    .get((slot - 1) as usize)
                    .is_some_and(|b| !b.entries.is_empty())
        });
        if any {
            self.set_node_bit(index);
        } else {
            let idx = index as usize;
            if let Some(word) = self.has_listener_bits.get_mut(idx >> 6) {
                *word &= !(1u64 << (idx & 63));
            }
        }
    }

    #[inline]
    fn node_slot(&self, node: NodeId) -> Option<u32> {
        let idx = node.index() as usize;
        match self.node_slots.get(idx) {
            Some(&(raw, slot)) if slot != 0 && raw == node.raw() => Some(slot),
            _ => None,
        }
    }

    #[inline]
    fn slot_of(&self, key: TargetKey) -> Option<u32> {
        match key {
            TargetKey::Node(node) => {
                if let Some(slot) = self.node_slot(node) {
                    return Some(slot);
                }
                if !self.node_has_bit(node.index()) {
                    return None;
                }
                self.target_to_slot.get(&key).copied()
            }
            _ => self.target_to_slot.get(&key).copied(),
        }
    }

    #[inline]
    fn record_node_slot(&mut self, node: NodeId, slot: u32) {
        let idx = node.index() as usize;
        if idx >= self.node_slots.len() {
            self.node_slots.resize(idx + 1, (0, 0));
        }
        self.node_slots[idx] = (node.raw(), slot);
    }

    pub fn listener_node_count(&self) -> usize {
        self.target_to_slot.len()
    }

    #[inline]
    pub fn has_node_listeners(&self, node: NodeId) -> bool {
        self.node_has_bit(node.index())
    }

    pub fn has_listeners(&self, key: TargetKey) -> bool {
        match key {
            TargetKey::Node(node) => self.has_node_listeners(node),
            _ => self
                .target_to_slot
                .get(&key)
                .and_then(|&slot| self.buckets.get((slot - 1) as usize))
                .is_some_and(|b| !b.entries.is_empty()),
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_buckets == 0 && self.inline_handlers.is_empty()
    }

    #[inline]
    pub fn has_any_listeners(&self) -> bool {
        !self.is_empty()
    }

    /// Iterates only nodes that currently have at least one registered event listener.
    pub fn listener_node_ids(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.target_to_slot.iter().filter_map(|(key, &slot)| {
            if let TargetKey::Node(node) = *key
                && slot != 0
                && self
                    .buckets
                    .get((slot - 1) as usize)
                    .is_some_and(|b| !b.entries.is_empty())
            {
                Some(node)
            } else {
                None
            }
        })
    }

    pub fn visit_roots(&self, visit: &mut dyn FnMut(Value)) {
        if self.current_event.is_object() {
            visit(self.current_event);
        }
        for bucket in &self.buckets {
            for l in &bucket.entries {
                visit(l.callback);
            }
        }
        for &v in self.inline_handlers.values() {
            if v.is_object() {
                visit(v);
            }
        }
    }

    /// Adds an event listener; returns the 1-based slot id (for caching in `DomNode::aux_u32`).
    #[allow(clippy::too_many_arguments)]
    pub fn add_listener(
        &mut self,
        key: TargetKey,
        event_type: Atom,
        type_str: &str,
        callback: Value,
        capture: bool,
        once: bool,
        passive: bool,
    ) -> u32 {
        let bit = event_category_bit(type_str);
        let slot = if let Some(slot) = self
            .slot_of(key)
            .or_else(|| self.target_to_slot.get(&key).copied())
        {
            slot
        } else {
            self.buckets.push(ListenerBucket::default());
            let slot = self.buckets.len() as u32;
            self.target_to_slot.insert(key, slot);
            if let TargetKey::Node(node) = key {
                self.record_node_slot(node, slot);
            }
            slot
        };
        let bucket = &mut self.buckets[(slot - 1) as usize];
        let was_empty = bucket.entries.is_empty();
        // Spec deduplication: same (type, callback, capture) is ignored.
        if !bucket
            .entries
            .iter()
            .any(|l| l.event_type == event_type && l.callback == callback && l.capture == capture)
        {
            bucket.mask |= bit;
            bucket.entries.push(Listener {
                event_type,
                callback,
                capture,
                once,
                passive,
            });
        }
        let now_empty = bucket.entries.is_empty();
        if was_empty && !now_empty {
            self.live_buckets += 1;
            if let TargetKey::Node(node) = key {
                self.set_node_bit(node.index());
            }
        }
        slot
    }

    pub fn remove_listener(
        &mut self,
        key: TargetKey,
        event_type: Atom,
        callback: Value,
        capture: bool,
    ) -> bool {
        let Some(slot) = self
            .slot_of(key)
            .or_else(|| self.target_to_slot.get(&key).copied())
        else {
            return false;
        };
        let bucket = &mut self.buckets[(slot - 1) as usize];
        let before = bucket.entries.len();
        if before == 0 {
            return false;
        }
        bucket.entries.retain(|l| {
            !(l.event_type == event_type && l.callback == callback && l.capture == capture)
        });
        let after = bucket.entries.len();
        if after == before {
            return false;
        }
        if after == 0 {
            bucket.mask = 0;
            self.live_buckets = self.live_buckets.saturating_sub(1);
            if let TargetKey::Node(node) = key {
                self.refresh_node_bit(node.index());
            }
        }
        true
    }

    /// Removes every listener and inline handler registered on `node`.
    pub fn remove_all_for_node(&mut self, node: NodeId) {
        let key = TargetKey::Node(node);
        let slot = self
            .slot_of(key)
            .or_else(|| self.target_to_slot.get(&key).copied());
        if let Some(slot) = slot {
            let bucket = &mut self.buckets[(slot - 1) as usize];
            if !bucket.entries.is_empty() {
                bucket.entries.clear();
                bucket.mask = 0;
                self.live_buckets = self.live_buckets.saturating_sub(1);
            }
        }
        self.target_to_slot.remove(&key);
        let idx = node.index() as usize;
        if let Some(entry) = self.node_slots.get_mut(idx)
            && entry.0 == node.raw()
        {
            *entry = (0, 0);
        }
        self.inline_handlers.retain(|(target, _), _| *target != key);
        self.refresh_node_bit(node.index());
    }

    /// Drops all listeners, inline handlers and cached dispatch state.
    pub fn clear(&mut self) {
        self.target_to_slot.clear();
        self.inline_handlers.clear();
        self.buckets.clear();
        self.node_slots.clear();
        self.has_listener_bits.clear();
        self.live_buckets = 0;
        self.current_event = Value::UNDEFINED;
    }

    pub fn set_inline_handler(&mut self, key: TargetKey, event_type: Atom, handler: Value) {
        if handler.is_object() {
            self.inline_handlers.insert((key, event_type), handler);
        } else {
            self.inline_handlers.remove(&(key, event_type));
        }
    }

    pub fn get_inline_handler(&self, key: TargetKey, event_type: Atom) -> Value {
        self.inline_handlers
            .get(&(key, event_type))
            .copied()
            .unwrap_or(Value::NULL)
    }

    /// Collects matching listeners for a target & phase, removing `once` listeners.
    pub fn take_matching(
        &mut self,
        key: TargetKey,
        event_type: Atom,
        cat_bit: u32,
        capture_phase: bool,
        at_target: bool,
    ) -> Vec<Value> {
        let mut out = Vec::new();
        let mut emptied = false;
        if let Some(slot) = self.slot_of(key) {
            let bucket = &mut self.buckets[(slot - 1) as usize];
            if !bucket.entries.is_empty() && bucket.mask & cat_bit != 0 {
                collect_matching(bucket, event_type, capture_phase, at_target, &mut out);
                if bucket.entries.is_empty() {
                    bucket.mask = 0;
                    emptied = true;
                }
            }
        }
        if emptied {
            self.live_buckets = self.live_buckets.saturating_sub(1);
            if let TargetKey::Node(node) = key {
                self.refresh_node_bit(node.index());
            }
        }
        if (!capture_phase || at_target)
            && !self.inline_handlers.is_empty()
            && let Some(&h) = self.inline_handlers.get(&(key, event_type))
            && h.is_object()
        {
            out.push(h);
        }
        out
    }

    /// Builds the DOM propagation path from `target` up to `Document` and `Window`.
    pub fn build_path(doc: &Document, target: TargetKey) -> Vec<TargetKey> {
        let mut path = Vec::with_capacity(16);
        match target {
            TargetKey::Window => {
                path.push(TargetKey::Window);
            }
            TargetKey::Object(id) => {
                path.push(TargetKey::Object(id));
            }
            TargetKey::Node(start) => {
                let mut cur = Some(start);
                let mut reached_root = false;
                let doc_root = doc.root();
                while let Some(node) = cur {
                    if node == doc_root {
                        reached_root = true;
                    }
                    path.push(TargetKey::Node(node));
                    cur = doc.links(node).and_then(|l| l.parent);
                }
                if reached_root {
                    path.push(TargetKey::Window);
                }
            }
        }
        path
    }
}

/// Appends callbacks of listeners matching `event_type` in the given phase, removing `once` ones.
fn collect_matching(
    bucket: &mut ListenerBucket,
    event_type: Atom,
    capture_phase: bool,
    at_target: bool,
    out: &mut Vec<Value>,
) {
    let mut i = 0;
    while i < bucket.entries.len() {
        let l = bucket.entries[i];
        let phase_ok = at_target || l.capture == capture_phase;
        if l.event_type == event_type && phase_ok {
            out.push(l.callback);
            if l.once {
                bucket.entries.remove(i);
                continue;
            }
        }
        i += 1;
    }
}

/// Invokes a listener (either a callable function or an `{ handleEvent(e) }` object).
pub fn invoke_listener(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    listener: Value,
    current_target: Value,
    event: Value,
) -> Result<Value, JsError> {
    if wind::vm::is_callable(vm, listener) {
        return vm.call_value(listener, current_target, &[event], host);
    }
    if listener.is_object() {
        let atom = vm.intern("handleEvent");
        let handler = wind::vm::get_property(vm, host, listener, atom)?;
        if wind::vm::is_callable(vm, handler) {
            return vm.call_value(handler, listener, &[event], host);
        }
    }
    Ok(Value::UNDEFINED)
}
