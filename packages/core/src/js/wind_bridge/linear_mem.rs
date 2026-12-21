// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Published linear-memory view of the Wind heap for zero-crossing JS proxies.
//! The header holds a stable pointer to the cell slab, shape metadata and an
//! epoch bumped whenever the slab or GC state changes. JS reads it directly.
#![allow(dead_code)]

use std::collections::HashMap;

use wind::atom::Atom;
use wind::value::{ObjectId, ShapeId};
use wind::vm::Vm;

/// Shape ids below this value are reserved sentinels, not ordinary shapes.
pub const SHAPE_BASE: u32 = ShapeId::FIRST_DYNAMIC;
/// Words per published shape entry: parent, atom id, packed offset/flags.
pub const SHAPE_STRIDE: usize = 3;
/// Atom id sentinel for symbol-keyed properties.
pub const ATOM_SYMBOL: u32 = u32::MAX;

const HEADER_WORDS: usize = 16;
const H_EPOCH: usize = 0;
const H_SHAPE_EPOCH: usize = 1;
const H_CELLS_PTR: usize = 2;
const H_CELLS_LEN: usize = 3;
const H_ENTRY_PTR: usize = 4;
const H_ENTRY_COUNT: usize = 5;
const H_ATOM_DATA_PTR: usize = 6;
const H_ATOM_DATA_LEN: usize = 7;
const H_ATOM_META_PTR: usize = 8;
const H_ATOM_COUNT: usize = 9;
const H_ELEMENTS_EPOCH: usize = 10;
const H_MIRROR_PTR: usize = 11;
const H_MIRROR_META_PTR: usize = 12;
const H_GENERATION: usize = 13;

/// Maximum number of slots leased for JS-side numeric element mirrors.
pub const MIRROR_SLOTS: usize = 8;
/// Maximum elements per mirrored object.
pub const MIRROR_CAP: usize = 256;
/// Words per mirror slot: obj id, kind, len, dirty.
const MIRROR_META_STRIDE: usize = 4;

/// Direct element-buffer view for a Wind array object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ElementsView {
    /// Elements arena id stored in the object header.
    pub elements_id: u32,
    /// 1 for `PackedI32`, 2 for `PackedF64`.
    pub kind: u8,
    /// Byte offset of the element buffer inside wasm linear memory.
    pub ptr: usize,
    /// Element count.
    pub len: usize,
}

/// Stable linear-memory metadata shared with the JS proxy glue.
pub struct LinearMem {
    header: Box<[u32; HEADER_WORDS]>,
    cells_ptr: usize,
    cells_len: usize,
    gc_count: u64,
    epoch: u32,
    shape_epoch: u32,
    exported_shapes: u32,
    shape_entries: Vec<u32>,
    atom_ids: HashMap<String, u32>,
    atom_data: Vec<u8>,
    atom_meta: Vec<u32>,
    elements_epoch: u32,
    key_atoms: Vec<Atom>,
    mirror_values: Box<[f64; MIRROR_SLOTS * MIRROR_CAP]>,
    mirror_meta: Box<[u32; MIRROR_SLOTS * MIRROR_META_STRIDE]>,
    mirrors_active: bool,
    generation: u32,
}

impl Default for LinearMem {
    fn default() -> Self {
        Self::new()
    }
}

impl LinearMem {
    /// Creates empty metadata; the first sync publishes the heap layout.
    pub fn new() -> Self {
        let mirror_values = Box::new([0.0f64; MIRROR_SLOTS * MIRROR_CAP]);
        let mirror_meta = Box::new([0u32; MIRROR_SLOTS * MIRROR_META_STRIDE]);
        let mut header = Box::new([0u32; HEADER_WORDS]);
        header[H_MIRROR_PTR] = mirror_values.as_ptr() as usize as u32;
        header[H_MIRROR_META_PTR] = mirror_meta.as_ptr() as usize as u32;
        header[H_GENERATION] = 1;
        Self {
            header,
            cells_ptr: 0,
            cells_len: 0,
            gc_count: 0,
            epoch: 1,
            shape_epoch: 1,
            exported_shapes: SHAPE_BASE,
            shape_entries: Vec::new(),
            atom_ids: HashMap::new(),
            atom_data: Vec::new(),
            atom_meta: Vec::new(),
            elements_epoch: 1,
            key_atoms: Vec::new(),
            mirror_values,
            mirror_meta,
            mirrors_active: false,
            generation: 1,
        }
    }

