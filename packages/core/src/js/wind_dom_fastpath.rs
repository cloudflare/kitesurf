// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure Wind DOM fast-path binding, special-node marking, hit/miss stats, and direct reads.
//! Node data comes from the bound `FastPathSource`; uncertain state returns `None` for fallback.
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};

use wind::Heap;
use wind::host::HostHandle;
use wind::value::Value;
use wind::vm::Vm;

const OP_GET_ATTRIBUTE: u8 = 0;
const OP_HAS_ATTRIBUTE: u8 = 1;
const OP_TAG_NAME: u8 = 2;
const OP_NODE_NAME: u8 = 3;
const OP_NODE_TYPE: u8 = 4;
const OP_ID: u8 = 5;
const OP_CLASS_NAME: u8 = 6;
const OP_CONTAINS: u8 = 7;
const OP_PARENT_NODE: u8 = 8;
const OP_PARENT_ELEMENT: u8 = 9;
const OP_FIRST_CHILD: u8 = 10;
const OP_LAST_CHILD: u8 = 11;
const OP_NEXT_SIBLING: u8 = 12;
const OP_PREV_SIBLING: u8 = 13;
const OP_NEXT_ELEM_SIBLING: u8 = 14;
const OP_PREV_ELEM_SIBLING: u8 = 15;
// Bit 16 is childNodes: dep-only (no fast op), watched by the shim so
// a patched childNodes getter deopts the sibling/child ops above.
const OP_QUERY_SELECTOR: u8 = 17;
const OP_QUERY_SELECTOR_ALL: u8 = 18;
const OP_MATCHES: u8 = 19;
const OP_CLOSEST: u8 = 20;
const OP_DOC_GET_ELEMENT_BY_ID: u8 = 21;
const OP_DOC_QUERY_SELECTOR: u8 = 22;
const OP_DOC_QUERY_SELECTOR_ALL: u8 = 23;
const OP_DOC_BODY: u8 = 24;
const OP_DOC_HEAD: u8 = 25;
const OP_TEXT_CONTENT: u8 = 26;
const OP_COUNT: usize = 27;

// The document brands as this id and takes only the OP_DOC_* ops;
// every node op bails on it.
const DOCUMENT_NID: u32 = 0;

/// A minted node wrapper with the peek results that came with it.
pub struct WrappedNode {
    /// The Wind host object for the node.
    pub value: Value,
    /// True when minting called the JS wrapper and may have run page code.
    pub ran_js: bool,
    /// Verified main-document element id, when peek proved it purely.
    pub brand: Option<i32>,
    /// Bits of node keys shadowed on the wrapper; 0 means none known.
    pub shadow_mask: u32,
}

/// Maps a host handle to its node id, or a negative verdict for a non-node.
/// Reads return `None` when the source cannot answer certainly.
pub trait FastPathSource {
    /// Returns the node id branded by `handle`, or a negative non-node verdict.
    fn brand(&mut self, vm: &mut Vm, handle: HostHandle) -> i32;
    /// Revalidates `op` and returns the deopt mask for its watched properties.
    fn revalidate(&mut self, _vm: &mut Vm, _op: u8) -> u32 {
        0
    }
    /// Returns the DOM node type, or `None` when the node is gone.
    fn node_type(&self, node: u32) -> Option<u8>;
    /// Returns the tag or node name already formatted for the node's namespace.
    fn node_name(&self, node: u32) -> Option<String>;
    /// Returns the attribute value: `Some(None)` when absent, `None` for a non-element.
    fn attribute(&self, node: u32, name: &str) -> Option<Option<String>>;
    /// Returns the text content: `Some(None)` for null, `None` when the node is gone.
    fn text(&self, node: u32) -> Option<Option<String>>;
    /// Returns the parent id: `Some(None)` for no parent, `None` when the node is gone.
    fn parent(&self, node: u32) -> Option<Option<u32>>;
    /// Returns the first child id: `Some(None)` for no child, `None` when the node is gone.
    fn first_child(&self, node: u32) -> Option<Option<u32>>;
    /// Returns the last child id: `Some(None)` for no child, `None` when the node is gone.
    fn last_child(&self, node: u32) -> Option<Option<u32>>;
    /// Returns the next sibling id: `Some(None)` for none, `None` when the node is gone.
    fn next_sibling(&self, node: u32) -> Option<Option<u32>>;
    /// Returns the previous sibling id: `Some(None)` for none, `None` when the node is gone.
    fn previous_sibling(&self, node: u32) -> Option<Option<u32>>;
    /// Mints the Wind host object for `node`; override to preserve wrapper identity.
    fn wrap_node(&mut self, vm: &mut Vm, node: u32) -> Option<WrappedNode> {
        Some(WrappedNode {
            value: vm.alloc_host_object(HostHandle::new(node), false),
            ran_js: false,
            brand: None,
            shadow_mask: 0,
        })
    }
}

