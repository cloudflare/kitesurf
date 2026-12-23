// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cross-realm cycle collector integration for the wasm32 V8 host bridge.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use js_sys::{Array, WeakMap};
use rustc_hash::FxHasher;
use wasm_bindgen::JsValue;
use wind::gc::RootScope;
use wind::value::{ObjectId, Value};

use super::handles::{SharedRef, VmLease};
use super::realm::RealmHandle;
use crate::js::wind_cc::{export_gray_graph, GrayGraph};

const CC_MAX_IDLE_SHIFT: u32 = 4;

#[derive(Default)]
struct Collector {
    keepers: Option<WeakMap<JsValue, JsValue>>,
    runs: u64,
    weakened: u64,
    revoked: u64,
    dead_reads: u64,
    last_gray_pins: usize,
    last_ms: f64,
    idle_sig: Option<[u64; 10]>,
    skipped: u64,
    gray_sig: Option<u64>,
    epoch_wrapper_sig: Option<u64>,
    idle_streak: u32,
    backoff_ticks: u32,
    carried: u64,
    epoch_revoked: u64,
}

thread_local! {
    static CC: RefCell<Collector> = RefCell::new(Collector::default());
}

pub(super) fn record_revocation() {
    CC.with(|cell| cell.borrow_mut().revoked += 1);
}

pub(super) fn record_dead_read() {
    CC.with(|cell| cell.borrow_mut().dead_reads += 1);
}

struct RealmGraph {
    shared: SharedRef,
    shared_id: usize,
    graph: GrayGraph,
    pin_wrappers: HashMap<u64, JsValue>,
    pin_proxies: HashMap<u64, u32>,
}

type ProxyPins = (
    Vec<ObjectId>,
    HashMap<u64, JsValue>,
    HashSet<u64>,
    HashMap<u64, u32>,
);

fn proxy_pins(shared: &SharedRef) -> ProxyPins {
    let state = shared.borrow();
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    let mut wrappers = HashMap::new();
    let mut bits = HashSet::new();
    let mut pin_proxies = HashMap::new();
    for (index, slot) in state.proxy_handles.iter().enumerate() {
        let Some(entry) = slot.as_ref() else {
            continue;
        };
        let value = entry.value;
        let Some(id) = value.as_object() else {
            continue;
        };
        let value_bits = value.to_bits();
        bits.insert(value_bits);
        let raw = u64::from(id.raw());
        if seen.insert(raw) {
            ids.push(id);
        }
        let Some(proxy) = state.proxy_by_value.get(&value_bits) else {
            continue;
        };
        if proxy.id != index as u32 {
            continue;
        }
        pin_proxies.insert(raw, index as u32);
        let Some(wrapper) = super::glue::deref(&proxy.weak) else {
            continue;
        };
        if wrapper.is_object() || wrapper.is_function() {
            wrappers.insert(raw, wrapper);
        }
    }
    ids.sort_unstable_by_key(|id| id.raw());
    (ids, wrappers, bits, pin_proxies)
}

fn export_realm(handle: &RealmHandle) -> Option<RealmGraph> {
    let shared = handle.shared.clone();
    let shared_id = Rc::as_ptr(&shared) as usize;
    let (external, pin_wrappers, proxy_bits, pin_proxies) = proxy_pins(&shared);
    let mut lease = VmLease::take(&shared)?;
    let vm = lease.vm();
    let all_roots = vm.collect_roots();
    let mut remove: HashMap<u64, usize> = HashMap::new();
    for value in vm.host_roots.iter() {
        let bits = value.to_bits();
        if proxy_bits.contains(&bits) {
            *remove.entry(bits).or_insert(0) += 1;
        }
    }
    let roots: Vec<Value> = all_roots
        .into_iter()
        .filter(|value| {
            let bits = value.to_bits();
            match remove.get_mut(&bits) {
                Some(count) if *count > 0 => {
                    *count -= 1;
                    false
                }
                _ => true,
            }
        })
        .collect();
    let mut scope = RootScope::new(&mut vm.heap);
    for value in &roots {
        scope.root_val(*value);
    }
    let graph = export_gray_graph(scope.heap(), &external);
    Some(RealmGraph {
        shared,
        shared_id,
        graph,
        pin_wrappers,
        pin_proxies,
    })
}

