// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind half of Kitesurf's V8<->Wind cycle collector: gray graph export, condense, and sweep log.
#![allow(dead_code)]

use std::collections::HashMap;

use wind::atom::Atom;
use wind::builtins::promise::Job;
use wind::error::JsError;
use wind::gc::GrayGraphSnapshot;
use wind::heap::Heap;
use wind::host::{HostHandle, HostHooks, MethodCall, PropDesc, RejectionOp};
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

/// Condensed gray graph consumed by the V8 host cycle collector.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrayGraph {
    /// Gray pins paired with the SCC index of their object.
    pub pins: Vec<(u64, usize)>,
    /// Per SCC: V8 host handles owned by nodes no Wind root reaches.
    pub handles: Vec<Vec<u64>>,
    /// Per SCC: child SCC indexes, numbered children first.
    pub children: Vec<Vec<usize>>,
    /// Per SCC: revocation group shared by joined SCCs.
    pub group: Vec<usize>,
}

/// Exports and condenses the Wind gray graph reachable from `external_roots`.
pub fn export_gray_graph(heap: &Heap, external_roots: &[ObjectId]) -> GrayGraph {
    condense_snapshot(heap.export_gray_graph(external_roots))
}

/// Condenses a `GrayGraphSnapshot` exported by `Heap::export_gray_graph`.
pub fn condense_snapshot(snapshot: GrayGraphSnapshot) -> GrayGraph {
    let (pins, edges, owned) = snapshot.into_parts();
    condense(pins, &edges, owned)
}

/// Condenses Wind nodes into children-first SCCs with deduplicated handles and children.
pub fn condense(
    gray_pins: Vec<(u64, usize)>,
    edges: &[Vec<usize>],
    owned: Vec<Vec<u64>>,
) -> GrayGraph {
    let (scc_of, sccs) = tarjan_components(edges);
    let mut handles = vec![Vec::new(); sccs];
    let mut children = vec![Vec::new(); sccs];
    let mut group: Vec<usize> = (0..sccs).collect();
    for (v, hs) in owned.into_iter().enumerate() {
        handles[scc_of[v]].extend(hs);
    }
    for (v, out) in edges.iter().enumerate() {
        let s = scc_of[v];
        for &w in out {
            let t = scc_of[w];
            if s != t {
                children[s].push(t);
                union(&mut group, s, t);
            }
        }
    }
    unify_shared_handles(&handles, &mut group);
    for s in 0..handles.len() {
        sort_dedup(&mut handles[s]);
        sort_dedup(&mut children[s]);
    }
    let group = (0..sccs).map(|s| find(&mut group, s)).collect();
    let pins = gray_pins.into_iter().map(|(p, v)| (p, scc_of[v])).collect();
    GrayGraph {
        pins,
        handles,
        children,
        group,
    }
}

/// Host hook wrapper that records host handles swept by Wind before forwarding.
pub struct CycleHost<H> {
    inner: H,
    swept: Vec<u64>,
}

impl<H> CycleHost<H> {
    /// Wraps `inner`, recording swept host handles in raw wire form.
    pub fn new(inner: H) -> Self {
        Self {
            inner,
            swept: Vec::new(),
        }
    }

    /// Borrows the wrapped host hooks.
    pub fn inner(&self) -> &H {
        &self.inner
    }

    /// Mutably borrows the wrapped host hooks.
    pub fn inner_mut(&mut self) -> &mut H {
        &mut self.inner
    }

    /// Returns swept host handles in sweep order.
    pub fn swept(&self) -> &[u64] {
        &self.swept
    }

    /// Takes the recorded swept host handles, leaving the log empty.
    pub fn take_swept(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.swept)
    }
}

macro_rules! forward_host {
    ($name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty) => {
        fn $name(&mut self, vm: &mut Vm, $($arg: $ty),*) -> $ret {
            self.inner.$name(vm, $($arg),*)
        }
    };
}