const SHADOW_CACHE_LEN: usize = 64;
const NODE_KEY_MASK: u32 = ((1 << 21) - 1) | (1 << 26);

// `epoch` 0 marks an empty entry; real epochs start at 1.
#[derive(Clone, Copy)]
struct ShadowEntry {
    realm: usize,
    slot: u32,
    epoch: u64,
    cleared: u32,
}

const EMPTY_SHADOW: ShadowEntry = ShadowEntry {
    realm: 0,
    slot: 0,
    epoch: 0,
    cleared: 0,
};

thread_local! {
    static BINDING: RefCell<Option<Box<dyn FastPathSource>>> = const { RefCell::new(None) };
    static DEOPT_MASK: Cell<u32> = const { Cell::new(0) };
    // Advanced whenever host code may have run; an op is trusted only in the
    // epoch it was last revalidated in; 0 = never.
    static EPOCH: Cell<u64> = const { Cell::new(1) };
    static OP_EPOCH: RefCell<[u64; OP_COUNT]> = const { RefCell::new([0; OP_COUNT]) };
    static SHADOW_CACHE: RefCell<[ShadowEntry; SHADOW_CACHE_LEN]> =
        const { RefCell::new([EMPTY_SHADOW; SHADOW_CACHE_LEN]) };
    static SPECIAL: RefCell<HashSet<u32>> = RefCell::new(HashSet::new());
    static NID_BY_HANDLE: RefCell<HashMap<(usize, u32), i32>> = RefCell::new(HashMap::new());
    static CURRENT_REALM: Cell<usize> = const { Cell::new(0) };
    static STAT_HITS: Cell<u64> = const { Cell::new(0) };
    static STAT_HITS_BY_OP: RefCell<[u64; OP_COUNT]> = const { RefCell::new([0; OP_COUNT]) };
    static STAT_BRANDS: Cell<u64> = const { Cell::new(0) };
    static STAT_REVALIDATIONS: Cell<u64> = const { Cell::new(0) };
    static STAT_FALLBACKS: Cell<u64> = const { Cell::new(0) };
    static STAT_PEEKS: Cell<u64> = const { Cell::new(0) };
    static STAT_SHADOWS: Cell<u64> = const { Cell::new(0) };
    static STAT_WRAPPERS: Cell<u64> = const { Cell::new(0) };
    static STAT_V8_TO_WIND: Cell<u64> = const { Cell::new(0) };
    static HAS_BRANDS: Cell<bool> = const { Cell::new(false) };
}

/// Takes the bound source out of BINDING and restores it unless a new source was bound.
struct BindingGuard {
    source: Option<Box<dyn FastPathSource>>,
}

impl BindingGuard {
    fn take() -> Self {
        Self {
            source: BINDING.with(|binding| binding.borrow_mut().take()),
        }
    }
}

impl Drop for BindingGuard {
    fn drop(&mut self) {
        let Some(source) = self.source.take() else {
            return;
        };
        BINDING.with(|binding| {
            let mut slot = binding.borrow_mut();
            if slot.is_none() {
                *slot = Some(source);
            }
        });
    }
}

/// Sets the realm id for handle verdicts and returns the previous id.
pub(crate) fn swap_realm_id(realm_id: usize) -> usize {
    CURRENT_REALM.with(|cell| cell.replace(realm_id))
}

fn current_realm() -> usize {
    CURRENT_REALM.with(Cell::get)
}

/// Returns whether a DOM fast-path binding is armed.
pub fn has_brands() -> bool {
    HAS_BRANDS.with(Cell::get)
}

/// Binds a source and resets epochs, deopts, special marks and brand verdicts.
pub fn fastpath_bind(source: impl FastPathSource + 'static) {
    BINDING.with(|binding| {
        *binding.borrow_mut() = Some(Box::new(source));
    });
    DEOPT_MASK.with(|mask| mask.set(0));
    HAS_BRANDS.with(|flag| flag.set(true));
    arm_v8_ran();
    OP_EPOCH.with(|epochs| *epochs.borrow_mut() = [0; OP_COUNT]);
    SHADOW_CACHE.with(|cache| cache.borrow_mut().fill(EMPTY_SHADOW));
    SPECIAL.with(|special| special.borrow_mut().clear());
    NID_BY_HANDLE.with(|map| map.borrow_mut().clear());
}