    fn bump_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.header[H_GENERATION] = self.generation;
    }

    /// Returns the stable byte offset of the header in linear memory.
    #[inline]
    pub fn header_ptr(&self) -> usize {
        self.header.as_ptr() as usize
    }

    /// Returns the current heap epoch.
    #[inline]
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Returns the current shape-metadata epoch.
    #[inline]
    pub fn shape_epoch(&self) -> u32 {
        self.shape_epoch
    }

    /// Returns the published cell slab pointer and granule count.
    #[inline]
    pub fn cells(&self) -> (usize, usize) {
        (self.cells_ptr, self.cells_len)
    }

    fn bump_epoch(&mut self) {
        self.epoch = self.epoch.wrapping_add(1).max(1);
        self.header[H_EPOCH] = self.epoch;
        self.bump_generation();
    }

    /// Marks element-buffer metadata stale for JS element caches.
    pub fn bump_elements_epoch(&mut self) {
        self.elements_epoch = self.elements_epoch.wrapping_add(1).max(1);
        self.header[H_ELEMENTS_EPOCH] = self.elements_epoch;
        self.bump_generation();
    }

    /// Refreshes cells, GC and shape metadata; cheap when nothing changed.
    #[inline]
    pub fn sync(&mut self, vm: &Vm) {
        let (ptr, len) = vm.heap.cells_raw();
        let ptr = ptr as usize;
        if ptr != self.cells_ptr || len != self.cells_len {
            self.cells_ptr = ptr;
            self.cells_len = len;
            self.header[H_CELLS_PTR] = ptr as u32;
            self.header[H_CELLS_LEN] = len as u32;
            self.bump_epoch();
        }
        let gc = vm.heap.gc_count();
        if gc != self.gc_count {
            self.gc_count = gc;
            self.bump_epoch();
        }
        let shape_len = vm.heap.shapes.len() as u32;
        if shape_len > self.exported_shapes {
            self.export_shapes(vm, shape_len);
        }
    }

    fn export_shapes(&mut self, vm: &Vm, shape_len: u32) {
        let mut added = false;
        for id in self.exported_shapes..shape_len {
            let Some(shape) = vm.heap.shapes.shape(ShapeId(id)) else {
                break;
            };
            let parent = shape.parent().map_or(0, |parent| parent.0);
            let atom = shape.last_atom();
            let slot = shape.last_slot();
            let mut packed = u32::from(slot.offset) | (u32::from(slot.flags.0) << 16);
            let atom_id = if atom.is_string() {
                match vm.atoms.resolve(atom) {
                    Some(text) => self.atom_id(text),
                    None => ATOM_SYMBOL,
                }
            } else {
                packed |= 1 << 24;
                ATOM_SYMBOL
            };
            self.shape_entries
                .extend_from_slice(&[parent, atom_id, packed]);
            added = true;
        }
        if !added {
            return;
        }
        self.exported_shapes = shape_len;
        self.shape_epoch = self.shape_epoch.wrapping_add(1).max(1);
        self.header[H_SHAPE_EPOCH] = self.shape_epoch;
        self.header[H_ENTRY_PTR] = self.shape_entries.as_ptr() as usize as u32;
        self.header[H_ENTRY_COUNT] = shape_len - SHAPE_BASE;
        self.header[H_ATOM_DATA_PTR] = self.atom_data.as_ptr() as usize as u32;
        self.header[H_ATOM_DATA_LEN] = self.atom_data.len() as u32;
        self.header[H_ATOM_META_PTR] = self.atom_meta.as_ptr() as usize as u32;
        self.header[H_ATOM_COUNT] = (self.atom_meta.len() / 2) as u32;
        self.bump_generation();
    }

    fn atom_id(&mut self, text: &str) -> u32 {
        if let Some(&id) = self.atom_ids.get(text) {
            return id;
        }
        let id = (self.atom_meta.len() / 2) as u32;
        let offset = self.atom_data.len() as u32;
        self.atom_data.extend_from_slice(text.as_bytes());
        self.atom_meta.push(offset);
        self.atom_meta.push(text.len() as u32);
        self.atom_ids.insert(text.to_owned(), id);
        id
    }

    /// Interns a JS property key text and returns its one-based key id.
    pub fn intern_key(&mut self, vm: &mut Vm, text: &str) -> u32 {
        let atom = vm.intern(text);
        self.key_atoms.push(atom);
        self.key_atoms.len() as u32
    }

    /// Resolves a one-based key id previously returned by `intern_key`.
    #[inline]
    pub fn key_atom(&self, key_id: u32) -> Option<Atom> {
        let index = key_id.checked_sub(1)? as usize;
        self.key_atoms.get(index).copied()
    }

    /// Installs a numeric element mirror for `obj_id`, returning its slot.
    pub fn lease_mirror(&mut self, obj_id: u32, kind: u8, values: &[f64]) -> Option<u32> {
        if values.is_empty() || values.len() > MIRROR_CAP {
            return None;
        }
        let slot = (0..MIRROR_SLOTS)
            .find(|&idx| self.mirror_meta[idx * MIRROR_META_STRIDE + 2] == 0)
            .or_else(|| {
                (0..MIRROR_SLOTS).find(|&idx| {
                    self.mirror_meta[idx * MIRROR_META_STRIDE] == obj_id
                        && self.mirror_meta[idx * MIRROR_META_STRIDE + 2] != 0
                })
            })?;
        let meta = slot * MIRROR_META_STRIDE;
        self.mirror_meta[meta] = obj_id;
        self.mirror_meta[meta + 1] = u32::from(kind);
        self.mirror_meta[meta + 2] = values.len() as u32;
        self.mirror_meta[meta + 3] = 0;
        let base = slot * MIRROR_CAP;
        self.mirror_values[base..base + values.len()].copy_from_slice(values);
        self.mirrors_active = true;
        Some(slot as u32 + 1)
    }

    /// Removes dirty mirror values and returns them for writeback.
    pub fn take_dirty_mirrors(&mut self) -> Vec<(u32, Vec<f64>)> {
        if !self.mirrors_active {
            return Vec::new();
        }
        let mut out = Vec::new();
        for slot in 0..MIRROR_SLOTS {
            let meta = slot * MIRROR_META_STRIDE;
            if self.mirror_meta[meta + 3] == 0 {
                continue;
            }
            let len = self.mirror_meta[meta + 2] as usize;
            if len == 0 || len > MIRROR_CAP {
                continue;
            }
            self.mirror_meta[meta + 3] = 0;
            let base = slot * MIRROR_CAP;
            out.push((
                self.mirror_meta[meta],
                self.mirror_values[base..base + len].to_vec(),
            ));
        }
        out
    }

    /// Returns whether any JS-side element mirror lease is live.
    #[inline]
    pub fn mirrors_active(&self) -> bool {
        self.mirrors_active
    }

    /// Drops every mirror lease and tells JS its caches are stale.
    pub fn invalidate_mirrors(&mut self) {
        if !self.mirrors_active {
            return;
        }
        self.mirrors_active = false;
        for meta in self.mirror_meta.iter_mut() {
            *meta = 0;
        }
        self.bump_elements_epoch();
    }

    /// Returns direct element-buffer metadata for a Wind array object.
    pub fn elements_info(&self, vm: &Vm, obj_id: u32) -> Option<ElementsView> {
        let id = ObjectId::from_raw(obj_id)?;
        let header = vm.heap.header(id);
        let elements = header.elements?;
        if let Some((ptr, len)) = vm.heap.elements_i32_raw(elements) {
            return Some(ElementsView {
                elements_id: elements.raw(),
                kind: 1,
                ptr: ptr as usize,
                len,
            });
        }
        let (ptr, len) = vm.heap.elements_f64_raw(elements)?;
        Some(ElementsView {
            elements_id: elements.raw(),
            kind: 2,
            ptr: ptr as usize,
            len,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    #[derive(Clone, Default)]
    #[allow(clippy::type_complexity)]
    struct FakeBackend {
        gets: Rc<Cell<u32>>,
        sets: Rc<Cell<u32>>,
        value: Rc<Cell<f64>>,
        leaseable: bool,
        ran_js: bool,
        snapshot: Rc<RefCell<Option<IndexSnapshot>>>,
        index_snaps: Rc<Cell<u32>>,
        key_reads: u32,
        desc_reads: u32,
        flushed: Rc<RefCell<Option<(u8, Vec<f64>)>>>,
    }

    impl V8HostCallbacks for FakeBackend {
        fn intern_key(&mut self, _key: &str) -> u32 {
            1
        }
        fn intern_string(&mut self, _vm: &mut Vm, _units: &[u16]) -> Value {
            Value::UNDEFINED
        }
        fn string_units(&self, _vm: &Vm, _id: StringId) -> Vec<u16> {
            Vec::new()
        }
        fn host_fn_value(&mut self, _vm: &mut Vm, _slot: u32) -> Value {
            Value::UNDEFINED
        }
        fn get_prop(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _recv: Value,
            _key_id: u32,
        ) -> Result<(Value, HostPropInfo), JsError> {
            self.gets.set(self.gets.get() + 1);
            let info = HostPropInfo {
                writable: true,
                enumerable: true,
                configurable: true,
                leaseable: self.leaseable,
                is_fn: false,
                fn_slot: 0,
                ran_js: self.ran_js,
            };
            Ok((Value::from_number(self.value.get()), info))
        }
        fn get_prop_value(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _recv: Value,
            _key: Value,
        ) -> Result<Value, JsError> {
            Ok(Value::from_number(self.value.get()))
        }
        fn set_prop(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _key_id: u32,
            value: Value,
        ) -> Result<bool, JsError> {
            self.sets.set(self.sets.get() + 1);
            self.value.set(number_of(value).unwrap_or(0.0));
            Ok(true)
        }
        fn get_elem(&mut self, _vm: &mut Vm, _slot: u32, _idx: u32) -> Result<Value, JsError> {
            Ok(Value::from_number(self.value.get()))
        }
        fn set_elem(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _idx: u32,
            value: Value,
        ) -> Result<bool, JsError> {
            self.sets.set(self.sets.get() + 1);
            self.value.set(number_of(value).unwrap_or(0.0));
            Ok(true)
        }
        fn call(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _this: Value,
            _args: &[Value],
        ) -> Result<Value, JsError> {
            Ok(Value::UNDEFINED)
        }
        fn construct(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _args: &[Value],
            _new_target: Value,
        ) -> Result<Value, JsError> {
            Ok(Value::UNDEFINED)
        }
        fn has_key(&mut self, _vm: &mut Vm, _slot: u32, _key: Value) -> Result<bool, JsError> {
            Ok(false)
        }
        fn delete_key(&mut self, _vm: &mut Vm, _slot: u32, _key: Value) -> Result<bool, JsError> {
            Ok(false)
        }
        fn own_keys(&mut self, vm: &mut Vm, _slot: u32) -> Result<HostOwnKeys, JsError> {
            self.key_reads += 1;
            Ok(HostOwnKeys {
                keys: vec![Value::from_string(vm.heap.alloc_latin1(b"cached"))],
                ran_js: false,
            })
        }
        fn get_own_desc(
            &mut self,
            vm: &mut Vm,
            _slot: u32,
            _key: Value,
        ) -> Result<HostOwnDesc, JsError> {
            self.desc_reads += 1;
            let getter = vm.alloc_host_object(HostHandle::new(20), true);
            let setter = vm.alloc_host_object(HostHandle::new(21), true);
            Ok(HostOwnDesc {
                desc: Some(PropDesc::accessor(getter, setter, true, true)),
                ran_js: false,
            })
        }
        fn define_own(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _key: Value,
            _desc: PropDesc,
        ) -> Result<bool, JsError> {
            Ok(false)
        }
        fn get_proto(&mut self, _vm: &mut Vm, _slot: u32) -> Result<Option<ObjectId>, JsError> {
            Ok(None)
        }
        fn set_proto(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            _proto: Option<ObjectId>,
        ) -> Result<bool, JsError> {
            Ok(false)
        }
        fn is_extensible(&mut self, _vm: &mut Vm, _slot: u32) -> Result<bool, JsError> {
            Ok(true)
        }
        fn index_snapshot(&mut self, _vm: &mut Vm, _slot: u32) -> Option<IndexSnapshot> {
            self.index_snaps.set(self.index_snaps.get() + 1);
            self.snapshot.borrow().clone()
        }
        fn index_flush(
            &mut self,
            _vm: &mut Vm,
            _slot: u32,
            kind: u8,
            values: &[f64],
        ) -> Result<(), JsError> {
            *self.flushed.borrow_mut() = Some((kind, values.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn reflection_cache_releases_its_handles_at_the_checkpoint() {
        let mut host = WindBridgeHost::new(FakeBackend::default());
        let mut vm = Vm::new();
        let handle = HostHandle::new(1);
        let key = host.host_own_keys(&mut vm, handle).unwrap()[0];
        let desc = host
            .host_get_own_prop_desc(&mut vm, handle, key)
            .unwrap()
            .unwrap();
        let getter = desc.get.unwrap().as_object().unwrap();
        let setter = desc.set.unwrap().as_object().unwrap();
        vm.collect_garbage(&mut host);
        assert!(vm.heap.is_live(getter));
        assert!(vm.heap.is_live(setter));
        host.host_own_keys(&mut vm, handle).unwrap();
        host.host_get_own_prop_desc(&mut vm, handle, key).unwrap();
        assert_eq!(
            (host.backend().key_reads, host.backend().desc_reads),
            (1, 1)
        );

        wind::finish_job(&mut vm, &mut host, Value::UNDEFINED, 64).unwrap();
        vm.collect_garbage(&mut host);
        assert!(!vm.heap.is_live(getter));
        assert!(!vm.heap.is_live(setter));
        let key = host.host_own_keys(&mut vm, handle).unwrap()[0];
        host.host_get_own_prop_desc(&mut vm, handle, key).unwrap();
        assert_eq!(
            (host.backend().key_reads, host.backend().desc_reads),
            (2, 2)
        );
    }

    #[test]
    fn leased_read_and_write_flush_once_at_v8_exit() {
        let mut host = WindBridgeHost::new(FakeBackend {
            leaseable: true,
            ..FakeBackend::default()
        });
        let mut vm = Vm::new();
        let atom = vm.intern("x");
        let handle = HostHandle::new(1);
        host.backend().value.set(5.0);
        let first = host
            .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap();
        let second = host
            .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap();
        assert_eq!(first, second);
        assert_eq!(host.backend().gets.get(), 1);
        assert!(host
            .host_set_prop(&mut vm, handle, Value::UNDEFINED, atom, Value::from_i32(7))
            .unwrap());
        assert_eq!(host.backend().sets.get(), 0);
        let third = host
            .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap();
        assert_eq!(third, Value::from_i32(7));
        host.v8_exit(&mut vm).unwrap();
        assert_eq!(host.backend().sets.get(), 1);
        assert_eq!(host.backend().value.get(), 7.0);
        let fourth = host
            .host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap();
        assert_eq!(fourth, Value::from_i32(7));
        assert_eq!(host.backend().gets.get(), 2);
    }

    #[test]
    fn negative_control_accessor_read_is_not_leased() {
        let mut host = WindBridgeHost::new(FakeBackend {
            leaseable: false,
            ran_js: true,
            ..FakeBackend::default()
        });
        let mut vm = Vm::new();
        let atom = vm.intern("next");
        let handle = HostHandle::new(2);
        host.backend().value.set(1.0);
        host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap();
        host.host_get_prop(&mut vm, handle, Value::UNDEFINED, atom)
            .unwrap();
        assert_eq!(host.backend().gets.get(), 2);
        host.host_set_prop(&mut vm, handle, Value::UNDEFINED, atom, Value::from_i32(4))
            .unwrap();
        assert_eq!(host.backend().sets.get(), 1);
    }

    #[test]
    fn index_lease_reads_locally_and_flushes_on_exit() {
        let snapshot = IndexSnapshot {
            kind: 2,
            values: vec![1.0, 2.0],
        };
        let mut host = WindBridgeHost::new(FakeBackend {
            leaseable: true,
            snapshot: Rc::new(RefCell::new(Some(snapshot))),
            ..FakeBackend::default()
        });
        let mut vm = Vm::new();
        let handle = HostHandle::new(3);
        assert_eq!(
            host.host_get_elem(&mut vm, handle, 1).unwrap(),
            Value::from_i32(2)
        );
        assert_eq!(
            host.host_get_elem(&mut vm, handle, 1).unwrap(),
            Value::from_i32(2)
        );
        assert_eq!(host.backend().index_snaps.get(), 1);
        assert!(host
            .host_set_elem(&mut vm, handle, 1, Value::from_f64(3.5))
            .unwrap());
        assert_eq!(
            host.host_get_elem(&mut vm, handle, 1).unwrap(),
            Value::from_f64(3.5)
        );
        assert_eq!(host.backend().sets.get(), 0);
        host.v8_exit(&mut vm).unwrap();
        let flushed = host.backend().flushed.borrow().clone().unwrap();
        assert_eq!(flushed, (2, vec![1.0, 3.5]));
    }
}
