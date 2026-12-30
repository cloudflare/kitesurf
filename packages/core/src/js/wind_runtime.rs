// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind runtime: page/iframe realms, CDP eval, rejections, code store, and GC stats.
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::num::NonZeroU32;
use std::rc::Rc;

use wind::DefaultHost;

use crate::js::wind_cc::CycleHost;
use crate::js::wind_eval::{FormattedError, RealmKind, WindEvalContext};
use wind::compiler::bytecode::{ChunkStorage, PicTable, UpvalueDesc};
use wind::error::{ErrorKind, JsError};
use wind::host::{CodeStore, HostHooks, RejectionOp};
use wind::value::{ChunkId, ObjectId, Value};
use wind::vm::Vm;

type RealmContext = WindEvalContext<CycleHost<RuntimeHost>>;
type CdpResult = Result<CdpValue, RuntimeError>;
type ValueResult = Result<Value, RuntimeError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeError {
    pub kind: ErrorKind,
    pub stack: String,
}

impl RuntimeError {
    fn from_js(error: &JsError) -> Self {
        let formatted = FormattedError::from_js_error(error);
        Self {
            kind: error.kind,
            stack: formatted.stack,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdpValue {
    Direct(Value),
    ByValue(Option<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PromiseRejectionEvent {
    pub kind: &'static str,
    pub promise: ObjectId,
    pub reason: Value,
}

pub type UnhandledRejection = PromiseRejectionEvent;

pub type CodeStorePut = Box<dyn FnMut(&[u8]) -> Option<u32>>;
pub type CodeStoreRead = Box<dyn FnMut(u32, usize, usize, &mut Vec<u8>) -> bool>;

pub struct CodeStoreCallbacks {
    pub put: CodeStorePut,
    pub read: CodeStoreRead,
    pub release: Box<dyn FnMut(u32, usize)>,
    pub flush: Box<dyn FnMut()>,
}

#[derive(Default)]
struct CodeStoreBridge {
    min_bytes: Cell<usize>,
    callbacks: RefCell<Option<CodeStoreCallbacks>>,
    reads: Cell<u64>,
    failures: Cell<u64>,
    flushes: Cell<u64>,
}

impl CodeStoreBridge {
    fn set(&mut self, min_bytes: usize, callbacks: CodeStoreCallbacks) {
        self.min_bytes.set(min_bytes);
        *self.callbacks.get_mut() = Some(callbacks);
        self.reads.set(0);
        self.failures.set(0);
        self.flushes.set(0);
    }
}

impl CodeStore for CodeStoreBridge {
    fn min_bytes(&self) -> usize {
        self.min_bytes.get()
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut slot = self.callbacks.borrow_mut();
        (slot.as_mut()?.put)(bytes)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let mut slot = self.callbacks.borrow_mut();
        let Some(callbacks) = slot.as_mut() else {
            return false;
        };
        self.reads.set(self.reads.get() + 1);
        out.clear();
        let ok = (callbacks.read)(key, offset, len, out) && out.len() == len;
        if !ok {
            self.failures.set(self.failures.get() + 1);
        }
        ok
    }

    fn release(&self, key: u32, len: usize) {
        let mut slot = self.callbacks.borrow_mut();
        let Some(callbacks) = slot.as_mut() else {
            return;
        };
        (callbacks.release)(key, len);
    }

    fn flush(&self) {
        let mut slot = self.callbacks.borrow_mut();
        let Some(callbacks) = slot.as_mut() else {
            return;
        };
        self.flushes.set(self.flushes.get() + 1);
        (callbacks.flush)();
    }
}

struct RuntimeHost {
    rejections: Rc<RefCell<Vec<PromiseRejectionEvent>>>,
}

impl HostHooks<Vm> for RuntimeHost {
    fn on_promise_rejection(&mut self, vm: &mut Vm, promise: ObjectId, op: RejectionOp) {
        let unhandled = op == RejectionOp::Reject;
        let reason = if unhandled {
            let state = vm.promise_state(Value::from_object(promise));
            state.map_or(Value::UNDEFINED, |(_, reason)| reason)
        } else {
            Value::UNDEFINED
        };
        let kind = if unhandled { "unhandled" } else { "handled" };
        let event = PromiseRejectionEvent {
            kind,
            promise,
            reason,
        };
        self.rejections.borrow_mut().push(event);
    }
}

#[derive(Default)]
struct CycleState {
    runs: u64,
    dead_v8: u64,
    last_ms: f64,
    skipped: u64,
    last_alloc: Option<u64>,
}

pub struct WindRuntime {
    page: RealmContext,
    frames: HashMap<String, RealmContext>,
    rejections: Rc<RefCell<Vec<PromiseRejectionEvent>>>,
    rejection_hook: Option<Box<dyn FnMut(PromiseRejectionEvent)>>,
    pending_rejections: Vec<UnhandledRejection>,
    code_store: CodeStoreBridge,
    cycle: CycleState,
}

impl WindRuntime {
    pub fn new() -> Result<Self, RuntimeError> {
        let rejections = Rc::new(RefCell::new(Vec::new()));
        let page = build_realm(Rc::clone(&rejections), RealmKind::Page)?;
        Ok(Self {
            page,
            frames: HashMap::new(),
            rejections,
            rejection_hook: None,
            pending_rejections: Vec::new(),
            code_store: CodeStoreBridge::default(),
            cycle: CycleState::default(),
        })
    }

    pub fn eval_page(&mut self, src: &str) -> ValueResult {
        let result = eval_script_value(&mut self.page, src, None);
        self.after(result)
    }

    pub fn eval_page_at(&mut self, src: &str, url: &str) -> ValueResult {
        let result = eval_script_value(&mut self.page, src, Some(url));
        self.after(result)
    }

    pub fn run_page_jobs(&mut self) -> Result<usize, RuntimeError> {
        let drained = self.page.drain_microtasks();
        let mut steps = drained.map_err(|error| RuntimeError::from_js(&error))?;
        for context in self.frames.values_mut() {
            let drained = context.drain_microtasks();
            let drained = drained.map_err(|error| RuntimeError::from_js(&error))?;
            steps += drained;
        }
        self.collect_rejections();
        Ok(steps)
    }

    pub fn eval_cdp(&mut self, src: &str, by_value: bool) -> CdpResult {
        let result = eval_cdp_in(&mut self.page, src, by_value);
        self.after(result)
    }

    pub fn call_cdp(&mut self, fn_src: &str, args: &[Value], by_value: bool) -> CdpResult {
        let result = call_cdp_in(&mut self.page, fn_src, args, by_value);
        self.after(result)
    }

    pub fn eval_in_frame(&mut self, frame_id: &str, src: &str, by_value: bool) -> CdpResult {
        let result = self.ensure_frame(frame_id);
        let result = result.and_then(|context| eval_cdp_in(context, src, by_value));
        self.after(result)
    }

    pub fn call_in_frame(
        &mut self,
        frame_id: &str,
        fn_src: &str,
        args: &[Value],
        by_value: bool,
    ) -> CdpResult {
        let result = self.ensure_frame(frame_id);
        let result = result.and_then(|context| call_cdp_in(context, fn_src, args, by_value));
        self.after(result)
    }

    pub fn release_frame_realm(&mut self, frame_id: &str) -> bool {
        self.frames.remove(frame_id).is_some()
    }

    pub fn set_promise_rejection_hook(
        &mut self,
        hook: impl FnMut(PromiseRejectionEvent) + 'static,
    ) {
        self.rejection_hook = Some(Box::new(hook));
    }

    pub fn take_unhandled_rejections(&mut self) -> Vec<UnhandledRejection> {
        self.collect_rejections();
        std::mem::take(&mut self.pending_rejections)
    }

    pub fn set_code_store_callbacks(&mut self, min_bytes: usize, callbacks: CodeStoreCallbacks) {
        self.code_store.set(min_bytes, callbacks);
    }

    pub fn evict_page_chunk(&mut self, id: ChunkId) -> Result<bool, JsError> {
        let store = &self.code_store;
        self.page.vm_mut().evict_chunk(id, store)
    }

    pub fn restore_page_chunk(&mut self, id: ChunkId) -> Result<(), JsError> {
        let store = &self.code_store;
        self.page.vm_mut().restore_chunk(id, store)
    }

    pub fn flush_code_store(&self) {
        CodeStore::flush(&self.code_store);
    }

    pub fn code_stats(&self) -> String {
        let (mut blocks, mut resident, mut exchanged) = (0u64, 0u64, 0u64);
        let (mut swapped_bytes, mut expanded) = (0u64, 0u64);
        let (mut ic_bytes, mut map_bytes, mut other_bytes) = (0u64, 0u64, 0u64);
        let (mut source_texts, mut source_bytes) = (0u64, 0u64);
        for vm in self.realm_vms() {
            let (texts, bytes) = vm.source_stats();
            source_texts += texts as u64;
            source_bytes += bytes as u64;
            for index in 1..=vm.chunks().len() {
                let Some(raw) = NonZeroU32::new(index as u32) else {
                    break;
                };
                let Some(chunk) = vm.chunks().get(ChunkId::new(raw)) else {
                    continue;
                };
                blocks += 1;
                match chunk.storage() {
                    ChunkStorage::Resident(body) => {
                        resident += 1;
                        expanded += body.code.len() as u64 * 4;
                        let pics: usize = body.pics.iter().map(pic_size).sum();
                        let ics = std::mem::size_of_val(&*body.ics)
                            + std::mem::size_of_val(body.ic_atoms())
                            + pics;
                        ic_bytes += ics as u64;
                        map_bytes += body.span_bytes() as u64;
                        let nested = body.upvalues.len() * std::mem::size_of::<UpvalueDesc>()
                            + std::mem::size_of_val(body.handlers());
                        let atoms = std::mem::size_of_val(body.atoms());
                        other_bytes += (body.consts.len() * 8 + atoms + nested) as u64;
                    }
                    ChunkStorage::Swapped(swapped) => {
                        exchanged += 1;
                        swapped_bytes += u64::from(swapped.byte_len);
                    }
                    ChunkStorage::Lazy(_) => {}
                    ChunkStorage::Freed(_) => blocks -= 1,
                }
            }
        }
        let fails = self.code_store.failures.get();
        let reads = self.code_store.reads.get();
        let flushes = self.code_store.flushes.get();
        let out = format_args!(
            concat!(
                "{{\"blocks\":{},\"blocksRun\":{},\"sourceTexts\":{},\"sourceBytes\":{},",
                "\"sourceSwappedTexts\":0,\"sourceSwappedBytes\":0,\"sourceReads\":0,",
                "\"storeFailures\":{},\"swappedBlocks\":{},\"swappedBytes\":{},",
                "\"bytecodeReads\":{},\"flushes\":{},\"flushableBlocks\":{},\"forcedRounds\":0,",
                "\"packedBytes\":{},\"expandedBytes\":{},\"icBytes\":{},\"sourceMapBytes\":{},",
                "\"otherBytes\":{},\"bodiesSwapped\":0,\"bodyFaults\":{},\"bodyRecords\":0,",
                "\"bodyRecordBytes\":0,\"bodySkips\":0}}"
            ),
            blocks,
            resident,
            source_texts,
            source_bytes,
            fails,
            exchanged,
            swapped_bytes,
            reads,
            flushes,
            resident,
            swapped_bytes,
            expanded,
            ic_bytes,
            map_bytes,
            other_bytes,
            fails
        );
        out.to_string()
    }

    pub fn cycle_collect(&mut self, idle_skip: bool) -> f64 {
        if idle_skip && self.cycle.last_alloc == Some(self.total_alloc_count()) {
            self.cycle.skipped += 1;
            return 0.0;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let started = std::time::Instant::now();
        let swept = self.collect_all_realms();
        self.cycle.runs += 1;
        self.cycle.dead_v8 += swept as u64;
        self.cycle.last_alloc = Some(self.total_alloc_count());
        #[cfg(not(target_arch = "wasm32"))]
        let elapsed = started.elapsed().as_secs_f64() * 1000.0;
        #[cfg(target_arch = "wasm32")]
        let elapsed = 0.0;
        self.cycle.last_ms = elapsed;
        elapsed
    }

    pub fn cycle_stats(&self) -> String {
        format!(
            "{{\"ccRuns\":{},\"ccGrayPins\":0,\"ccWeakV8\":0,\"ccDeadV8\":{},\"ccWeakened\":0,\"ccRevoked\":0,\"ccDeadReads\":0,\"ccLastMs\":{},\"ccSkipped\":{},\"ccCarried\":0}}",
            self.cycle.runs, self.cycle.dead_v8, self.cycle.last_ms, self.cycle.skipped
        )
    }

    pub fn force_collect(&mut self) -> String {
        let before = self.total_live_bytes();
        let _ = self.collect_all_realms();
        let after = self.total_live_bytes();
        let threshold = self.total_threshold();
        format!("{{\"beforeBytes\":{before},\"afterBytes\":{after},\"threshold\":{threshold}}}")
    }

    fn after<T>(&mut self, result: Result<T, RuntimeError>) -> Result<T, RuntimeError> {
        self.collect_rejections();
        result
    }

    fn ensure_frame(&mut self, frame_id: &str) -> Result<&mut RealmContext, RuntimeError> {
        if !self.frames.contains_key(frame_id) {
            let context = build_realm(Rc::clone(&self.rejections), RealmKind::Iframe)?;
            self.frames.insert(frame_id.to_owned(), context);
        }
        Ok(self.frames.get_mut(frame_id).expect("frame realm exists"))
    }

    fn collect_rejections(&mut self) {
        let events: Vec<PromiseRejectionEvent> = self.rejections.borrow_mut().drain(..).collect();
        for event in events {
            if let Some(hook) = self.rejection_hook.as_mut() {
                hook(event);
            }
            self.apply_rejection(event);
        }
    }

    fn apply_rejection(&mut self, event: PromiseRejectionEvent) {
        if event.kind == "handled" {
            let mut index = None;
            for (i, entry) in self.pending_rejections.iter().enumerate() {
                if entry.promise == event.promise {
                    index = Some(i);
                    break;
                }
            }
            if let Some(index) = index {
                self.pending_rejections.remove(index);
            }
            return;
        }
        self.pending_rejections.push(event);
    }

    fn collect_all_realms(&mut self) -> usize {
        let mut swept = collect_swept(&mut self.page);
        for context in self.frames.values_mut() {
            swept += collect_swept(context);
        }
        swept
    }

    fn realm_vms(&self) -> impl Iterator<Item = &Vm> {
        let frames = self.frames.values().map(|context| context.vm());
        std::iter::once(self.page.vm()).chain(frames)
    }

    fn total_alloc_count(&self) -> u64 {
        self.realm_vms().map(|vm| vm.heap.alloc_count()).sum()
    }

    fn total_live_bytes(&self) -> usize {
        self.realm_vms().map(|vm| vm.heap.live_bytes()).sum()
    }

    fn total_threshold(&self) -> usize {
        self.realm_vms().map(|vm| vm.heap.gc_threshold()).sum()
    }
}

fn build_realm(
    rejections: Rc<RefCell<Vec<PromiseRejectionEvent>>>,
    kind: RealmKind,
) -> Result<RealmContext, RuntimeError> {
    let host = CycleHost::new(RuntimeHost { rejections });
    WindEvalContext::with_host(host, kind).map_err(|error| RuntimeError::from_js(&error))
}

fn eval_script_value(
    context: &mut RealmContext,
    src: &str,
    url: Option<&str>,
) -> Result<Value, RuntimeError> {
    let outcome = context.eval_script_cached(src, false);
    outcome.map_err(|error| runtime_error(&error, src, url))
}

fn eval_cdp_in(context: &mut RealmContext, src: &str, by_value: bool) -> CdpResult {
    let value = eval_script_value(context, src, None)?;
    marshal_cdp(context, value, by_value, src)
}

fn call_cdp_in(
    context: &mut RealmContext,
    fn_src: &str,
    args: &[Value],
    by_value: bool,
) -> CdpResult {
    let names: Vec<String> = (0..args.len())
        .map(|index| format!("$wind_call_arg_{index}"))
        .collect();
    for (name, &value) in names.iter().zip(args) {
        context.register_global(name, value);
    }
    let call_src = format!("({fn_src})({})", names.join(", "));
    let outcome = context.eval_script_cached(&call_src, false);
    for name in &names {
        context.register_global(name, Value::UNDEFINED);
    }
    let value = outcome.map_err(|error| runtime_error(&error, &call_src, None))?;
    marshal_cdp(context, value, by_value, &call_src)
}

fn marshal_cdp(context: &RealmContext, value: Value, by_value: bool, source: &str) -> CdpResult {
    if !by_value {
        return Ok(CdpValue::Direct(value));
    }
    let vm = context.vm();
    let stringify = wind::builtins::json_codec::json_stringify_value;
    let json = stringify(value, &vm.heap, &vm.atoms, None);
    let json = json.map_err(|error| runtime_error(&error, source, None))?;
    Ok(CdpValue::ByValue(json))
}

fn runtime_error(error: &JsError, source: &str, url: Option<&str>) -> RuntimeError {
    let stack = match url {
        Some(url) => FormattedError::at_source(error, source, url).stack,
        None => FormattedError::from_js_error(error).stack,
    };
    RuntimeError {
        kind: error.kind,
        stack,
    }
}

fn collect_swept(context: &mut RealmContext) -> usize {
    let mut host = CycleHost::new(DefaultHost);
    let _ = context.realm_mut().vm.collect_garbage(&mut host);
    host.swept().len()
}

fn pic_size(pic: &PicTable) -> usize {
    pic.len() * (std::mem::size_of::<PicTable>() / 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE_KEYS: &str = "blocks blocksRun sourceTexts sourceBytes sourceSwappedTexts sourceSwappedBytes sourceReads storeFailures swappedBlocks swappedBytes bytecodeReads flushes flushableBlocks forcedRounds packedBytes expandedBytes icBytes sourceMapBytes otherBytes bodiesSwapped bodyFaults bodyRecords bodyRecordBytes bodySkips";
    const CYCLE_KEYS: &str = "ccRuns ccGrayPins ccWeakV8 ccDeadV8 ccWeakened ccRevoked ccDeadReads ccLastMs ccSkipped ccCarried";

    fn assert_keys(json: &str, keys: &str) {
        for key in keys.split_whitespace() {
            let needle = format!("\"{key}\":");
            assert!(json.contains(&needle), "missing {key}");
        }
    }

    fn direct(value: CdpResult) -> Value {
        match value.expect("direct") {
            CdpValue::Direct(value) => value,
            CdpValue::ByValue(other) => panic!("expected direct, got {other:?}"),
        }
    }

    fn by_value(value: CdpResult) -> Option<String> {
        match value.expect("by value") {
            CdpValue::ByValue(json) => json,
            CdpValue::Direct(other) => panic!("expected JSON, got {other:?}"),
        }
    }

    #[test]
    fn page_eval_formats_errors_and_named_urls() {
        let mut rt = WindRuntime::new().expect("runtime");
        let value = rt.eval_page("var answer = 40; answer + 2");
        assert_eq!(value.expect("eval").as_i32(), Some(42));
        let missing = rt.eval_page("missingGlobal").expect_err("ref");
        assert_eq!(missing.kind, ErrorKind::ReferenceError);
        assert!(missing.stack.starts_with("ReferenceError: missingGlobal"));
        let syntax = rt.eval_page_at("let x = ;", "https://example.test/app.js");
        let syntax = syntax.expect_err("syntax");
        assert_eq!(syntax.kind, ErrorKind::SyntaxError);
        assert!(syntax.stack.contains("https://example.test/app.js:1:"));
    }

    #[test]
    fn microtasks_drain_and_run_page_jobs_reports_empty() {
        let mut rt = WindRuntime::new().expect("runtime");
        let src = "var hits = 0; queueMicrotask(function() { hits++; }); \
                   Promise.resolve(1).then(function() { hits += 10; }); hits";
        let result = rt.eval_page(src).expect("schedule");
        assert_eq!(result.as_i32(), Some(0));
        let settled = rt.eval_page("hits").expect("hits");
        assert_eq!(settled.as_i32(), Some(11));
        assert_eq!(rt.run_page_jobs().expect("drain"), 0);
    }

    #[test]
    fn iframe_realms_are_isolated_and_release_resets_state() {
        let mut rt = WindRuntime::new().expect("runtime");
        rt.eval_page("var pageOnly = 7;").expect("page");
        let first = rt.eval_in_frame("f1", "var local = 5; local + 1", false);
        assert_eq!(direct(first).as_i32(), Some(6));
        let hidden = rt.eval_in_frame("f1", "typeof pageOnly === 'undefined'", false);
        assert_eq!(direct(hidden).as_bool(), Some(true));
        let other = rt.eval_in_frame("f2", "typeof local === 'undefined'", false);
        assert_eq!(direct(other).as_bool(), Some(true));
        let args = [Value::from_i32(2), Value::from_i32(3)];
        let call = "function(a,b){return a+b+local}";
        let called = rt.call_in_frame("f1", call, &args, false);
        assert_eq!(direct(called).as_i32(), Some(10));
        assert!(rt.release_frame_realm("f1"));
        assert!(!rt.release_frame_realm("f1"));
        let fresh = rt.eval_in_frame("f1", "typeof local === 'undefined'", false);
        assert_eq!(direct(fresh).as_bool(), Some(true));
    }

    #[test]
    fn cdp_eval_and_call_convert_values_and_clean_args() {
        let mut rt = WindRuntime::new().expect("runtime");
        assert!(direct(rt.eval_cdp("({a: 1})", false)).is_object());
        let json = rt.eval_cdp("({a: 1, b: [2, 3]})", true);
        assert_eq!(by_value(json).as_deref(), Some("{\"a\":1,\"b\":[2,3]}"));
        assert_eq!(by_value(rt.eval_cdp("undefined", true)), None);
        let args = [Value::from_i32(6), Value::from_i32(7)];
        let called = rt.call_cdp("function(a,b){return a*b}", &args, false);
        assert_eq!(direct(called).as_i32(), Some(42));
        let object = rt.call_cdp("function(a){return {v:a}}", &args[..1], true);
        assert_eq!(by_value(object).as_deref(), Some("{\"v\":6}"));
        let cleaned = rt.eval_page("typeof $wind_call_arg_0 === 'undefined'");
        assert_eq!(cleaned.expect("clean").as_bool(), Some(true));
        let bad = rt.call_cdp("42", &[], false).expect_err("callable");
        assert_eq!(bad.kind, ErrorKind::TypeError);
        let syntax = rt.call_cdp("function(", &[], false).expect_err("syntax");
        assert_eq!(syntax.kind, ErrorKind::SyntaxError);
    }

    #[test]
    fn unhandled_rejections_reach_hook_and_take() {
        let mut rt = WindRuntime::new().expect("runtime");
        let log = Rc::new(RefCell::new(Vec::<(&'static str, Option<i32>)>::new()));
        let sink = Rc::clone(&log);
        rt.set_promise_rejection_hook(move |event| {
            sink.borrow_mut().push((event.kind, event.reason.as_i32()));
        });
        rt.eval_page("var first = Promise.reject(41); 0").unwrap();
        let pending = rt.take_unhandled_rejections();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].reason.as_i32(), Some(41));
        assert_eq!(log.borrow().as_slice(), &[("unhandled", Some(41))]);
        assert!(rt.take_unhandled_rejections().is_empty());
        rt.eval_page("first.catch(function() {}); 0").unwrap();
        assert_eq!(log.borrow()[1].0, "handled");
        let early = "var second = Promise.reject(7); second.catch(function() {}); 0";
        rt.eval_page(early).expect("handled early");
        assert!(rt.take_unhandled_rejections().is_empty());
        rt.eval_page("Promise.resolve(1).then(function() {})")
            .unwrap();
        assert_eq!(log.borrow().len(), 2);
    }

    #[derive(Default)]
    struct StoreLog {
        entries: HashMap<u32, Vec<u8>>,
        next: u32,
        fail_read: bool,
        flushes: u64,
    }

    fn install_store(rt: &mut WindRuntime, log: Rc<RefCell<StoreLog>>) {
        let (put_log, read_log) = (Rc::clone(&log), Rc::clone(&log));
        let (release_log, flush_log) = (Rc::clone(&log), Rc::clone(&log));
        let callbacks = CodeStoreCallbacks {
            put: Box::new(move |bytes| {
                let mut state = put_log.borrow_mut();
                state.next += 1;
                let key = state.next;
                state.entries.insert(key, bytes.to_vec());
                Some(key)
            }),
            read: Box::new(move |key, offset, len, out| {
                let state = read_log.borrow();
                if state.fail_read {
                    return false;
                }
                let Some(bytes) = state.entries.get(&key) else {
                    return false;
                };
                let end = offset + len;
                let Some(slice) = bytes.get(offset..end) else {
                    return false;
                };
                out.extend_from_slice(slice);
                true
            }),
            release: Box::new(move |key, _len| {
                release_log.borrow_mut().entries.remove(&key);
            }),
            flush: Box::new(move || flush_log.borrow_mut().flushes += 1),
        };
        rt.set_code_store_callbacks(1, callbacks);
    }

    #[test]
    fn code_store_callbacks_swap_chunks_and_report_boa_shape() {
        let mut rt = WindRuntime::new().expect("runtime");
        let log = Rc::new(RefCell::new(StoreLog::default()));
        install_store(&mut rt, Rc::clone(&log));
        rt.eval_page("var v = 42; v").expect("eval");
        let chunk = ChunkId::new(NonZeroU32::new(1).expect("chunk"));
        assert!(rt.evict_page_chunk(chunk).expect("evict"));
        rt.flush_code_store();
        let stats = rt.code_stats();
        assert_keys(&stats, CODE_KEYS);
        assert!(stats.contains("\"blocks\":") && !stats.contains("\"blocks\":0,"));
        assert!(stats.contains("\"swappedBlocks\":1,"));
        assert!(stats.contains("\"flushes\":1,"));
        assert!(!stats.contains("\"sourceTexts\":0,"));
        assert!(!stats.contains("\"sourceBytes\":0,"));
        assert_eq!(log.borrow().flushes, 1);
        assert_eq!(log.borrow().entries.len(), 1);
        rt.restore_page_chunk(chunk).expect("restore");
        assert!(log.borrow().entries.is_empty());
        let restored = rt.code_stats();
        assert!(restored.contains("\"swappedBlocks\":0,"));
        assert!(restored.contains("\"bytecodeReads\":1,"));
        assert!(restored.contains("\"storeFailures\":0,"));
        assert!(rt.evict_page_chunk(chunk).expect("evict again"));
        log.borrow_mut().fail_read = true;
        let error = rt.restore_page_chunk(chunk).expect_err("missing");
        assert_eq!(error.kind, ErrorKind::InternalError);
        let failed = rt.code_stats();
        assert!(failed.contains("\"storeFailures\":1,"));
        assert!(failed.contains("\"swappedBlocks\":1,"));
        assert_eq!(log.borrow().entries.len(), 1);
    }

    #[test]
    fn cycle_and_gc_stats_match_wire_shapes() {
        let mut rt = WindRuntime::new().expect("runtime");
        let stats = rt.cycle_stats();
        assert_keys(&stats, CYCLE_KEYS);
        assert!(stats.contains("\"ccRuns\":0,"));
        assert!(rt.cycle_collect(true) >= 0.0);
        assert!(rt.cycle_stats().contains("\"ccRuns\":1,"));
        assert_eq!(rt.cycle_collect(true), 0.0);
        assert!(rt.cycle_stats().contains("\"ccSkipped\":1,"));
        let alloc = "var garbage = { x: 1 }; garbage = null; 0";
        rt.eval_page(alloc).expect("alloc");
        assert!(rt.cycle_collect(true) >= 0.0);
        assert!(rt.cycle_stats().contains("\"ccRuns\":2,"));
        let collect = rt.force_collect();
        assert_keys(&collect, "beforeBytes afterBytes threshold");
        assert!(rt.cycle_collect(false) >= 0.0);
        assert!(rt.cycle_stats().contains("\"ccRuns\":3,"));
    }

    #[test]
    fn every_unhandled_rejection_is_reported_without_a_count_cap() {
        let mut rt = WindRuntime::new().expect("runtime");
        let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
        let sink = Rc::clone(&log);
        rt.set_promise_rejection_hook(move |event| sink.borrow_mut().push(event.kind));
        rt.eval_page("var ps = []; for (var i = 0; i < 300; i++) ps.push(Promise.reject(i)); 0")
            .unwrap();
        let pending = rt.take_unhandled_rejections();
        assert_eq!(pending.len(), 300);
        assert_eq!(log.borrow().len(), 300);
        assert_eq!(pending[0].reason.as_i32(), Some(0));
        assert_eq!(pending[299].reason.as_i32(), Some(299));
    }
}