/// Marks `node_id` as special so node ops fall back for it.
pub fn fastpath_mark_special(node_id: u32) {
    SPECIAL.with(|special| {
        special.borrow_mut().insert(node_id);
    });
}

/// Clears the hit, revalidation and fallback counters without changing the binding.
pub fn fastpath_reset_stats() {
    STAT_HITS.with(|count| count.set(0));
    STAT_HITS_BY_OP.with(|hits| *hits.borrow_mut() = [0; OP_COUNT]);
    STAT_BRANDS.with(|count| count.set(0));
    STAT_REVALIDATIONS.with(|count| count.set(0));
    STAT_FALLBACKS.with(|count| count.set(0));
    STAT_PEEKS.with(|count| count.set(0));
    STAT_SHADOWS.with(|count| count.set(0));
    STAT_WRAPPERS.with(|count| count.set(0));
    STAT_V8_TO_WIND.with(|count| count.set(0));
}

/// Returns the fast-path counters as the JSON object the stats export expects.
pub fn fastpath_stats() -> String {
    let by_op = STAT_HITS_BY_OP.with(|hits| {
        hits.borrow()
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join(",")
    });
    format!(
        "{{\"fastHits\":{},\"brandChecks\":{},\"revalidations\":{},\"fallbacks\":{},\"deoptMask\":{},\"hitsByOp\":[{}],\"peeks\":{},\"shadowChecks\":{},\"wrappers\":{},\"v8ToWind\":{}}}",
        STAT_HITS.with(Cell::get),
        STAT_BRANDS.with(Cell::get),
        STAT_REVALIDATIONS.with(Cell::get),
        STAT_FALLBACKS.with(Cell::get),
        DEOPT_MASK.with(Cell::get),
        by_op,
        STAT_PEEKS.with(Cell::get),
        STAT_SHADOWS.with(Cell::get),
        STAT_WRAPPERS.with(Cell::get),
        STAT_V8_TO_WIND.with(Cell::get),
    )
}

/// Counts one JS peek crossing.
pub(crate) fn count_peek() {
    STAT_PEEKS.with(|count| count.set(count.get() + 1));
}

/// Counts one JS shadow check crossing.
pub(crate) fn count_shadow_check() {
    STAT_SHADOWS.with(|count| count.set(count.get() + 1));
}

/// Counts one JS wrapper mint crossing.
pub(crate) fn count_wrapper() {
    STAT_WRAPPERS.with(|count| count.set(count.get() + 1));
}

/// Counts one V8 to Wind value conversion.
pub(crate) fn count_v8_to_wind() {
    STAT_V8_TO_WIND.with(|count| count.set(count.get() + 1));
}

/// Advances the revalidation epoch after host code that may run V8 has run.
pub fn arm_v8_ran() {
    if HAS_BRANDS.with(Cell::get) {
        EPOCH.with(|epoch| epoch.set(epoch.get().wrapping_add(1).max(1)));
    }
}

/// Returns the epoch that changes whenever host code may have run.
pub(crate) fn fastpath_epoch() -> u64 {
    EPOCH.with(Cell::get)
}

fn shadow_index(realm: usize, slot: u32) -> usize {
    let mixed = (slot as usize).wrapping_mul(0x9e37_79b1) ^ realm.wrapping_mul(0xc2b2_ae35);
    mixed & (SHADOW_CACHE_LEN - 1)
}

/// Returns whether `(realm, slot)` was found not shadowed for `bit` in the current epoch.
pub(crate) fn shadow_cleared(realm: usize, slot: u32, bit: u8) -> bool {
    let epoch = EPOCH.with(Cell::get);
    let mask = 1u32 << bit;
    SHADOW_CACHE.with(|cache| {
        let entry = cache.borrow()[shadow_index(realm, slot)];
        let same = entry.epoch == epoch && entry.realm == realm && entry.slot == slot;
        same && entry.cleared & mask != 0
    })
}