fn graph_signature(realms: &[RealmGraph]) -> u64 {
    let mut hasher = FxHasher::default();
    let mut ordered: Vec<(usize, &GrayGraph)> = realms
        .iter()
        .map(|realm| (realm.shared_id, &realm.graph))
        .collect();
    ordered.sort_by_key(|(id, _)| *id);
    for (id, graph) in ordered {
        id.hash(&mut hasher);
        graph.pins.hash(&mut hasher);
        graph.handles.hash(&mut hasher);
        graph.children.hash(&mut hasher);
        graph.group.hash(&mut hasher);
    }
    hasher.finish()
}

fn wrapper_signature(handles: &[RealmHandle]) -> u64 {
    let mut hasher = FxHasher::default();
    let mut ordered: Vec<_> = handles
        .iter()
        .map(|handle| {
            let state = handle.shared.borrow();
            let id = Rc::as_ptr(&handle.shared) as usize;
            let mut entries: Vec<(u64, u32)> = state
                .proxy_handles
                .iter()
                .enumerate()
                .filter_map(|(index, slot)| {
                    slot.as_ref()
                        .map(|entry| (entry.value.to_bits(), index as u32))
                })
                .collect();
            entries.sort_unstable();
            (id, state.released_boa, entries)
        })
        .collect();
    ordered.sort_by_key(|(id, _, _)| *id);
    for (id, released, entries) in ordered {
        id.hash(&mut hasher);
        released.hash(&mut hasher);
        entries.hash(&mut hasher);
    }
    hasher.finish()
}

fn idle_signature(handles: &[RealmHandle]) -> [u64; 10] {
    let mut pins = [0u64; 5];
    let mut heap = [0u64; 3];
    let mut weak = 0u64;
    for handle in handles {
        let shared = &handle.shared;
        {
            let state = shared.borrow();
            let (v8, boa, rel_v8, rel_boa) = state.pin_counts();
            pins[0] += v8;
            pins[1] += boa;
            pins[3] += rel_v8;
            pins[4] += rel_boa;
            pins[2] += state
                .proxy_handles
                .iter()
                .filter(|slot| slot.is_some())
                .count() as u64;
            weak += u64::from(state.gray.any_weak());
        }
        if let Some(lease) = VmLease::take(shared) {
            let vm = lease.vm_ref();
            heap[0] += vm.heap.alloc_count();
            heap[1] += vm.heap.live_bytes() as u64;
            heap[2] += vm.heap.gc_threshold() as u64;
        }
    }
    let revoked = CC.with(|cell| cell.borrow().revoked);
    [
        pins[0], pins[1], pins[2], pins[3], pins[4], heap[0], heap[1], revoked, weak, heap[2],
    ]
}

fn revoke_all(handles: &[RealmHandle]) {
    for handle in handles {
        handle.shared.borrow().revoke_all();
    }
}

fn finish_epoch(
    started: f64,
    gray_sig: u64,
    wrapper_sig: u64,
    gray_pins: usize,
    handles: &[RealmHandle],
) -> f64 {
    CC.with(|cell| {
        let mut state = cell.borrow_mut();
        state.runs += 1;
        state.last_gray_pins = gray_pins;
        if state.gray_sig == Some(gray_sig) {
            state.idle_streak = (state.idle_streak + 1).min(CC_MAX_IDLE_SHIFT);
            state.backoff_ticks = (1 << state.idle_streak) - 1;
        } else {
            state.gray_sig = Some(gray_sig);
            state.idle_streak = 0;
            state.backoff_ticks = 0;
        }
        state.epoch_revoked = state.revoked;
        state.epoch_wrapper_sig = Some(wrapper_sig);
        state.last_ms = (js_sys::Date::now() - started).max(0.0);
    });
    let sig = idle_signature(handles);
    CC.with(|cell| {
        let mut state = cell.borrow_mut();
        state.idle_sig = Some(sig);
        state.last_ms
    })
}