impl<H: HostHooks<Vm>> HostHooks<Vm> for CycleHost<H> {
    forward_host!(host_get_prop(h: HostHandle, recv: Value, key: Atom) -> Result<Value, JsError>);
    forward_host!(
        host_set_prop(h: HostHandle, recv: Value, key: Atom, val: Value) -> Result<bool, JsError>
    );
    forward_host!(host_get_elem(h: HostHandle, idx: u32) -> Result<Value, JsError>);
    forward_host!(host_set_elem(h: HostHandle, idx: u32, val: Value) -> Result<bool, JsError>);
    forward_host!(host_call(h: HostHandle, this: Value, args: &[Value]) -> Result<Value, JsError>);
    forward_host!(
        host_call_method(
            h: HostHandle,
            recv: Value,
            key: Atom,
            args: &[Value],
        ) -> Option<Result<MethodCall, JsError>>
    );
    forward_host!(
        host_call_builtin(
            class: &str,
            key: &str,
            this: Value,
            args: &[Value],
        ) -> Option<Result<Value, JsError>>
    );
    forward_host!(host_instanceof(lhs: Value, h: HostHandle) -> Option<Result<bool, JsError>>);
    forward_host!(
        host_construct(h: HostHandle, new_target: Value, args: &[Value]) -> Result<Value, JsError>
    );
    forward_host!(
        host_get_prop_dynamic(h: HostHandle, recv: Value, key: Value) -> Result<Value, JsError>
    );
    forward_host!(host_has_prop(h: HostHandle, key: Value) -> Result<bool, JsError>);
    forward_host!(host_delete_prop(h: HostHandle, key: Value) -> Result<bool, JsError>);
    forward_host!(host_own_keys(h: HostHandle) -> Result<Vec<Value>, JsError>);
    forward_host!(
        host_get_own_prop_desc(h: HostHandle, key: Value) -> Result<Option<PropDesc>, JsError>
    );
    forward_host!(
        host_define_own_prop(h: HostHandle, key: Value, desc: PropDesc) -> Result<bool, JsError>
    );
    forward_host!(host_get_proto(h: HostHandle) -> Result<Option<ObjectId>, JsError>);
    forward_host!(host_set_proto(h: HostHandle, proto: Option<ObjectId>) -> Result<bool, JsError>);
    forward_host!(host_is_extensible(h: HostHandle) -> Result<bool, JsError>);

    fn before_gc(&mut self, vm: &mut Vm) {
        self.inner.before_gc(vm);
    }

    fn visit_roots(&mut self, vm: &Vm, visit: &mut dyn FnMut(Value)) {
        self.inner.visit_roots(vm, visit);
    }

    fn on_host_object_swept(&mut self, h: HostHandle) {
        self.swept.push(u64::from(h.raw()));
        self.inner.on_host_object_swept(h);
    }

    fn on_dom_node_swept(&mut self, payload: u64) {
        self.inner.on_dom_node_swept(payload);
    }

    fn on_promise_rejection(&mut self, vm: &mut Vm, promise: ObjectId, op: RejectionOp) {
        self.inner.on_promise_rejection(vm, promise, op);
    }

    fn now_ms(&self) -> f64 {
        self.inner.now_ms()
    }

    fn local_tz_offset_ms(&self, utc_ms: f64) -> i32 {
        self.inner.local_tz_offset_ms(utc_ms)
    }

    fn random_f64(&mut self) -> f64 {
        self.inner.random_f64()
    }

    fn queue_microtask(&mut self, vm: &mut Vm, job: Job) -> Option<()> {
        self.inner.queue_microtask(vm, job)
    }

    fn resolve_module(
        &mut self,
        spec: &str,
        referrer: Option<&str>,
        mod_type: Option<&str>,
    ) -> Result<String, String> {
        self.inner.resolve_module(spec, referrer, mod_type)
    }

    fn host_import_dynamic(
        &mut self,
        vm: &mut Vm,
        spec: Value,
        referrer: Option<&str>,
        opts: Value,
    ) -> Result<ObjectId, JsError> {
        self.inner.host_import_dynamic(vm, spec, referrer, opts)
    }
}