/// Records that `(realm, slot)` is not shadowed for `bit` in the current epoch.
pub(crate) fn record_shadow_cleared(realm: usize, slot: u32, bit: u8) {
    let epoch = EPOCH.with(Cell::get);
    let mask = 1u32 << bit;
    SHADOW_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let index = shadow_index(realm, slot);
        let entry = &mut cache[index];
        if entry.epoch == epoch && entry.realm == realm && entry.slot == slot {
            entry.cleared |= mask;
            return;
        }
        *entry = ShadowEntry {
            realm,
            slot,
            epoch,
            cleared: mask,
        };
    });
}

/// Records every key bit in `cleared` as unshadowed for `(realm, slot)` this epoch.
pub(crate) fn seed_shadow_cleared(realm: usize, slot: u32, cleared: u32) {
    let epoch = EPOCH.with(Cell::get);
    SHADOW_CACHE.with(|cache| {
        cache.borrow_mut()[shadow_index(realm, slot)] = ShadowEntry {
            realm,
            slot,
            epoch,
            cleared,
        };
    });
}

/// Returns the cached brand verdict for `handle` in the realm `realm_id`.
#[inline]
pub fn brand_verdict(realm_id: usize, handle: HostHandle) -> Option<i32> {
    NID_BY_HANDLE.with(|map| map.borrow().get(&(realm_id, handle.raw())).copied())
}

/// Forgets the cached brand verdict and shadow answers for `raw` in the realm `realm_id`.
pub fn evict_handle(realm_id: usize, raw: u32) {
    NID_BY_HANDLE.with(|map| {
        map.borrow_mut().remove(&(realm_id, raw));
    });
    SHADOW_CACHE.with(|cache| {
        for entry in cache.borrow_mut().iter_mut() {
            if entry.slot == raw {
                *entry = EMPTY_SHADOW;
            }
        }
    });
}

/// Forgets every cached brand verdict and shadow answer of the realm `realm_id`.
pub fn evict_realm(realm_id: usize) {
    NID_BY_HANDLE.with(|map| {
        map.borrow_mut().retain(|(realm, _), _| *realm != realm_id);
    });
    SHADOW_CACHE.with(|cache| {
        for entry in cache.borrow_mut().iter_mut() {
            if entry.realm == realm_id {
                *entry = EMPTY_SHADOW;
            }
        }
    });
}

/// Forgets cached brand verdicts naming `node_id` and the shadow answers beside them.
pub fn evict_node_verdict(node_id: u32) {
    let target = node_id as i32;
    let removed = NID_BY_HANDLE.with(|map| {
        let mut map = map.borrow_mut();
        let before = map.len();
        map.retain(|_, verdict| *verdict != target);
        before != map.len()
    });
    if removed {
        SHADOW_CACHE.with(|cache| cache.borrow_mut().fill(EMPTY_SHADOW));
    }
}

/// Returns whether `key` is one of the whitelisted DOM fast-path keys.
pub fn is_fast_key(key: &str) -> bool {
    op_for_key(key).is_some() || doc_op_for_key(key).is_some()
}

fn doc_op_for_key(key: &str) -> Option<u8> {
    Some(match key {
        "getElementById" => OP_DOC_GET_ELEMENT_BY_ID,
        "querySelector" => OP_DOC_QUERY_SELECTOR,
        "querySelectorAll" => OP_DOC_QUERY_SELECTOR_ALL,
        "body" => OP_DOC_BODY,
        "head" => OP_DOC_HEAD,
        _ => return None,
    })
}

fn op_for_key(key: &str) -> Option<u8> {
    Some(match key {
        "querySelector" => OP_QUERY_SELECTOR,
        "querySelectorAll" => OP_QUERY_SELECTOR_ALL,
        "matches" => OP_MATCHES,
        "closest" => OP_CLOSEST,
        "getAttribute" => OP_GET_ATTRIBUTE,
        "hasAttribute" => OP_HAS_ATTRIBUTE,
        "tagName" => OP_TAG_NAME,
        "nodeName" => OP_NODE_NAME,
        "nodeType" => OP_NODE_TYPE,
        "id" => OP_ID,
        "className" => OP_CLASS_NAME,
        "contains" => OP_CONTAINS,
        "parentNode" => OP_PARENT_NODE,
        "parentElement" => OP_PARENT_ELEMENT,
        "firstChild" => OP_FIRST_CHILD,
        "lastChild" => OP_LAST_CHILD,
        "nextSibling" => OP_NEXT_SIBLING,
        "previousSibling" => OP_PREV_SIBLING,
        "nextElementSibling" => OP_NEXT_ELEM_SIBLING,
        "previousElementSibling" => OP_PREV_ELEM_SIBLING,
        "textContent" => OP_TEXT_CONTENT,
        _ => return None,
    })
}

