// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! V8 buffer/view intrinsics, host byte windows, lengths, and identity mapping.

use std::collections::HashMap;
use std::rc::Rc;

use js_sys::{Function, Object, Reflect};
use wasm_bindgen::{JsCast, JsValue};
use wind::builtins::typed_array::view as wind_buffer;
use wind::builtins::typed_array_ops::TypedArrayKind;
use wind::heap::ObjectKind;
use wind::host::{HostHandle, HostHooks};
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

use super::handles::{SharedRef, VmSwap};

/// Size of one cached host byte window.
pub(crate) const BUFFER_WINDOW_BYTES: u32 = 4096;

const TYPED_NAMES: [&str; 12] = [
    "Int8Array",
    "Uint8Array",
    "Uint8ClampedArray",
    "Int16Array",
    "Uint16Array",
    "Int32Array",
    "Uint32Array",
    "Float32Array",
    "Float64Array",
    "Float16Array",
    "BigInt64Array",
    "BigUint64Array",
];

const TYPED_METHODS: [&str; 30] = [
    "at",
    "set",
    "subarray",
    "slice",
    "fill",
    "copyWithin",
    "reverse",
    "sort",
    "indexOf",
    "lastIndexOf",
    "includes",
    "join",
    "toLocaleString",
    "map",
    "filter",
    "reduce",
    "reduceRight",
    "forEach",
    "every",
    "some",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
    "toReversed",
    "toSorted",
    "with",
    "keys",
    "values",
    "entries",
];

const AB_METHODS: [&str; 4] = ["slice", "resize", "transfer", "transferToFixedLength"];
const SAB_METHODS: [&str; 2] = ["slice", "grow"];

/// V8 built-ins captured once before page script runs.
pub(crate) struct BinaryIntrinsics {
    pub(crate) reflect_apply: Function,
    pub(crate) reflect_construct: Function,
    pub(crate) reflect_get: Function,
    pub(crate) reflect_set: Function,
    pub(crate) array_is_view: Function,
    pub(crate) object_ctor: Function,
    pub(crate) array_ctor: Function,
    pub(crate) ab_ctor: Function,
    pub(crate) sab_ctor: Option<Function>,
    pub(crate) dv_ctor: Function,
    pub(crate) typed_ctors: [Option<Function>; 12],
    is_prototype_of: Function,
    ab_proto: JsValue,
    sab_proto: Option<JsValue>,
    pub(crate) ab_byte_length: Function,
    pub(crate) ab_max_byte_length: Option<Function>,
    pub(crate) ab_resizable: Option<Function>,
    pub(crate) ab_detached: Option<Function>,
    pub(crate) sab_byte_length: Option<Function>,
    pub(crate) sab_max_byte_length: Option<Function>,
    pub(crate) sab_growable: Option<Function>,
    pub(crate) ta_length: Function,
    pub(crate) ta_byte_offset: Function,
    pub(crate) ta_buffer: Function,
    pub(crate) ta_tag: Option<Function>,
    pub(crate) dv_byte_length: Function,
    pub(crate) dv_byte_offset: Function,
    pub(crate) dv_buffer: Function,
    pub(crate) wasm_memory_buffer: Option<Function>,
    pub(crate) typed_methods: HashMap<&'static str, Function>,
    pub(crate) ab_methods: HashMap<&'static str, Function>,
    pub(crate) sab_methods: HashMap<&'static str, Function>,
}

fn global_value(name: &str) -> Option<JsValue> {
    Reflect::get(&super::global_this(), &JsValue::from_str(name)).ok()
}

fn get_function(obj: &JsValue, name: &str) -> Option<Function> {
    Reflect::get(obj, &JsValue::from_str(name))
        .ok()?
        .dyn_into()
        .ok()
}

fn descriptor_value(proto: &JsValue, key: &JsValue) -> Option<JsValue> {
    let desc = Reflect::get_own_property_descriptor(proto.unchecked_ref::<Object>(), key).ok()?;
    if !desc.is_object() {
        return None;
    }
    Reflect::get(&desc, &JsValue::from_str("value"))
        .ok()
        .filter(|value| value.is_function())
}

fn descriptor_getter(proto: &JsValue, key: &JsValue) -> Option<Function> {
    let desc = Reflect::get_own_property_descriptor(proto.unchecked_ref::<Object>(), key).ok()?;
    if !desc.is_object() {
        return None;
    }
    Reflect::get(&desc, &JsValue::from_str("get"))
        .ok()?
        .dyn_into()
        .ok()
}

