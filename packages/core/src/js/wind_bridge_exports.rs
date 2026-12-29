// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wasm bridge exports retained for the wasm-bindgen glue: buffer pointers, plan hooks, and
//! trampoline entry points. The Wind bridge converts values directly through `js_sys`, so the
//! legacy fast-path trampolines return neutral values.
#![allow(clippy::too_many_arguments)]

use std::cell::RefCell;

use wasm_bindgen::prelude::*;
use wasm_bindgen::JsValue;

use crate::js::wind_v8_host::BridgeStats;

struct BridgeBuffers {
    ret_meta: Box<[u32; 16]>,
    str_buf: Box<[u8; 4096]>,
    key_buf: Box<[u32; 2048]>,
    idx_scratch: Box<[u32; 2048]>,
    shim_idx: Box<[u32; 2048]>,
    prehydrate: Box<[u32; 256]>,
    plan_buf: Box<[u32; 2048]>,
    construct_pack: Box<[u32; 1024]>,
}

impl BridgeBuffers {
    fn new() -> Self {
        Self {
            ret_meta: Box::new([0; 16]),
            str_buf: Box::new([0; 4096]),
            key_buf: Box::new([0; 2048]),
            idx_scratch: Box::new([0; 2048]),
            shim_idx: Box::new([0; 2048]),
            prehydrate: Box::new([0; 256]),
            plan_buf: Box::new([0; 2048]),
            construct_pack: Box::new([0; 1024]),
        }
    }
}

thread_local! {
    static BUFFERS: RefCell<BridgeBuffers> = RefCell::new(BridgeBuffers::new());
}

fn ptr_of(field: impl FnOnce(&BridgeBuffers) -> *const u8) -> usize {
    BUFFERS.with(|cell| field(&cell.borrow()) as usize)
}

#[wasm_bindgen]
pub fn ks_bridge_pins() -> String {
    let cycle = crate::js::wind_v8_host::cycle_stats();
    let cycle_fields = cycle.trim_start_matches('{').trim_end_matches('}');
    let stats = crate::js::wind_v8_host::bridge_stats();
    let queue_idle = u32::from(stats.booted);
    let BridgeStats {
        heap_bytes,
        gc_threshold,
        depth,
        max,
        unchap,
        interner_len,
        interner_reclaims,
        pending_mods,
        v8_pins,
        boa_pins,
        released_v8,
        released_boa,
        ..
    } = stats;
    format!(
        "{{\"v8Pins\":{v8_pins},\"boaPins\":{boa_pins},\"wrappers\":0,\"weakBoa\":0,\"releasedV8\":{released_v8},\"releasedBoa\":{released_boa},\"boaHeapBytes\":{heap_bytes},\"boaGcThreshold\":{gc_threshold},\"internerLen\":{interner_len},\"internerReclaims\":{interner_reclaims},\"internerPendingMods\":{pending_mods},\"internerQueueIdle\":{queue_idle},\"ctxReentryDepth\":{depth},\"ctxReentryMax\":{max},\"ctxUnchaperoned\":{unchap},\"pumpPromiseJobs\":0,\"pumpFutures\":0,\"pumpDrainBusy\":false,\"pumpTicketWaiters\":0,\"bgTicks\":0,\"bgProgress\":0,\"bgLastTickMs\":0,\"healedAtEntry\":false,{cycle_fields}}}"
    )
}

#[wasm_bindgen]
pub fn ks_is_bridged(v: JsValue) -> bool {
    crate::js::wind_v8_host::is_bridged(&v)
}

#[wasm_bindgen]
pub fn ks_bridge_install_desc_helpers(_data: js_sys::Function, _accessor: js_sys::Function) {}

#[wasm_bindgen]
pub fn ks_bridge_buffer_bytes(v: JsValue) -> JsValue {
    if js_sys::ArrayBuffer::is_view(&v) || v.is_instance_of::<js_sys::ArrayBuffer>() {
        return js_sys::Uint8Array::new(&v).into();
    }
    JsValue::UNDEFINED
}

#[wasm_bindgen]
pub fn ks_init_host_hooks(hooks: JsValue) -> bool {
    crate::js::internals::init_host_capabilities(hooks)
}

#[wasm_bindgen]
pub fn ks_snapshot_v8_intrinsics() {
    crate::js::wind_v8_host::snapshot_v8_intrinsics();
}

#[wasm_bindgen]
pub fn ks_bridge_ever_minted() -> bool {
    crate::js::wind_v8_host::bridge_ever_minted()
}

#[wasm_bindgen]
pub fn ks_bridge_take_ret() -> JsValue {
    JsValue::UNDEFINED
}

#[wasm_bindgen]
pub fn ks_bridge_ret_meta_ptr() -> usize {
    ptr_of(|buffers| buffers.ret_meta.as_ptr() as *const u8)
}

#[wasm_bindgen]
pub fn ks_bridge_str_buf_ptr() -> usize {
    ptr_of(|buffers| buffers.str_buf.as_ptr())
}