fn brand_check(vm: &mut Vm, handle: HostHandle) -> i32 {
    let realm = current_realm();
    let verdict = {
        let mut guard = BindingGuard::take();
        match guard.source.as_mut() {
            Some(source) => {
                STAT_BRANDS.with(|count| count.set(count.get() + 1));
                let verdict = source.brand(vm, handle);
                arm_v8_ran();
                Some(verdict)
            }
            None => None,
        }
    };
    let Some(verdict) = verdict else {
        return -1;
    };
    if verdict == i32::MIN {
        return -1;
    }
    NID_BY_HANDLE.with(|map| {
        map.borrow_mut().insert((realm, handle.raw()), verdict);
    });
    verdict
}

fn revalidate(vm: &mut Vm, op: u8) -> Option<u32> {
    STAT_REVALIDATIONS.with(|count| count.set(count.get() + 1));
    let mask = {
        let mut guard = BindingGuard::take();
        let source = guard.source.as_mut()?;
        source.revalidate(vm, op)
    };
    if mask == u32::MAX {
        return None;
    }
    DEOPT_MASK.with(|deopt| deopt.set(deopt.get() | mask));
    Some(mask)
}

fn ensure_valid(vm: &mut Vm, op: u8) -> bool {
    let epoch = EPOCH.with(Cell::get);
    let valid = OP_EPOCH.with(|epochs| epochs.borrow()[op as usize] == epoch);
    if valid {
        return true;
    }
    if revalidate(vm, op).is_none() {
        return false;
    }
    if EPOCH.with(Cell::get) == epoch {
        OP_EPOCH.with(|epochs| epochs.borrow_mut()[op as usize] = epoch);
    }
    true
}

fn deopted(op: u8) -> bool {
    DEOPT_MASK.with(|mask| mask.get()) & (1u32 << op) != 0
}

fn is_special(nid: u32) -> bool {
    SPECIAL.with(|special| special.borrow().contains(&nid))
}

fn count_hit(op: u8) {
    STAT_HITS.with(|count| count.set(count.get() + 1));
    STAT_HITS_BY_OP.with(|hits| {
        let mut hits = hits.borrow_mut();
        if let Some(slot) = hits.get_mut(op as usize) {
            *slot += 1;
        }
    });
}

fn count_fallback() {
    STAT_FALLBACKS.with(|count| count.set(count.get() + 1));
}

fn with_source<R>(f: impl FnOnce(&mut dyn FastPathSource) -> R) -> Option<R> {
    let mut guard = BindingGuard::take();
    let source = guard.source.as_mut()?;
    Some(f(source.as_mut()))
}

fn node_for(vm: &mut Vm, handle: HostHandle) -> Option<u32> {
    let verdict = match brand_verdict(current_realm(), handle) {
        Some(verdict) => verdict,
        None => brand_check(vm, handle),
    };
    (verdict >= 0).then_some(verdict as u32)
}

fn resolve_node_op(vm: &mut Vm, handle: HostHandle, op: u8) -> Option<u32> {
    let nid = node_for(vm, handle)?;
    if nid == DOCUMENT_NID {
        return None;
    }
    if !ensure_valid(vm, op) || deopted(op) || is_special(nid) {
        return None;
    }
    Some(nid)
}

fn string_value(heap: &mut Heap, text: String) -> Value {
    Value::from_string(heap.alloc_string(text))
}

fn mint_node(vm: &mut Vm, node: u32) -> Option<Value> {
    let epoch = EPOCH.with(Cell::get);
    let wrapped = with_source(|source| source.wrap_node(vm, node)).flatten()?;
    if wrapped.ran_js {
        arm_v8_ran();
    }
    if let Some(verdict) = wrapped.brand {
        record_minted_brand(vm, wrapped.value, verdict, wrapped.shadow_mask, epoch);
    }
    Some(wrapped.value)
}

fn record_minted_brand(vm: &Vm, value: Value, verdict: i32, shadow_mask: u32, epoch: u64) {
    if verdict < 0 {
        return;
    }
    let Some(handle) = host_handle_of(vm, value) else {
        return;
    };
    let realm = current_realm();
    let raw = handle.raw();
    NID_BY_HANDLE.with(|map| {
        map.borrow_mut().insert((realm, raw), verdict);
    });
    if EPOCH.with(Cell::get) == epoch {
        let cleared = !shadow_mask & NODE_KEY_MASK;
        seed_shadow_cleared(realm, raw, cleared);
    }
}