fn find(group: &mut [usize], mut x: usize) -> usize {
    while group[x] != x {
        group[x] = group[group[x]];
        x = group[x];
    }
    x
}

fn union(group: &mut [usize], a: usize, b: usize) {
    let (a, b) = (find(group, a), find(group, b));
    group[a] = b;
}

#[inline(never)]
fn tarjan_components(edges: &[Vec<usize>]) -> (Vec<usize>, usize) {
    const UNSEEN: usize = usize::MAX;
    let n = edges.len();
    let mut order = vec![UNSEEN; n];
    let mut low = vec![0; n];
    let mut on_stack = vec![false; n];
    let mut scc_of = vec![UNSEEN; n];
    let mut tarjan: Vec<usize> = Vec::new();
    let mut next = 0;
    let mut sccs = 0;
    for root in 0..n {
        if order[root] != UNSEEN {
            continue;
        }
        let mut call: Vec<(usize, usize)> = vec![(root, 0)];
        order[root] = next;
        low[root] = next;
        next += 1;
        tarjan.push(root);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut i)) = call.last_mut() {
            if let Some(&w) = edges[v].get(*i) {
                *i += 1;
                if order[w] == UNSEEN {
                    order[w] = next;
                    low[w] = next;
                    next += 1;
                    tarjan.push(w);
                    on_stack[w] = true;
                    call.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(order[w]);
                }
                continue;
            }
            call.pop();
            if let Some(&(u, _)) = call.last() {
                low[u] = low[u].min(low[v]);
            }
            if low[v] == order[v] {
                let split = tarjan
                    .iter()
                    .rposition(|&w| w == v)
                    .expect("an SCC root stays on the Tarjan stack");
                for w in tarjan.drain(split..) {
                    on_stack[w] = false;
                    scc_of[w] = sccs;
                }
                sccs += 1;
            }
        }
    }
    (scc_of, sccs)
}

#[inline(never)]
fn unify_shared_handles(handles: &[Vec<u64>], group: &mut [usize]) {
    let mut owner: HashMap<u64, usize> = HashMap::new();
    for (s, hs) in handles.iter().enumerate() {
        for &h in hs {
            if let Some(&o) = owner.get(&h) {
                union(group, s, o);
            } else {
                owner.insert(h, s);
            }
        }
    }
}

#[inline(never)]
fn sort_dedup<T: Ord>(items: &mut Vec<T>) {
    items.sort_unstable();
    items.dedup();
}

#[cfg(test)]
mod tests {
    use super::*;
    use wind::gc::RootScope;
    use wind::heap::{ObjHeader, ObjectKind, SlabClass};

    #[derive(Default)]
    struct RecordingHooks {
        swept: Vec<HostHandle>,
    }

    impl HostHooks<Vm> for RecordingHooks {
        fn on_host_object_swept(&mut self, handle: HostHandle) {
            self.swept.push(handle);
        }
    }

    struct EchoHost {
        reads: usize,
    }

    impl HostHooks<Vm> for EchoHost {
        fn host_get_prop(
            &mut self,
            _vm: &mut Vm,
            _h: HostHandle,
            _recv: Value,
            _key: Atom,
        ) -> Result<Value, JsError> {
            self.reads += 1;
            Ok(Value::from_i32(5))
        }
    }

    struct DomHooks {
        roots: Vec<Value>,
        swept: Vec<u64>,
    }

    impl HostHooks<Vm> for DomHooks {
        fn visit_roots(&mut self, _vm: &Vm, visit: &mut dyn FnMut(Value)) {
            for &value in &self.roots {
                visit(value);
            }
        }

        fn on_dom_node_swept(&mut self, payload: u64) {
            self.swept.push(payload);
        }
    }