#[wasm_bindgen]
pub fn ks_bridge_key_buf_ptr() -> usize {
    ptr_of(|buffers| buffers.key_buf.as_ptr() as *const u8)
}

#[wasm_bindgen]
pub fn ks_bridge_idx_scratch_ptr() -> usize {
    ptr_of(|buffers| buffers.idx_scratch.as_ptr() as *const u8)
}

#[wasm_bindgen]
pub fn ks_bridge_shim_idx_ptr() -> usize {
    ptr_of(|buffers| buffers.shim_idx.as_ptr() as *const u8)
}

#[wasm_bindgen]
pub fn ks_bridge_shim_index_snapshot(_handle: f64) -> f64 {
    0.0
}

#[wasm_bindgen]
pub fn ks_bridge_shim_index_flush(_handle: f64, _kind: u32, _len: u32) -> u32 {
    0
}

#[wasm_bindgen]
pub fn ks_bridge_prehydrate_ptr() -> usize {
    ptr_of(|buffers| buffers.prehydrate.as_ptr() as *const u8)
}

#[wasm_bindgen]
pub fn ks_bridge_plan_buf_ptr() -> usize {
    ptr_of(|buffers| buffers.plan_buf.as_ptr() as *const u8)
}

#[wasm_bindgen]
pub fn ks_bridge_export_fn_plan(_fn_handle: f64, _recv_handle: f64) -> u32 {
    0
}

#[wasm_bindgen]
pub fn ks_bridge_export_ctor_plan(_ctor_handle: f64) -> u32 {
    0
}

#[wasm_bindgen]
pub fn ks_bridge_materialize_ctor(_ctor_handle: f64) -> f64 {
    0.0
}

#[wasm_bindgen]
pub fn ks_bridge_register_boa_key(_js_key_id: u32, _boa_key_id: u32) {}

#[wasm_bindgen]
pub fn ks_bridge_export_acc_plan(_target_handle: f64, _key_id: u32, _is_setter: u32) -> u32 {
    0
}

#[wasm_bindgen]
pub fn ks_bridge_construct_pack_ptr() -> usize {
    ptr_of(|buffers| buffers.construct_pack.as_ptr() as *const u8)
}

#[wasm_bindgen]
pub fn ks_bridge_enum_key_intern(_len_flag: u32) -> u32 {
    0
}

#[wasm_bindgen]
pub fn ks_bridge_shim_get(
    _handle: f64,
    _key_id: u32,
    _flags: u32,
    _key: JsValue,
    _target: JsValue,
    _recv: JsValue,
) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_shim_get_id(_handle: f64, _key_id: u32) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_shim_set(
    _handle: f64,
    _key_id: u32,
    _flags: u32,
    _val_num: f64,
    _val_v8: JsValue,
    _key: JsValue,
    _target: JsValue,
    _recv: JsValue,
) -> bool {
    false
}

#[wasm_bindgen]
pub fn ks_bridge_shim_set_id(_handle: f64, _key_id: u32, _val_tag: u32, _val_num: f64) -> u32 {
    0
}

#[wasm_bindgen]
pub fn ks_bridge_shim_set_num_id(_handle: f64, _key_id: u32, _val_num: f64) -> u32 {
    0
}

#[wasm_bindgen]
pub fn ks_bridge_set_id_str_id(_handle: f64, _key_id: u32, _str_id: u32) -> u32 {
    0
}

#[wasm_bindgen]
pub fn ks_bridge_set_id_str_buf(_handle: f64, _key_id: u32, _len_flag: u32) -> u32 {
    0
}

#[wasm_bindgen]
pub fn ks_bridge_shim_set_str_buf_id(_handle: f64, _key_id: u32, _len_flag: u32) -> u32 {
    0
}

#[wasm_bindgen]
pub fn ks_bridge_shim_has(
    _handle: f64,
    _key_id: u32,
    _flags: u32,
    _key: JsValue,
    _target: JsValue,
) -> bool {
    false
}

#[wasm_bindgen]
pub fn ks_bridge_shim_own_keys(_target: JsValue) -> JsValue {
    JsValue::from(js_sys::Array::new())
}

#[wasm_bindgen]
pub fn ks_bridge_shim_gopd(_target: JsValue, _key: JsValue) -> JsValue {
    JsValue::UNDEFINED
}

#[wasm_bindgen]
pub fn ks_bridge_shim_get_proto(_target: JsValue) -> JsValue {
    JsValue::UNDEFINED
}

#[wasm_bindgen]
pub fn ks_bridge_call0(
    _handle: f64,
    _this_tag: u32,
    _this_num: f64,
    _this_v8: JsValue,
) -> Result<f64, JsValue> {
    Ok(f64::NAN)
}

#[wasm_bindgen]
pub fn ks_bridge_call1(
    _handle: f64,
    _tags: u32,
    _this_num: f64,
    _this_v8: JsValue,
    _a0_num: f64,
    _a0: JsValue,
) -> Result<f64, JsValue> {
    Ok(f64::NAN)
}