fn read_parent(vm: &mut Vm, nid: u32, op: u8) -> Option<Value> {
    let parent = with_source(|source| source.parent(nid)).flatten()?;
    let Some(pid) = parent else {
        return Some(Value::NULL);
    };
    if is_special(pid) {
        return None;
    }
    if op == OP_PARENT_ELEMENT && with_source(|source| source.node_type(pid)) != Some(Some(1)) {
        return Some(Value::NULL);
    }
    mint_node(vm, pid)
}

fn read_child(vm: &mut Vm, nid: u32, op: u8) -> Option<Value> {
    let child = with_source(|source| {
        if op == OP_FIRST_CHILD {
            source.first_child(nid)
        } else {
            source.last_child(nid)
        }
    })
    .flatten()?;
    let Some(cid) = child else {
        return Some(Value::NULL);
    };
    mint_node(vm, cid)
}

fn read_sibling(vm: &mut Vm, nid: u32, op: u8) -> Option<Value> {
    let sibling = with_source(|source| {
        if op == OP_NEXT_SIBLING {
            source.next_sibling(nid)
        } else {
            source.previous_sibling(nid)
        }
    })
    .flatten()?;
    let Some(cid) = sibling else {
        return Some(Value::NULL);
    };
    mint_node(vm, cid)
}

enum Direction {
    Next,
    Previous,
}

fn element_sibling(
    source: &mut dyn FastPathSource,
    nid: u32,
    direction: Direction,
) -> Option<Option<u32>> {
    let mut current = match direction {
        Direction::Next => source.next_sibling(nid)?,
        Direction::Previous => source.previous_sibling(nid)?,
    };
    for _ in 0..4096 {
        let Some(cid) = current else {
            return Some(None);
        };
        if source.node_type(cid)? == 1 {
            return Some(Some(cid));
        }
        current = match direction {
            Direction::Next => source.next_sibling(cid)?,
            Direction::Previous => source.previous_sibling(cid)?,
        };
    }
    None
}

fn read_element_sibling(vm: &mut Vm, nid: u32, direction: Direction) -> Option<Value> {
    let sibling = with_source(|source| element_sibling(source, nid, direction)).flatten()?;
    let Some(cid) = sibling else {
        return Some(Value::NULL);
    };
    mint_node(vm, cid)
}

fn read_property(vm: &mut Vm, nid: u32, op: u8) -> Option<Value> {
    match op {
        OP_TAG_NAME | OP_NODE_NAME => {
            let name = with_source(|source| source.node_name(nid)).flatten()?;
            Some(string_value(&mut vm.heap, name))
        }
        OP_NODE_TYPE => {
            let node_type = with_source(|source| source.node_type(nid)).flatten()?;
            Some(Value::from_i32(i32::from(node_type)))
        }
        OP_ID | OP_CLASS_NAME => {
            let attr = if op == OP_ID { "id" } else { "class" };
            let found = with_source(|source| source.attribute(nid, attr)).flatten()?;
            Some(string_value(&mut vm.heap, found.unwrap_or_default()))
        }
        OP_TEXT_CONTENT => {
            let text = with_source(|source| source.text(nid)).flatten()?;
            Some(match text {
                Some(text) => string_value(&mut vm.heap, text),
                None => Value::NULL,
            })
        }
        OP_PARENT_NODE | OP_PARENT_ELEMENT => read_parent(vm, nid, op),
        OP_FIRST_CHILD | OP_LAST_CHILD => read_child(vm, nid, op),
        OP_NEXT_SIBLING | OP_PREV_SIBLING => read_sibling(vm, nid, op),
        OP_NEXT_ELEM_SIBLING => read_element_sibling(vm, nid, Direction::Next),
        OP_PREV_ELEM_SIBLING => read_element_sibling(vm, nid, Direction::Previous),
        OP_DOC_BODY | OP_DOC_HEAD => read_document_part(vm, op),
        _ => None,
    }
}

fn read_document_part(vm: &mut Vm, op: u8) -> Option<Value> {
    let tag = if op == OP_DOC_BODY { "BODY" } else { "HEAD" };
    let found = with_source(|source| {
        let mut accept = |source: &mut dyn FastPathSource, node: u32| -> Option<bool> {
            if is_special(node) {
                return None;
            }
            if source.node_type(node)? != 1 {
                return Some(false);
            }
            Some(source.node_name(node)?.as_str() == tag)
        };
        find_descendant(source, DOCUMENT_NID, &mut accept)
    })
    .flatten()?;
    match found {
        Some(nid) => mint_node(vm, nid),
        None => Some(Value::NULL),
    }
}