fn capture_getter(proto: &JsValue, name: &str) -> Option<Function> {
    descriptor_getter(proto, &JsValue::from_str(name))
}

fn capture_method(proto: &JsValue, name: &str) -> Option<Function> {
    descriptor_value(proto, &JsValue::from_str(name))?
        .dyn_into()
        .ok()
}

fn capture_methods(proto: &JsValue, names: &[&'static str]) -> HashMap<&'static str, Function> {
    let mut methods = HashMap::new();
    for name in names {
        if let Some(method) = capture_method(proto, name) {
            methods.insert(*name, method);
        }
    }
    methods
}

impl BinaryIntrinsics {
    pub(crate) fn capture() -> Option<Rc<Self>> {
        let global = super::global_this();
        let reflect = Reflect::get(&global, &JsValue::from_str("Reflect")).ok()?;
        let reflect_apply = get_function(&reflect, "apply")?;
        let reflect_construct = get_function(&reflect, "construct")?;
        let reflect_get = get_function(&reflect, "get")?;
        let reflect_set = get_function(&reflect, "set")?;
        let object_ctor = global_value("Object")?.dyn_into().ok()?;
        let array_ctor = global_value("Array")?.dyn_into().ok()?;
        let object_proto =
            Reflect::get(&global_value("Object")?, &JsValue::from_str("prototype")).ok()?;
        let is_prototype_of = capture_method(&object_proto, "isPrototypeOf")?;
        let ab_ctor_value = global_value("ArrayBuffer")?;
        let ab_ctor: Function = ab_ctor_value.clone().dyn_into().ok()?;
        let ab_proto = Reflect::get(&ab_ctor_value, &JsValue::from_str("prototype")).ok()?;
        let array_is_view = get_function(&ab_ctor_value, "isView")?;
        let ab_byte_length = capture_getter(&ab_proto, "byteLength")?;
        let ab_max_byte_length = capture_getter(&ab_proto, "maxByteLength");
        let ab_resizable = capture_getter(&ab_proto, "resizable");
        let ab_detached = capture_getter(&ab_proto, "detached");
        let dv_ctor_value = global_value("DataView")?;
        let dv_ctor: Function = dv_ctor_value.clone().dyn_into().ok()?;
        let dv_proto = Reflect::get(&dv_ctor_value, &JsValue::from_str("prototype")).ok()?;
        let dv_byte_length = capture_getter(&dv_proto, "byteLength")?;
        let dv_byte_offset = capture_getter(&dv_proto, "byteOffset")?;
        let dv_buffer = capture_getter(&dv_proto, "buffer")?;
        let mut typed_ctors: [Option<Function>; 12] = std::array::from_fn(|_| None);
        for (code, name) in TYPED_NAMES.iter().enumerate() {
            typed_ctors[code] = global_value(name).and_then(|value| value.dyn_into().ok());
        }
        let uint8_ctor = typed_ctors[1].clone()?;
        let uint8_proto =
            Reflect::get(&JsValue::from(uint8_ctor), &JsValue::from_str("prototype")).ok()?;
        let ta_proto: JsValue =
            js_sys::Object::get_prototype_of(uint8_proto.unchecked_ref::<Object>()).into();
        let ta_length = capture_getter(&ta_proto, "length")?;
        let ta_byte_offset = capture_getter(&ta_proto, "byteOffset")?;
        let ta_buffer = capture_getter(&ta_proto, "buffer")?;
        let ta_tag = descriptor_getter(&ta_proto, &js_sys::Symbol::to_string_tag().into());
        let ta_methods = capture_methods(&ta_proto, &TYPED_METHODS);
        let ab_methods = capture_methods(&ab_proto, &AB_METHODS);
        let (sab_ctor, sab_proto) = match global_value("SharedArrayBuffer") {
            Some(value) => match value.clone().dyn_into::<Function>() {
                Ok(ctor) => {
                    let proto = Reflect::get(&value, &JsValue::from_str("prototype")).ok()?;
                    (Some(ctor), Some(proto))
                }
                Err(_) => (None, None),
            },
            None => (None, None),
        };
        let sab_byte_length = sab_proto
            .as_ref()
            .and_then(|p| capture_getter(p, "byteLength"));
        let sab_max_byte_length = sab_proto
            .as_ref()
            .and_then(|p| capture_getter(p, "maxByteLength"));
        let sab_growable = sab_proto
            .as_ref()
            .and_then(|p| capture_getter(p, "growable"));
        let sab_methods = sab_proto
            .as_ref()
            .map_or_else(HashMap::new, |p| capture_methods(p, &SAB_METHODS));
        let wasm_memory_buffer = global_value("WebAssembly")
            .and_then(|wasm| Reflect::get(&wasm, &JsValue::from_str("Memory")).ok())
            .and_then(|memory| Reflect::get(&memory, &JsValue::from_str("prototype")).ok())
            .and_then(|proto| capture_getter(&proto, "buffer"));
        Some(Rc::new(Self {
            reflect_apply,
            reflect_construct,
            reflect_get,
            reflect_set,
            array_is_view,
            object_ctor,
            array_ctor,
            ab_ctor,
            sab_ctor,
            dv_ctor,
            typed_ctors,
            is_prototype_of,
            ab_proto,
            sab_proto,
            ab_byte_length,
            ab_max_byte_length,
            ab_resizable,
            ab_detached,
            sab_byte_length,
            sab_max_byte_length,
            sab_growable,
            ta_length,
            ta_byte_offset,
            ta_buffer,
            ta_tag,
            dv_byte_length,
            dv_byte_offset,
            dv_buffer,
            wasm_memory_buffer,
            typed_methods: ta_methods,
            ab_methods,
            sab_methods,
        }))
    }

    pub(crate) fn apply(
        &self,
        func: &Function,
        this: &JsValue,
        args: &JsValue,
    ) -> Result<JsValue, JsValue> {
        self.reflect_apply
            .call3(&JsValue::UNDEFINED, func.as_ref(), this, args)
    }

    pub(crate) fn construct(&self, ctor: &Function, args: &JsValue) -> Result<JsValue, JsValue> {
        self.reflect_construct
            .call2(&JsValue::UNDEFINED, ctor.as_ref(), args)
    }

    fn new_array(&self, len: usize) -> Option<JsValue> {
        self.array_ctor
            .call1(&JsValue::UNDEFINED, &JsValue::from_f64(len as f64))
            .ok()
    }

    fn set_index(&self, array: &JsValue, index: usize, value: &JsValue) -> Option<()> {
        self.reflect_set
            .call3(
                &JsValue::UNDEFINED,
                array,
                &JsValue::from_f64(index as f64),
                value,
            )
            .ok()?;
        Some(())
    }

    pub(crate) fn args(&self, values: &[JsValue]) -> Option<JsValue> {
        let array = self.new_array(values.len())?;
        for (index, value) in values.iter().enumerate() {
            self.set_index(&array, index, value)?;
        }
        Some(array)
    }

    fn getter_u32(&self, getter: &Function, this: &JsValue) -> Option<u32> {
        let value = getter.call0(this).ok()?;
        let number = value.as_f64()?;
        if !number.is_finite() || number < 0.0 || number > f64::from(u32::MAX) {
            return None;
        }
        if number.fract() != 0.0 {
            return None;
        }
        Some(number as u32)
    }

    fn getter_bool(&self, getter: &Function, this: &JsValue) -> Option<bool> {
        getter.call0(this).ok()?.as_bool()
    }

    fn optional_u32(&self, getter: Option<&Function>, this: &JsValue) -> Option<u32> {
        self.getter_u32(getter?, this)
    }

    /// Tells ordinary objects from buffers without the exception of the exact check below, which
    /// costs about 60 microseconds. It misses only a buffer whose prototype the page replaced.
    fn inherits_from_buffer(&self, value: &JsValue) -> bool {
        let inherits = |proto: &JsValue| {
            self.is_prototype_of
                .call1(proto, value)
                .is_ok_and(|found| found.is_truthy())
        };
        inherits(&self.ab_proto) || self.sab_proto.as_ref().is_some_and(inherits)
    }

    pub(crate) fn is_shared_buffer(&self, value: &JsValue) -> Option<bool> {
        if self.ab_byte_length.call0(value).is_ok() {
            return Some(false);
        }
        let sab = self.sab_byte_length.as_ref()?;
        sab.call0(value).ok().map(|_| true)
    }

    fn read_buffer_len(&self, value: &JsValue) -> Option<u32> {
        if let Some(len) = self.getter_u32(&self.ab_byte_length, value) {
            return Some(len);
        }
        self.optional_u32(self.sab_byte_length.as_ref(), value)
    }

    fn buffer_max_len(&self, value: &JsValue, shared: bool, len: u32) -> u32 {
        let getter = if shared {
            self.sab_max_byte_length.as_ref()
        } else {
            self.ab_max_byte_length.as_ref()
        };
        self.getter_u32(getter.unwrap_or(&self.ab_byte_length), value)
            .unwrap_or(len)
    }

    fn buffer_resizable(&self, value: &JsValue) -> bool {
        self.ab_resizable
            .as_ref()
            .and_then(|getter| self.getter_bool(getter, value))
            .unwrap_or(false)
    }

    fn buffer_growable(&self, value: &JsValue) -> bool {
        self.sab_growable
            .as_ref()
            .and_then(|getter| self.getter_bool(getter, value))
            .unwrap_or(false)
    }

    fn buffer_detached(&self, value: &JsValue, len: u32, previous: Option<u32>) -> bool {
        if let Some(getter) = &self.ab_detached {
            if let Some(detached) = self.getter_bool(getter, value) {
                return detached;
            }
        }
        len == 0 && previous.is_some_and(|previous| previous > 0)
    }

    fn typed_kind(&self, value: &JsValue) -> Option<u8> {
        let getter = self.ta_tag.as_ref()?;
        let tag = getter.call0(value).ok()?;
        let name = tag.as_string()?;
        TYPED_NAMES
            .iter()
            .position(|known| *known == name)
            .map(|i| i as u8)
    }
}

struct CachedBuffer {
    len: u32,
    detached: bool,
    epoch: u64,
}

pub(crate) struct BufferWindow {
    start: u32,
    bytes: Vec<u8>,
    dirty_lo: u32,
    dirty_hi: u32,
    view: js_sys::Uint8Array,
}

/// Per-realm binary bridge state: windows, lengths, and V8/Wind identity maps.
pub(crate) struct BinaryState {
    pub(crate) intrinsics: Option<Rc<BinaryIntrinsics>>,
    pub(crate) binary_by_v8: HashMap<u32, ObjectId>,
    buffer_lens: HashMap<u32, CachedBuffer>,
    buffer_windows: HashMap<u32, BufferWindow>,
    pub(crate) v8_epoch: u64,
}

impl BinaryState {
    pub(crate) fn new(intrinsics: Option<Rc<BinaryIntrinsics>>) -> Self {
        Self {
            intrinsics,
            binary_by_v8: HashMap::new(),
            buffer_lens: HashMap::new(),
            buffer_windows: HashMap::new(),
            v8_epoch: 1,
        }
    }

    pub(crate) fn release(&mut self, raw: u32) {
        if let Some(window) = self.buffer_windows.remove(&raw) {
            if let Some(intrinsics) = self.intrinsics.as_ref() {
                flush_window(intrinsics, &window);
            }
        }
        self.binary_by_v8.remove(&raw);
        self.buffer_lens.remove(&raw);
    }
}

/// Flushes dirty window bytes to V8 and discards every cached window.
pub(crate) fn before_v8_entry(shared: &SharedRef) {
    let intrinsics = shared.borrow().binary.intrinsics.clone();
    let windows = std::mem::take(&mut shared.borrow_mut().binary.buffer_windows);
    if let Some(intrinsics) = intrinsics {
        for window in windows.into_values() {
            flush_window(&intrinsics, &window);
        }
    }
}

/// Drops cached windows after V8 code may have mutated a buffer.
pub(crate) fn after_v8_call(shared: &SharedRef) {
    let mut shared_state = shared.borrow_mut();
    shared_state.binary.buffer_windows.clear();
    let next = shared_state.binary.v8_epoch.wrapping_add(1).max(1);
    shared_state.binary.v8_epoch = next;
}

/// Drops cached windows after a read-only V8 entry.
pub(crate) fn after_v8_read(shared: &SharedRef) {
    shared.borrow_mut().binary.buffer_windows.clear();
}

/// Flushes dirty windows before a V8 entry and drops windows after it.
pub(crate) struct BinaryCrossing<'a> {
    shared: &'a SharedRef,
    bump: bool,
}

impl<'a> BinaryCrossing<'a> {
    pub(crate) fn enter(shared: &'a SharedRef, bump: bool) -> Self {
        before_v8_entry(shared);
        Self { shared, bump }
    }
}

impl Drop for BinaryCrossing<'_> {
    fn drop(&mut self) {
        if self.bump {
            after_v8_call(self.shared);
        } else {
            after_v8_read(self.shared);
        }
    }
}