    #[test]
    fn sccs_sharing_a_handle_share_a_group() {
        let edges = vec![Vec::new(), Vec::new()];
        let g = condense(vec![(1, 0), (2, 1)], &edges, vec![vec![7], vec![7]]);
        let (a, b) = (g.pins[0].1, g.pins[1].1);
        assert_ne!(a, b);
        assert_eq!(g.group[a], g.group[b]);
    }

    #[test]
    fn cycles_collapse_with_deduplicated_handles_and_children_first() {
        let edges = vec![vec![1, 1], vec![0, 2], vec![3], vec![2], vec![]];
        let owned = vec![vec![7, 7], vec![8], vec![9], vec![9], vec![10]];
        let g = condense(vec![(1, 0), (2, 1), (3, 2), (4, 3), (5, 4)], &edges, owned);
        let parent = g.pins[0].1;
        let child = g.pins[2].1;
        let isolated = g.pins[4].1;
        assert_eq!(parent, g.pins[1].1);
        assert_eq!(child, g.pins[3].1);
        assert_ne!(parent, child);
        assert!(child < parent);
        assert_eq!(g.handles[parent], vec![7, 8]);
        assert_eq!(g.handles[child], vec![9]);
        assert_eq!(g.children[parent], vec![child]);
        assert!(g.children[child].is_empty());
        assert_eq!(g.group[parent], g.group[child]);
        assert_ne!(g.group[parent], g.group[isolated]);
    }

    #[test]
    fn ephemeron_edge_places_the_value_handle_under_the_key_pin() {
        let key_pin = 7;
        let value_handle = 99;
        let g = condense(
            vec![(key_pin, 0)],
            &[vec![1], Vec::new()],
            vec![Vec::new(), vec![value_handle]],
        );
        let pin = g
            .pins
            .iter()
            .find_map(|&(raw, scc)| (raw == key_pin).then_some(scc))
            .expect("key pin");
        let mut under = Vec::new();
        let mut stack = vec![pin];
        while let Some(scc) = stack.pop() {
            under.extend(g.handles[scc].iter().copied());
            stack.extend(g.children[scc].iter().copied());
        }
        under.sort_unstable();
        assert_eq!(under, vec![value_handle]);
    }

    #[test]
    fn host_wind_cycle_exports_graph_and_sweeps_host_handle() {
        let mut heap = Heap::new();
        let a = heap.alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
        let b = heap.alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
        let mut host_header = ObjHeader::new(ObjectKind::Host);
        host_header.payload = u64::from(42u32);
        let host = heap.alloc_object(SlabClass::Class0, host_header);
        assert!(heap.set_inline(a, 0, Value::from_object(b)));
        assert!(heap.set_inline(b, 0, Value::from_object(a)));
        assert!(heap.set_inline(b, 1, Value::from_object(host)));
        let graph = export_gray_graph(&heap, &[a]);
        assert_eq!(graph.pins.len(), 1);
        assert_eq!(graph.pins[0].0, u64::from(a.raw()));
        let cycle = graph.pins[0].1;
        assert!(graph.handles[cycle].is_empty());
        assert_eq!(graph.children[cycle].len(), 1);
        let host_scc = graph.children[cycle][0];
        assert_eq!(graph.handles[host_scc], vec![42]);
        assert_eq!(graph.group[cycle], graph.group[host_scc]);
        let mut hooks = CycleHost::new(RecordingHooks::default());
        let stats = heap.collect::<Vm>(&mut hooks);
        assert!(!heap.is_live(a));
        assert!(!heap.is_live(b));
        assert!(!heap.is_live(host));
        assert_eq!(stats.objects_freed, 3);
        assert_eq!(hooks.swept(), &[42]);
        assert_eq!(hooks.inner().swept, vec![HostHandle::new(42)]);
        assert_eq!(hooks.take_swept(), vec![42]);
        assert!(hooks.swept().is_empty());
    }