struct PendingRealm {
    shared: SharedRef,
    groups: Vec<usize>,
    values: Vec<Vec<(u32, Vec<JsValue>)>>,
    pins: Vec<(u64, usize)>,
    pin_proxies: HashMap<u64, u32>,
}

/// One V8 value that keeps a component's own values and its children's keepers alive.
fn hold_all(own: &[(u32, Vec<JsValue>)], kids: &[JsValue]) -> Option<JsValue> {
    let own_values = own.iter().flat_map(|(_, values)| values);
    match (own_values.clone().next(), kids) {
        (None, []) => None,
        (None, [kid]) => Some(kid.clone()),
        _ => {
            let held = Array::new();
            for value in own_values.chain(kids) {
                held.push(value);
            }
            Some(held.into())
        }
    }
}

fn build_keepers(realms: &[RealmGraph]) -> (WeakMap<JsValue, JsValue>, u64) {
    let keepers: WeakMap<JsValue, JsValue> = WeakMap::new_typed();
    let mut plans = Vec::with_capacity(realms.len());
    for realm in realms {
        let graph = &realm.graph;
        let mut keeper: Vec<Option<JsValue>> = Vec::with_capacity(graph.handles.len());
        let mut values: Vec<Vec<(u32, Vec<JsValue>)>> = Vec::with_capacity(graph.handles.len());
        for s in 0..graph.handles.len() {
            let own: Vec<(u32, Vec<JsValue>)> = graph.handles[s]
                .iter()
                .filter_map(|&raw| {
                    let values = realm.shared.borrow().strong_handle_values(raw as u32);
                    (!values.is_empty()).then_some((raw as u32, values))
                })
                .collect();
            let kids: Vec<JsValue> = graph.children[s]
                .iter()
                .filter_map(|&child| keeper.get(child).and_then(Option::as_ref).cloned())
                .collect();
            keeper.push(hold_all(&own, &kids));
            values.push(own);
        }
        for &(pin, s) in &graph.pins {
            let Some(held) = keeper.get(s).and_then(Option::as_ref) else {
                continue;
            };
            let Some(wrapper) = realm.pin_wrappers.get(&pin) else {
                continue;
            };
            if wrapper.is_object() || wrapper.is_function() {
                let _ = keepers.set(wrapper, held);
            }
        }
        plans.push(PendingRealm {
            shared: realm.shared.clone(),
            groups: graph.group.clone(),
            values,
            pins: graph.pins.clone(),
            pin_proxies: realm.pin_proxies.clone(),
        });
    }
    let mut weakened = 0u64;
    for PendingRealm {
        shared,
        groups,
        values,
        pins,
        pin_proxies,
    } in plans
    {
        let state = shared.borrow();
        let mut comp_of: HashMap<usize, u32> = HashMap::new();
        let mut done: HashSet<u32> = HashSet::new();
        for (s, own) in values.into_iter().enumerate() {
            let group = groups.get(s).copied().unwrap_or(s);
            for (raw, _) in own {
                if !done.insert(raw) {
                    continue;
                }
                let comp = *comp_of
                    .entry(group)
                    .or_insert_with(|| state.gray.add_component());
                weakened += state.demote_handle(raw, comp);
            }
        }
        for &(pin, s) in &pins {
            let group = groups.get(s).copied().unwrap_or(s);
            let Some(&comp) = comp_of.get(&group) else {
                continue;
            };
            let Some(&proxy_id) = pin_proxies.get(&pin) else {
                continue;
            };
            state.gray.set_proxy_comp(proxy_id, comp);
        }
    }
    (keepers, weakened)
}