fn wasm_memory_view(intrinsics: &BinaryIntrinsics, ptr: *const u8, len: usize) -> Option<JsValue> {
    let memory = wasm_bindgen::memory();
    let buffer = match &intrinsics.wasm_memory_buffer {
        Some(getter) => getter.call0(&memory).ok()?,
        None => intrinsics
            .reflect_get
            .call2(&JsValue::UNDEFINED, &memory, &JsValue::from_str("buffer"))
            .ok()?,
    };
    let args = intrinsics.args(&[
        buffer,
        JsValue::from_f64(f64::from(ptr as u32)),
        JsValue::from_f64(len as f64),
    ])?;
    let ctor = intrinsics.typed_ctors[1].as_ref()?;
    intrinsics.construct(ctor, &args).ok()
}

fn copy_view_to_rust(intrinsics: &BinaryIntrinsics, view: &JsValue, dst: &mut [u8]) -> bool {
    let Some(dst_view) = wasm_memory_view(intrinsics, dst.as_mut_ptr(), dst.len()) else {
        return false;
    };
    let Some(args) = intrinsics.args(std::slice::from_ref(view)) else {
        return false;
    };
    let Some(set) = intrinsics.typed_methods.get("set") else {
        return false;
    };
    intrinsics.apply(set, &dst_view, &args).is_ok()
}