    #[test]
    fn date_host_cycle_exports_graph_and_sweeps_host_handle() {
        let mut heap = Heap::new();
        let mut date_header = ObjHeader::new(ObjectKind::Date);
        date_header.payload = 1234f64.to_bits();
        let date = heap.alloc_object(SlabClass::Class2, date_header);
        let mut host_header = ObjHeader::new(ObjectKind::Host);
        host_header.payload = u64::from(77u32);
        let host = heap.alloc_object(SlabClass::Class0, host_header);
        assert!(heap.set_inline(date, 0, Value::from_object(host)));
        let graph = export_gray_graph(&heap, &[date]);
        assert_eq!(graph.pins.len(), 1);
        assert_eq!(graph.pins[0].0, u64::from(date.raw()));
        let date_scc = graph.pins[0].1;
        assert!(graph.handles[date_scc].is_empty());
        assert_eq!(graph.children[date_scc].len(), 1);
        let host_scc = graph.children[date_scc][0];
        assert_eq!(graph.handles[host_scc], vec![77]);
        assert_eq!(graph.group[date_scc], graph.group[host_scc]);
        let mut hooks = CycleHost::new(RecordingHooks::default());
        let stats = heap.collect::<Vm>(&mut hooks);
        assert!(!heap.is_live(date));
        assert!(!heap.is_live(host));
        assert_eq!(stats.objects_freed, 2);
        assert_eq!(hooks.swept(), &[77]);
    }

    #[test]
    fn rooted_wind_object_is_not_exported_and_survives() {
        let mut heap = Heap::new();
        let mut scope = RootScope::new(&mut heap);
        let rooted = scope
            .heap_mut()
            .alloc_object(SlabClass::Class2, ObjHeader::new(ObjectKind::Ordinary));
        scope.root_obj(rooted);
        let mut host_header = ObjHeader::new(ObjectKind::Host);
        host_header.payload = u64::from(9u32);
        let host = scope
            .heap_mut()
            .alloc_object(SlabClass::Class0, host_header);
        assert!(scope
            .heap_mut()
            .set_inline(rooted, 0, Value::from_object(host)));
        let graph = export_gray_graph(scope.heap(), &[rooted]);
        assert!(graph.pins.is_empty());
        assert!(graph.handles.is_empty());
        assert!(graph.children.is_empty());
        let mut hooks = CycleHost::new(RecordingHooks::default());
        let stats = scope.heap_mut().collect::<Vm>(&mut hooks);
        assert!(scope.heap().is_live(rooted));
        assert!(scope.heap().is_live(host));
        assert_eq!(stats.objects_freed, 0);
        assert!(hooks.swept().is_empty());
    }

    #[test]
    fn cycle_host_forwards_host_operations() {
        let mut wrapped = CycleHost::new(EchoHost { reads: 0 });
        let mut vm = Vm::new();
        let key = vm.intern("x");
        let value = wrapped
            .host_get_prop(&mut vm, HostHandle::new(1), Value::UNDEFINED, key)
            .expect("forwarded host read");
        assert_eq!(value.as_i32(), Some(5));
        assert_eq!(wrapped.inner().reads, 1);
        assert_eq!(wrapped.inner_mut().reads, 1);
    }

    #[test]
    fn cycle_host_forwards_visit_roots_and_on_dom_node_swept() {
        let mut vm = Vm::new();
        let kept = vm.alloc_dom_node(0xD0, None);
        let dead = vm.alloc_dom_node(0xD1, None);
        let mut wrapped = CycleHost::new(DomHooks {
            roots: vec![Value::from_object(kept)],
            swept: Vec::new(),
        });
        vm.collect_garbage(&mut wrapped);
        assert!(vm.heap.is_live(kept));
        assert!(!vm.heap.is_live(dead));
        assert_eq!(wrapped.inner().swept, [0xD1]);
        assert!(wrapped.swept().is_empty());

        wrapped.inner_mut().roots.clear();
        vm.collect_garbage(&mut wrapped);
        assert!(!vm.heap.is_live(kept));
        assert_eq!(wrapped.inner().swept, [0xD1, 0xD0]);
        assert!(wrapped.swept().is_empty());
    }
}