fn fast_get_op(vm: &mut Vm, handle: HostHandle, key: &str) -> Option<(u32, u8)> {
    let nid = node_for(vm, handle)?;
    let op = if nid == DOCUMENT_NID {
        doc_op_for_key(key)?
    } else {
        op_for_key(key)?
    };
    if !ensure_valid(vm, op) || deopted(op) || (nid != DOCUMENT_NID && is_special(nid)) {
        return None;
    }
    Some((nid, op))
}

/// Runs the brand and op validity checks before the shadow check; returns the op bit.
pub(crate) fn prepare_fast_get(vm: &mut Vm, handle: HostHandle, key: &str) -> Option<u8> {
    fast_get_op(vm, handle, key).map(|(_, op)| op)
}

fn fast_get_inner(vm: &mut Vm, handle: HostHandle, key: &str) -> Option<Value> {
    let (nid, op) = fast_get_op(vm, handle, key)?;
    let value = read_property(vm, nid, op)?;
    count_hit(op);
    Some(value)
}

/// Reads a whitelisted node property or text key through the bound fast-path source.
pub fn try_fast_get(vm: &mut Vm, handle: HostHandle, key: &str) -> Option<Value> {
    let out = fast_get_inner(vm, handle, key);
    if out.is_none() {
        count_fallback();
    }
    out
}

/// Reads `getAttribute(name)` for a bound node, returning null or a string.
pub fn try_fast_get_attribute(vm: &mut Vm, handle: HostHandle, name: &str) -> Option<Value> {
    let out = attribute_get_inner(vm, handle, name);
    if out.is_none() {
        count_fallback();
    }
    out
}

fn attribute_get_inner(vm: &mut Vm, handle: HostHandle, name: &str) -> Option<Value> {
    let nid = resolve_node_op(vm, handle, OP_GET_ATTRIBUTE)?;
    let found = with_source(|source| source.attribute(nid, name)).flatten()?;
    count_hit(OP_GET_ATTRIBUTE);
    Some(match found {
        Some(value) => string_value(&mut vm.heap, value),
        None => Value::NULL,
    })
}

/// Reads `hasAttribute(name)` for a bound node.
pub fn try_fast_has_attribute(vm: &mut Vm, handle: HostHandle, name: &str) -> Option<bool> {
    let out = attribute_has_inner(vm, handle, name);
    if out.is_none() {
        count_fallback();
    }
    out
}

fn attribute_has_inner(vm: &mut Vm, handle: HostHandle, name: &str) -> Option<bool> {
    let nid = resolve_node_op(vm, handle, OP_HAS_ATTRIBUTE)?;
    let found = with_source(|source| source.attribute(nid, name)).flatten()?;
    count_hit(OP_HAS_ATTRIBUTE);
    Some(found.is_some())
}

const MAX_WALK_NODES: usize = 8192;

fn find_descendant(
    source: &mut dyn FastPathSource,
    root: u32,
    accept: &mut dyn FnMut(&mut dyn FastPathSource, u32) -> Option<bool>,
) -> Option<Option<u32>> {
    let mut node = match source.first_child(root)? {
        Some(node) => node,
        None => return Some(None),
    };
    let mut steps = 0usize;
    loop {
        steps += 1;
        if steps > MAX_WALK_NODES {
            return None;
        }
        if accept(source, node)? {
            return Some(Some(node));
        }
        if let Some(child) = source.first_child(node)? {
            node = child;
            continue;
        }
        loop {
            steps += 1;
            if steps > MAX_WALK_NODES {
                return None;
            }
            if let Some(sibling) = source.next_sibling(node)? {
                node = sibling;
                break;
            }
            let Some(parent) = source.parent(node)? else {
                return Some(None);
            };
            if parent == root {
                return Some(None);
            }
            if parent == node {
                return None;
            }
            node = parent;
        }
    }
}

fn arg_string(vm: &Vm, args: &[Value]) -> Option<String> {
    let id = args.first()?.as_string()?;
    Some(String::from_utf16_lossy(&vm.heap.string_code_units(id)))
}

fn host_handle_of(vm: &Vm, value: Value) -> Option<HostHandle> {
    let id = value.as_object()?;
    if !vm.heap.is_live(id) {
        return None;
    }
    let header = vm.heap.header(id);
    (header.kind == wind::heap::ObjectKind::Host).then(|| header.host_handle())
}