fn copy_rust_to_view(intrinsics: &BinaryIntrinsics, src: &[u8], view: &JsValue) -> bool {
    let Some(src_view) = wasm_memory_view(intrinsics, src.as_ptr(), src.len()) else {
        return false;
    };
    let Some(args) = intrinsics.args(&[src_view]) else {
        return false;
    };
    let Some(set) = intrinsics.typed_methods.get("set") else {
        return false;
    };
    intrinsics.apply(set, view, &args).is_ok()
}

fn flush_window(intrinsics: &BinaryIntrinsics, window: &BufferWindow) {
    if window.dirty_hi <= window.dirty_lo {
        return;
    }
    let lo = window.dirty_lo as usize;
    let hi = window.dirty_hi as usize;
    if lo >= hi || hi > window.bytes.len() {
        return;
    }
    let view_js: &JsValue = window.view.unchecked_ref();
    let view_len = intrinsics
        .getter_u32(&intrinsics.ta_length, view_js)
        .unwrap_or(0);
    if window.dirty_hi > view_len {
        return;
    }
    let Some(src) = wasm_memory_view(intrinsics, &window.bytes[lo], hi - lo) else {
        return;
    };
    let Some(args) = intrinsics.args(&[src, JsValue::from_f64(f64::from(window.dirty_lo))]) else {
        return;
    };
    let Some(set) = intrinsics.typed_methods.get("set") else {
        return;
    };
    let _ = intrinsics.apply(set, view_js, &args);
}