pub(crate) fn cycle_collect(idle_skip: bool) -> f64 {
    let Some(handles) = super::runtime::cycle_handles() else {
        return 0.0;
    };
    let bridged = handles.iter().any(|handle| {
        handle
            .shared
            .borrow()
            .proxy_handles
            .iter()
            .any(Option::is_some)
    });
    let active = handles
        .iter()
        .any(|handle| handle.shared.borrow().gray.any_weak());
    if !bridged && !active {
        return 0.0;
    }
    if idle_skip {
        let backing_off = CC.with(|cell| {
            let mut state = cell.borrow_mut();
            if state.backoff_ticks > 0 {
                state.backoff_ticks -= 1;
                state.skipped += 1;
                true
            } else {
                false
            }
        });
        if backing_off {
            return 0.0;
        }
        let sig = idle_signature(&handles);
        let unchanged = CC.with(|cell| cell.borrow().idle_sig == Some(sig));
        if unchanged {
            CC.with(|cell| cell.borrow_mut().skipped += 1);
            return 0.0;
        }
    }
    let started = js_sys::Date::now();
    let mut realms = Vec::with_capacity(handles.len());
    for handle in &handles {
        if let Some(realm) = export_realm(handle) {
            realms.push(realm);
        }
    }
    let gray_sig = graph_signature(&realms);
    let wrapper_sig = wrapper_signature(&handles);
    let gray_pins: usize = realms.iter().map(|realm| realm.graph.pins.len()).sum();
    let carried = CC.with(|cell| {
        let mut state = cell.borrow_mut();
        let carry = state.keepers.is_some()
            && state.gray_sig == Some(gray_sig)
            && state.revoked == state.epoch_revoked
            && state.epoch_wrapper_sig == Some(wrapper_sig);
        if carry {
            state.carried += 1;
        }
        carry
    });
    if carried {
        return finish_epoch(started, gray_sig, wrapper_sig, gray_pins, &handles);
    }
    revoke_all(&handles);
    CC.with(|cell| cell.borrow_mut().keepers = None);
    let (keepers, weakened) = build_keepers(&realms);
    CC.with(|cell| {
        let mut state = cell.borrow_mut();
        state.keepers = Some(keepers);
        state.weakened += weakened;
    });
    finish_epoch(started, gray_sig, wrapper_sig, gray_pins, &handles)
}

pub(crate) fn cycle_stats() -> String {
    let Some(handles) = super::runtime::cycle_handles() else {
        return empty_cycle_stats();
    };
    let mut weak = 0u64;
    let mut dead = 0u64;
    for handle in &handles {
        let (live_weak, dead_weak) = handle.shared.borrow().weak_counts();
        weak += live_weak;
        dead += dead_weak;
    }
    CC.with(|cell| {
        let state = cell.borrow();
        format!(
            "{{\"ccRuns\":{},\"ccGrayPins\":{},\"ccWeakV8\":{},\"ccDeadV8\":{},\"ccWeakened\":{},\"ccRevoked\":{},\"ccDeadReads\":{},\"ccLastMs\":{},\"ccSkipped\":{},\"ccCarried\":{}}}",
            state.runs,
            state.last_gray_pins,
            weak,
            dead,
            state.weakened,
            state.revoked,
            state.dead_reads,
            state.last_ms,
            state.skipped,
            state.carried
        )
    })
}

fn empty_cycle_stats() -> String {
    "{\"ccRuns\":0,\"ccGrayPins\":0,\"ccWeakV8\":0,\"ccDeadV8\":0,\"ccWeakened\":0,\"ccRevoked\":0,\"ccDeadReads\":0,\"ccLastMs\":0,\"ccSkipped\":0,\"ccCarried\":0}".to_owned()
}