fn contains_walk(source: &mut dyn FastPathSource, root: u32, start: u32) -> Option<bool> {
    let mut node = start;
    for _ in 0..MAX_WALK_NODES {
        if node == root {
            return Some(true);
        }
        let Some(parent) = source.parent(node)? else {
            return Some(false);
        };
        if parent == node {
            return Some(false);
        }
        node = parent;
    }
    None
}

fn read_contains(vm: &mut Vm, handle: HostHandle, args: &[Value]) -> Option<Value> {
    let arg = *args.first()?;
    let nid = resolve_node_op(vm, handle, OP_CONTAINS)?;
    if arg.is_nullish() {
        count_hit(OP_CONTAINS);
        return Some(Value::FALSE);
    }
    let other = host_handle_of(vm, arg)?;
    let verdict = brand_verdict(current_realm(), other).unwrap_or_else(|| brand_check(vm, other));
    if verdict < 0 {
        return None;
    }
    let other_nid = verdict as u32;
    if is_special(other_nid) {
        return None;
    }
    let found = with_source(|source| contains_walk(source, nid, other_nid)).flatten()?;
    count_hit(OP_CONTAINS);
    Some(if found { Value::TRUE } else { Value::FALSE })
}

fn read_get_element_by_id(vm: &mut Vm, handle: HostHandle, id: &str) -> Option<Value> {
    if node_for(vm, handle)? != DOCUMENT_NID {
        return None;
    }
    if !ensure_valid(vm, OP_DOC_GET_ELEMENT_BY_ID) || deopted(OP_DOC_GET_ELEMENT_BY_ID) {
        return None;
    }
    let found = if id.is_empty() {
        None
    } else {
        with_source(|source| {
            let mut accept = |source: &mut dyn FastPathSource, node: u32| -> Option<bool> {
                if is_special(node) {
                    return None;
                }
                if source.node_type(node)? != 1 {
                    return Some(false);
                }
                Some(matches!(source.attribute(node, "id")?, Some(value) if value == id))
            };
            find_descendant(source, DOCUMENT_NID, &mut accept)
        })
        .flatten()?
    };
    let value = match found {
        Some(nid) => mint_node(vm, nid)?,
        None => Value::NULL,
    };
    count_hit(OP_DOC_GET_ELEMENT_BY_ID);
    Some(value)
}

fn counted(f: impl FnOnce() -> Option<Value>) -> Option<Value> {
    let out = f();
    if out.is_none() {
        count_fallback();
    }
    out
}

/// Runs the brand and op validity checks a fast call needs before the shadow check.
pub(crate) fn prepare_fast_call(vm: &mut Vm, handle: HostHandle, key: &str) -> Option<u8> {
    let op = match key {
        "getAttribute" => OP_GET_ATTRIBUTE,
        "hasAttribute" => OP_HAS_ATTRIBUTE,
        "contains" => OP_CONTAINS,
        "getElementById" => {
            if node_for(vm, handle) != Some(DOCUMENT_NID) {
                return None;
            }
            if !ensure_valid(vm, OP_DOC_GET_ELEMENT_BY_ID) || deopted(OP_DOC_GET_ELEMENT_BY_ID) {
                return None;
            }
            return Some(OP_DOC_GET_ELEMENT_BY_ID);
        }
        _ => return None,
    };
    resolve_node_op(vm, handle, op).map(|_| op)
}

/// Calls a fast-path DOM method through the bound source.
pub fn try_fast_call(vm: &mut Vm, handle: HostHandle, key: &str, args: &[Value]) -> Option<Value> {
    match key {
        "getAttribute" => match arg_string(vm, args) {
            Some(name) => try_fast_get_attribute(vm, handle, &name),
            None => {
                count_fallback();
                None
            }
        },
        "hasAttribute" => match arg_string(vm, args) {
            Some(name) => try_fast_has_attribute(vm, handle, &name).map(|found| {
                if found {
                    Value::TRUE
                } else {
                    Value::FALSE
                }
            }),
            None => {
                count_fallback();
                None
            }
        },
        "contains" => counted(|| read_contains(vm, handle, args)),
        "getElementById" => counted(|| {
            let id = arg_string(vm, args)?;
            read_get_element_by_id(vm, handle, &id)
        }),
        _ => None,
    }
}

#[cfg(test)]
#[path = "wind_dom_fastpath/tests.rs"]
mod tests;