/// Returns the live byte length and detached state of a V8 buffer handle.
pub(crate) fn host_buffer_len(shared: &SharedRef, raw: u32) -> Option<(u32, bool)> {
    let epoch = shared.borrow().binary.v8_epoch;
    {
        let state = shared.borrow();
        if let Some(cached) = state.binary.buffer_lens.get(&raw) {
            if cached.epoch == epoch {
                return Some((cached.len, cached.detached));
            }
        }
    }
    let intrinsics = shared.borrow().binary.intrinsics.clone()?;
    let value = shared.borrow().lookup(raw)?;
    let previous = shared.borrow().binary.buffer_lens.get(&raw).map(|c| c.len);
    let (len, detached) = {
        let _guard = BinaryCrossing::enter(shared, false);
        let len = intrinsics.read_buffer_len(&value)?;
        let detached = intrinsics.buffer_detached(&value, len, previous);
        (len, detached)
    };
    let epoch = shared.borrow().binary.v8_epoch;
    shared.borrow_mut().binary.buffer_lens.insert(
        raw,
        CachedBuffer {
            len,
            detached,
            epoch,
        },
    );
    Some((len, detached))
}

/// Returns the live `(length, byteOffset)` of an external view handle.
pub(crate) fn host_view_len(
    shared: &SharedRef,
    handle: HostHandle,
    is_data_view: bool,
) -> Option<(u32, u32)> {
    let intrinsics = shared.borrow().binary.intrinsics.clone()?;
    let value = shared.borrow().lookup(handle.raw())?;
    let _guard = BinaryCrossing::enter(shared, false);
    let (len_getter, offset_getter) = if is_data_view {
        (&intrinsics.dv_byte_length, &intrinsics.dv_byte_offset)
    } else {
        (&intrinsics.ta_length, &intrinsics.ta_byte_offset)
    };
    let len = intrinsics.getter_u32(len_getter, &value)?;
    let offset = intrinsics.getter_u32(offset_getter, &value)?;
    Some((len, offset))
}