#[wasm_bindgen]
pub fn ks_bridge_call2(
    _handle: f64,
    _tags: u32,
    _this_num: f64,
    _this_v8: JsValue,
    _a0_num: f64,
    _a0: JsValue,
    _a1_num: f64,
    _a1: JsValue,
) -> Result<f64, JsValue> {
    Ok(f64::NAN)
}

#[wasm_bindgen]
pub fn ks_bridge_call3(
    _handle: f64,
    _tags: u32,
    _this_num: f64,
    _this_v8: JsValue,
    _a0_num: f64,
    _a0: JsValue,
    _a1_num: f64,
    _a1: JsValue,
    _a2_num: f64,
    _a2: JsValue,
) -> Result<f64, JsValue> {
    Ok(f64::NAN)
}

#[wasm_bindgen]
pub fn ks_bridge_call_s0(_handle: f64, _this_tag: u32, _this_num: f64) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_call_s1(_handle: f64, _tags: u32, _this_num: f64, _a0_num: f64) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_call_s2(
    _handle: f64,
    _tags: u32,
    _this_num: f64,
    _a0_num: f64,
    _a1_num: f64,
) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_call_s3(
    _handle: f64,
    _tags: u32,
    _this_num: f64,
    _a0_num: f64,
    _a1_num: f64,
    _a2_num: f64,
) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_call_s4(
    _handle: f64,
    _tags: u32,
    _this_num: f64,
    _a0: f64,
    _a1: f64,
    _a2: f64,
    _a3: f64,
) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_call_s5(
    _handle: f64,
    _tags: u32,
    _this_num: f64,
    _a0: f64,
    _a1: f64,
    _a2: f64,
    _a3: f64,
    _a4: f64,
) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_construct_s0(_handle: f64) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_construct_s1(_handle: f64, _tags: u32, _a0: f64) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_construct_s2(_handle: f64, _tags: u32, _a0: f64, _a1: f64) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_construct_s3(_handle: f64, _tags: u32, _a0: f64, _a1: f64, _a2: f64) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_call_var(
    _handle: f64,
    _this_v8: JsValue,
    _args_v8: JsValue,
) -> Result<JsValue, JsValue> {
    Ok(JsValue::UNDEFINED)
}

#[wasm_bindgen]
pub fn ks_bridge_construct_var(_handle: f64, _args_v8: JsValue) -> Result<JsValue, JsValue> {
    Ok(JsValue::UNDEFINED)
}

#[wasm_bindgen]
pub fn ks_bridge_method0(
    _fn_handle: f64,
    _recv_handle: f64,
    _this_tag: u32,
    _this_num: f64,
    _this_v8: JsValue,
) -> Result<f64, JsValue> {
    Ok(f64::NAN)
}

#[wasm_bindgen]
pub fn ks_bridge_method1(
    _fn_handle: f64,
    _recv_handle: f64,
    _tags: u32,
    _this_num: f64,
    _this_v8: JsValue,
    _a0_num: f64,
    _a0: JsValue,
) -> Result<f64, JsValue> {
    Ok(f64::NAN)
}

#[wasm_bindgen]
pub fn ks_bridge_method2(
    _fn_handle: f64,
    _recv_handle: f64,
    _tags: u32,
    _this_num: f64,
    _this_v8: JsValue,
    _a0_num: f64,
    _a0: JsValue,
    _a1_num: f64,
    _a1: JsValue,
) -> Result<f64, JsValue> {
    Ok(f64::NAN)
}

#[wasm_bindgen]
pub fn ks_bridge_method3(
    _fn_handle: f64,
    _recv_handle: f64,
    _tags: u32,
    _this_num: f64,
    _this_v8: JsValue,
    _a0_num: f64,
    _a0: JsValue,
    _a1_num: f64,
    _a1: JsValue,
    _a2_num: f64,
    _a2: JsValue,
) -> Result<f64, JsValue> {
    Ok(f64::NAN)
}

#[wasm_bindgen]
pub fn ks_bridge_method_s0(
    _fn_handle: f64,
    _recv_handle: f64,
    _this_tag: u32,
    _this_num: f64,
) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_method_s1(
    _fn_handle: f64,
    _recv_handle: f64,
    _tags: u32,
    _this_num: f64,
    _a0_num: f64,
) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_method_s2(
    _fn_handle: f64,
    _recv_handle: f64,
    _tags: u32,
    _this_num: f64,
    _a0_num: f64,
    _a1_num: f64,
) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_method_s3(
    _fn_handle: f64,
    _recv_handle: f64,
    _tags: u32,
    _this_num: f64,
    _a0_num: f64,
    _a1_num: f64,
    _a2_num: f64,
) -> f64 {
    f64::NAN
}

#[wasm_bindgen]
pub fn ks_bridge_method_var(
    _fn_handle: f64,
    _recv_handle: f64,
    _args_v8: JsValue,
    _this_v8: JsValue,
) -> Result<JsValue, JsValue> {
    Ok(JsValue::UNDEFINED)
}