fn window_range(shared: &SharedRef, raw: u32, offset: u32) -> Option<(u32, u32)> {
    let state = shared.borrow();
    let window = state.binary.buffer_windows.get(&raw)?;
    let end = window.start.checked_add(window.bytes.len() as u32)?;
    (offset >= window.start && offset < end).then_some((window.start, end))
}

fn ensure_window(shared: &SharedRef, raw: u32, offset: u32) -> Option<(u32, u32)> {
    let intrinsics = shared.borrow().binary.intrinsics.clone()?;
    let (len, detached) = host_buffer_len(shared, raw)?;
    if detached || offset >= len {
        return None;
    }
    let value = shared.borrow().lookup(raw)?;
    let start = (offset / BUFFER_WINDOW_BYTES) * BUFFER_WINDOW_BYTES;
    let wlen = BUFFER_WINDOW_BYTES.min(len - start);
    let (view_js, bytes) = {
        let _guard = BinaryCrossing::enter(shared, false);
        let args = intrinsics.args(&[
            value,
            JsValue::from_f64(f64::from(start)),
            JsValue::from_f64(f64::from(wlen)),
        ])?;
        let ctor = intrinsics.typed_ctors[1].as_ref()?;
        let view_js = intrinsics.construct(ctor, &args).ok()?;
        let mut bytes = vec![0u8; wlen as usize];
        if !copy_view_to_rust(&intrinsics, &view_js, &mut bytes) {
            return None;
        }
        (view_js, bytes)
    };
    let view: js_sys::Uint8Array = view_js.unchecked_into();
    shared.borrow_mut().binary.buffer_windows.insert(
        raw,
        BufferWindow {
            start,
            bytes,
            dirty_lo: 0,
            dirty_hi: 0,
            view,
        },
    );
    Some((start, start + wlen))
}

/// Reads bytes from a V8 buffer bounded by its current live length.
pub(crate) fn host_buffer_read(shared: &SharedRef, raw: u32, offset: u32, out: &mut [u8]) -> bool {
    if out.is_empty() {
        return true;
    }
    let Some((len, detached)) = host_buffer_len(shared, raw) else {
        return false;
    };
    if detached || offset as u64 + out.len() as u64 > u64::from(len) {
        return false;
    }
    let mut done = 0usize;
    while done < out.len() {
        let Ok(pos) = u32::try_from(offset as u64 + done as u64) else {
            return false;
        };
        let Some((start, _end)) =
            window_range(shared, raw, pos).or_else(|| ensure_window(shared, raw, pos))
        else {
            return false;
        };
        let state = shared.borrow();
        let Some(window) = state.binary.buffer_windows.get(&raw) else {
            return false;
        };
        if window.start != start {
            return false;
        }
        let end = match window.start.checked_add(window.bytes.len() as u32) {
            Some(end) => end,
            None => return false,
        };
        let take = (out.len() - done).min(end.saturating_sub(pos) as usize);
        let from = (pos - window.start) as usize;
        if take == 0 || from + take > window.bytes.len() {
            return false;
        }
        out[done..done + take].copy_from_slice(&window.bytes[from..from + take]);
        done += take;
    }
    true
}

/// Writes bytes to a V8 buffer bounded by its current live length.
pub(crate) fn host_buffer_write(shared: &SharedRef, raw: u32, offset: u32, src: &[u8]) -> bool {
    if src.is_empty() {
        return true;
    }
    let Some((len, detached)) = host_buffer_len(shared, raw) else {
        return false;
    };
    if detached || offset as u64 + src.len() as u64 > u64::from(len) {
        return false;
    }
    let mut done = 0usize;
    while done < src.len() {
        let Ok(pos) = u32::try_from(offset as u64 + done as u64) else {
            return false;
        };
        if window_range(shared, raw, pos).is_none() && ensure_window(shared, raw, pos).is_none() {
            return false;
        }
        let mut state = shared.borrow_mut();
        let Some(window) = state.binary.buffer_windows.get_mut(&raw) else {
            return false;
        };
        let end = match window.start.checked_add(window.bytes.len() as u32) {
            Some(end) => end,
            None => return false,
        };
        let take = (src.len() - done).min(end.saturating_sub(pos) as usize);
        let from = (pos - window.start) as usize;
        if take == 0 || from + take > window.bytes.len() {
            return false;
        }
        window.bytes[from..from + take].copy_from_slice(&src[done..done + take]);
        let lo = from as u32;
        let hi = (from + take) as u32;
        if window.dirty_hi <= window.dirty_lo {
            window.dirty_lo = lo;
            window.dirty_hi = hi;
        } else {
            window.dirty_lo = window.dirty_lo.min(lo);
            window.dirty_hi = window.dirty_hi.max(hi);
        }
        done += take;
    }
    true
}

/// Converts a V8 ArrayBuffer or SharedArrayBuffer into a live external Wind object.
pub(crate) fn v8_buffer_to_wind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: &JsValue,
    is_shared: bool,
) -> Option<ObjectId> {
    let intrinsics = shared.borrow().binary.intrinsics.clone()?;
    let raw = shared.borrow_mut().intern(value);
    let live = {
        let state = shared.borrow();
        state
            .binary
            .binary_by_v8
            .get(&raw)
            .copied()
            .filter(|&id| vm.heap.is_live(id))
    };
    if let Some(id) = live {
        return Some(id);
    }
    let len = if is_shared {
        intrinsics.optional_u32(intrinsics.sab_byte_length.as_ref(), value)?
    } else {
        intrinsics.getter_u32(&intrinsics.ab_byte_length, value)?
    };
    let max = intrinsics.buffer_max_len(value, is_shared, len);
    let resizable = !is_shared && intrinsics.buffer_resizable(value);
    let growable = is_shared && intrinsics.buffer_growable(value);
    let proto = if is_shared {
        wind_buffer::shared_array_buffer_proto(vm, host)
    } else {
        vm.intrinsics.array_buffer_proto
    };
    let id = wind_buffer::alloc_external_buffer(
        vm,
        HostHandle::new(raw),
        len,
        max,
        resizable,
        is_shared,
        growable,
        proto,
    );
    shared.borrow_mut().binary.binary_by_v8.insert(raw, id);
    Some(id)
}

/// Converts a V8 ArrayBuffer, SharedArrayBuffer, TypedArray, or DataView to Wind.
pub(crate) fn v8_binary_to_wind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    value: &JsValue,
) -> Option<Value> {
    let intrinsics = shared.borrow().binary.intrinsics.clone()?;
    let _guard = BinaryCrossing::enter(shared, false);
    let raw = shared.borrow_mut().intern(value);
    let live = {
        let state = shared.borrow();
        state
            .binary
            .binary_by_v8
            .get(&raw)
            .copied()
            .filter(|&id| vm.heap.is_live(id))
    };
    if let Some(id) = live {
        return Some(Value::from_object(id));
    }
    let known_wrapper = shared.borrow().wind_objs.get(&raw).copied();
    if known_wrapper.is_some_and(|id| vm.heap.is_live(id)) {
        return None;
    }
    let is_view = intrinsics
        .array_is_view
        .call1(&JsValue::UNDEFINED, value)
        .ok()?
        .as_bool()?;
    if is_view {
        let is_dv = intrinsics.dv_buffer.call0(value).is_ok();
        let (kind_code, length, byte_offset, buffer_js) = if is_dv {
            let buffer_js = intrinsics.dv_buffer.call0(value).ok()?;
            let length = intrinsics.getter_u32(&intrinsics.dv_byte_length, value)?;
            let byte_offset = intrinsics.getter_u32(&intrinsics.dv_byte_offset, value)?;
            (u8::MAX, length, byte_offset, buffer_js)
        } else {
            let kind_code = intrinsics.typed_kind(value)?;
            let buffer_js = intrinsics.ta_buffer.call0(value).ok()?;
            let length = intrinsics.getter_u32(&intrinsics.ta_length, value)?;
            let byte_offset = intrinsics.getter_u32(&intrinsics.ta_byte_offset, value)?;
            (kind_code, length, byte_offset, buffer_js)
        };
        let is_shared = intrinsics.is_shared_buffer(&buffer_js).unwrap_or(false);
        let buffer_id = v8_buffer_to_wind(vm, host, shared, &buffer_js, is_shared)?;
        let handle = HostHandle::new(raw);
        let id = if kind_code == u8::MAX {
            let proto = vm.intrinsics.data_view_proto;
            wind_buffer::alloc_external_data_view(vm, buffer_id, byte_offset, length, proto, handle)
        } else {
            let kind = TypedArrayKind::from_code(kind_code)?;
            let proto = wind_buffer::typed_array_proto_for_kind(vm, host, kind);
            wind_buffer::alloc_external_typed_array(
                vm,
                buffer_id,
                kind_code,
                byte_offset,
                length,
                proto,
                handle,
                false,
            )
        };
        shared.borrow_mut().binary.binary_by_v8.insert(raw, id);
        return Some(Value::from_object(id));
    }
    let inherits = {
        // A proxy of the page can run a script of Wind here.
        let _swap = VmSwap::enter_unchecked(vm, shared.clone());
        intrinsics.inherits_from_buffer(value)
    };
    if !inherits {
        return None;
    }
    let is_shared = intrinsics.is_shared_buffer(value)?;
    let id = v8_buffer_to_wind(vm, host, shared, value, is_shared)?;
    Some(Value::from_object(id))
}

fn wind_buffer_info_to_v8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    intrinsics: &BinaryIntrinsics,
    id: ObjectId,
) -> Option<JsValue> {
    let info = wind_buffer::buffer_info(vm, id)?;
    if let Some(handle) = info.external {
        return shared.borrow().lookup(handle.raw());
    }
    if info.detached {
        let args = intrinsics.args(&[JsValue::from_f64(0.0)])?;
        return intrinsics.construct(&intrinsics.ab_ctor, &args).ok();
    }
    let bytes = wind_buffer::buffer_bytes(vm, id)?;
    let byte_len = u32::try_from(bytes.len()).ok()?;
    let (ctor, use_options) = if info.shared {
        (intrinsics.sab_ctor.as_ref()?.clone(), true)
    } else {
        (intrinsics.ab_ctor.clone(), info.resizable || info.growable)
    };
    let buffer_js = if use_options {
        let empty = intrinsics.args(&[])?;
        let options = intrinsics.construct(&intrinsics.object_ctor, &empty).ok()?;
        let key = JsValue::from_str("maxByteLength");
        intrinsics
            .reflect_set
            .call3(
                &JsValue::UNDEFINED,
                &options,
                &key,
                &JsValue::from_f64(f64::from(info.max)),
            )
            .ok()?;
        let args = intrinsics.args(&[JsValue::from_f64(f64::from(byte_len)), options])?;
        intrinsics.construct(&ctor, &args).ok()?
    } else {
        let args = intrinsics.args(&[JsValue::from_f64(f64::from(byte_len))])?;
        intrinsics.construct(&ctor, &args).ok()?
    };
    if !bytes.is_empty() {
        let u8_ctor = intrinsics.typed_ctors[1].as_ref()?;
        let view_args = intrinsics.args(&[
            buffer_js.clone(),
            JsValue::from_f64(0.0),
            JsValue::from_f64(f64::from(byte_len)),
        ])?;
        let view = intrinsics.construct(u8_ctor, &view_args).ok()?;
        if !copy_rust_to_view(intrinsics, &bytes, &view) {
            return None;
        }
    }
    let raw = shared.borrow_mut().intern(&buffer_js);
    wind_buffer::externalize_buffer(vm, id, HostHandle::new(raw), byte_len);
    shared.borrow_mut().binary.binary_by_v8.insert(raw, id);
    let _ = host;
    Some(buffer_js)
}

/// Exposes a Wind external buffer/view to V8 with stable identity.
pub(crate) fn wind_binary_to_v8(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    shared: &SharedRef,
    id: ObjectId,
    kind: ObjectKind,
) -> Option<JsValue> {
    let intrinsics = shared.borrow().binary.intrinsics.clone()?;
    let _guard = BinaryCrossing::enter(shared, true);
    if kind == ObjectKind::ArrayBuffer {
        return wind_buffer_info_to_v8(vm, host, shared, &intrinsics, id);
    }
    let parts = wind_buffer::view_parts(vm, id)?;
    let tracking = wind_buffer::view_tracking(vm, id);
    let buffer_js = wind_binary_to_v8(vm, host, shared, parts.buffer, ObjectKind::ArrayBuffer)?;
    if let Some(handle) = wind_buffer::external_view_handle(vm, id) {
        let existing = shared.borrow().lookup(handle.raw());
        if let Some(value) = existing {
            return Some(value);
        }
    }
    let ctor = if parts.kind == u8::MAX {
        intrinsics.dv_ctor.clone()
    } else {
        intrinsics
            .typed_ctors
            .get(parts.kind as usize)
            .and_then(|ctor| ctor.clone())?
    };
    let args = if tracking {
        intrinsics.args(&[buffer_js, JsValue::from_f64(f64::from(parts.byte_offset))])?
    } else {
        intrinsics.args(&[
            buffer_js,
            JsValue::from_f64(f64::from(parts.byte_offset)),
            JsValue::from_f64(f64::from(parts.length)),
        ])?
    };
    let view_js = intrinsics.construct(&ctor, &args).ok()?;
    let raw = shared.borrow_mut().intern(&view_js);
    wind_buffer::record_external_view(vm, id, HostHandle::new(raw));
    shared.borrow_mut().binary.binary_by_v8.insert(raw, id);
    Some(view_js)
}
