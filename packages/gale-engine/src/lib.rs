// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind and wave-dom in one module. `js_*` runs page scripts in Wind; `d_*` is the same DOM for
//! scripts in V8.
#![expect(
    clippy::missing_safety_doc,
    reason = "only gale-bench's engine.mjs calls these, with memory from `alloc`"
)]

mod dom;
mod wind_dom;

use dom::{count, dom};
use markup5ever::LocalName;
use std::alloc::{Layout, alloc as raw_alloc, dealloc as raw_dealloc};
use wave_dom::NodeId;
use wind::host::{HostHooks, RejectionOp};
use wind::realm::Realm;
use wind::value::{ObjectId, Value};
use wind::vm::Vm;

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn now() -> f64;
    /// Milliseconds since the navigation started. `visible` is 0 when only the environment looks.
    fn perf(visible: u32) -> f64;
    fn random() -> f64;
    /// Answers a question of the page. The answer comes through `host_reply`; 0 means none.
    fn host_call(ptr: *const u8, len: usize) -> u32;
}

struct Host {
    rejections: u32,
}
impl HostHooks<Vm> for Host {
    fn now_ms(&self) -> f64 {
        unsafe { now() }
    }
    fn random_f64(&mut self) -> f64 {
        unsafe { random() }
    }
    fn on_promise_rejection(&mut self, _vm: &mut Vm, _promise: ObjectId, op: RejectionOp) {
        if op == RejectionOp::Reject {
            self.rejections += 1;
        }
    }
}
static mut ANSWER: Vec<u8> = Vec::new();
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub extern "C" fn host_reply(len: usize) -> *mut u8 {
    unsafe {
        ANSWER.clear();
        ANSWER.resize(len, 0);
        ANSWER.as_mut_ptr()
    }
}
#[allow(static_mut_refs)]
pub fn ask_host(text: &str) -> Option<String> {
    unsafe {
        if host_call(text.as_ptr(), text.len()) == 0 {
            return None;
        }
        Some(String::from_utf8_lossy(&std::mem::take(&mut ANSWER)).into_owned())
    }
}
pub fn perf_now(visible: bool) -> f64 {
    unsafe { perf(u32::from(visible)) }
}
/// Parses a URL, optionally changes one part, and lists its parts, one per line.
pub fn url_parts(
    text: &str,
    base: Option<&str>,
    change: Option<(String, String)>,
) -> Option<String> {
    let mut u = match base {
        Some(base) => url::Url::parse(base).ok()?.join(text).ok()?,
        None => url::Url::parse(text).ok()?,
    };
    if let Some((part, value)) = change {
        match part.as_str() {
            "href" => url::quirks::set_href(&mut u, &value).ok()?,
            "protocol" => {
                let _ = url::quirks::set_protocol(&mut u, &value);
            }
            "username" => {
                let _ = url::quirks::set_username(&mut u, &value);
            }
            "password" => {
                let _ = url::quirks::set_password(&mut u, &value);
            }
            "host" => {
                let _ = url::quirks::set_host(&mut u, &value);
            }
            "hostname" => {
                let _ = url::quirks::set_hostname(&mut u, &value);
            }
            "port" => {
                let _ = url::quirks::set_port(&mut u, &value);
            }
            "pathname" => url::quirks::set_pathname(&mut u, &value),
            "search" => url::quirks::set_search(&mut u, &value),
            "hash" => url::quirks::set_hash(&mut u, &value),
            _ => {}
        }
    }
    use url::quirks as q;
    Some(
        [
            q::href(&u),
            q::protocol(&u),
            q::username(&u),
            q::password(&u),
            q::host(&u),
            q::hostname(&u),
            q::port(&u),
            q::pathname(&u),
            q::search(&u),
            q::hash(&u),
            &q::origin(&u),
        ]
        .join("\n"),
    )
}
static mut REALM: Option<Realm> = None;
/// The page's own `String`, taken before any script of the page runs.
static mut TO_STRING: Value = Value::UNDEFINED;
static mut HOST: Host = Host { rejections: 0 };
#[allow(static_mut_refs)]
fn realm() -> (&'static mut Realm, &'static mut Host) {
    unsafe { (REALM.as_mut().unwrap(), &mut HOST) }
}
unsafe fn text<'a>(ptr: *const u8, len: usize) -> &'a str {
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) }
}
fn reply(text: &str) {
    dom().out.clear();
    dom().out.extend_from_slice(text.as_bytes());
}

#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    unsafe { raw_alloc(Layout::from_size_align(len.max(1), 8).unwrap()) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    unsafe { raw_dealloc(ptr, Layout::from_size_align(len.max(1), 8).unwrap()) }
}
#[unsafe(no_mangle)]
pub extern "C" fn out_ptr() -> *const u8 {
    dom().out.as_ptr()
}
#[unsafe(no_mangle)]
pub extern "C" fn out_len() -> usize {
    dom().out.len()
}
/// Parses the page. Both front ends start here.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn page(html: *const u8, html_len: usize, css: *const u8, css_len: usize) {
    std::panic::set_hook(Box::new(|info| {
        reply(&format!("panic: {info}"));
    }));
    unsafe { dom::install(text(html, html_len), text(css, css_len)) };
}
/// Style resolution, so that later DOM writes meet a styled tree like in a real page. Not timed.
#[unsafe(no_mangle)]
pub extern "C" fn resolve_styles() {
    dom().doc.resolve_styles();
}

// ---- Wind ----
#[unsafe(no_mangle)]
pub extern "C" fn js_new() -> i32 {
    let mut realm = match Realm::new_unshared() {
        Ok(realm) => realm,
        Err(error) => {
            reply(&format!("{error:?}"));
            return -1;
        }
    };
    #[allow(static_mut_refs)]
    let host = unsafe { &mut HOST };
    let result = realm
        .vm
        .eval_source_named(host, "String", None)
        .and_then(|string| {
            realm.vm.native_objects.push(string);
            unsafe { TO_STRING = string };
            wind_dom::install(&mut realm.vm, host)
        });
    unsafe { REALM = Some(realm) };
    match result {
        Ok(()) => 0,
        Err(error) => {
            reply(&format!("{error:?}"));
            -1
        }
    }
}
/// How scripts from now on are compiled: functions of `min_bytes` or more when they are first
/// called, as pages have it. Zero puts off every function it can, and the largest number none.
#[unsafe(no_mangle)]
pub extern "C" fn js_lazy(min_bytes: u32) {
    let vm = &mut realm().0.vm;
    match min_bytes {
        0 => vm.enable_lazy_compilation_forced(),
        u32::MAX => {}
        _ => vm.enable_lazy_compilation(min_bytes),
    }
}
/// Gives the realm a finite budget of work. Pages have one, and counting it slows down every loop.
#[unsafe(no_mangle)]
pub extern "C" fn js_budget() {
    realm().0.vm.reset_fuel(1 << 60);
}
/// Functions put off so far, how many of those were compiled, and from how many bytes of source.
#[unsafe(no_mangle)]
pub extern "C" fn js_lazy_stats() {
    let (created, compiled, bytes) = realm().0.vm.lazy_run_stats();
    reply(&format!("{created} {compiled} {bytes}"));
}
/// Calls a function the page's environment registered, with one text argument, then runs
/// microtasks. A numeric result is returned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn js_hook(
    name: *const u8,
    name_len: usize,
    ptr: *const u8,
    len: usize,
) -> f64 {
    let Some(&hook) = wind_dom::bridge()
        .hooks
        .get(unsafe { text(name, name_len) })
    else {
        return f64::NAN;
    };
    let (realm, host) = realm();
    let vm = &mut realm.vm;
    host.rejections = 0;
    let arg = wind_dom::text_value(vm, unsafe { text(ptr, len) });
    let outcome = vm
        .call_value(hook, Value::UNDEFINED, &[arg], host)
        .and_then(|value| {
            wind::finish_job(vm, host, value, usize::MAX)?;
            Ok(value)
        });
    match outcome {
        Ok(value) => value
            .as_f64()
            .or_else(|| value.as_i32().map(f64::from))
            .unwrap_or(0.0),
        Err(error) => {
            reply(&format!("{error:?}"));
            f64::INFINITY
        }
    }
}
/// JavaScript's `String(value)`, or an empty string when that throws.
pub fn object_text(vm: &mut Vm, value: Value) -> Value {
    #[allow(static_mut_refs)]
    let host = unsafe { &mut HOST };
    vm.call_value(unsafe { TO_STRING }, Value::UNDEFINED, &[value], host)
        .ok()
        .filter(|text| text.is_string())
        .unwrap_or_else(|| Value::from_string(wind::value::StringId::EMPTY))
}
/// Runs a script and its microtasks. The completion value lands in the reply.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn js_eval(ptr: *const u8, len: usize) -> i32 {
    let source = unsafe { text(ptr, len) };
    let (realm, host) = realm();
    let vm = &mut realm.vm;
    host.rejections = 0;
    let outcome = vm.eval_source_named(host, source, None).and_then(|value| {
        wind::finish_job(vm, host, value, usize::MAX)?;
        Ok(value)
    });
    match outcome.and_then(|value| {
        if value.is_string() {
            Ok(value)
        } else {
            vm.call_value(unsafe { TO_STRING }, Value::UNDEFINED, &[value], host)
        }
    }) {
        Ok(value) => {
            let text = value
                .as_string()
                .map(|id| String::from_utf16_lossy(&vm.heap.string_code_units(id)))
                .unwrap_or_default();
            reply(&text);
            0
        }
        Err(error) => {
            reply(&format!("{error:?}"));
            -1
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn js_rejections() -> u32 {
    realm().1.rejections
}
#[unsafe(no_mangle)]
pub extern "C" fn js_gc_count() -> u32 {
    realm().0.vm.heap.gc_count() as u32
}
#[unsafe(no_mangle)]
pub extern "C" fn js_live_bytes() -> u32 {
    realm().0.vm.heap.live_bytes() as u32
}
#[unsafe(no_mangle)]
pub extern "C" fn js_log() {
    let log = std::mem::take(&mut wind_dom::bridge().log).join("\n");
    reply(&log);
}
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub extern "C" fn counts() {
    let mut text = String::new();
    for (name, n) in dom::OPS.iter().zip(unsafe { dom::COUNTS.iter_mut() }) {
        text.push_str(&format!("{name}\t{n}\n"));
        *n = 0;
    }
    reply(&text);
}

// ---- Gale ----
#[cfg(feature = "gale")]
fn reply_bytes(bytes: &[u8]) {
    dom().out.clear();
    dom().out.extend_from_slice(bytes);
}
#[cfg(feature = "gale")]
static mut SOURCES: Vec<String> = Vec::new();
#[cfg(feature = "gale")]
static mut HINTS: Option<String> = None;
#[cfg(feature = "gale")]
static mut COMPILED: Option<gale::Output> = None;
#[cfg(feature = "gale")]
/// Records what scripts do from now on.
#[unsafe(no_mangle)]
pub extern "C" fn gale_learn() {
    realm().0.vm.gale_learn();
}
#[cfg(feature = "gale")]
#[unsafe(no_mangle)]
pub extern "C" fn gale_profile() {
    let text = realm().0.vm.gale_profile();
    reply(&text);
}
#[cfg(feature = "gale")]
/// Adds a script to compile functions from.
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub unsafe extern "C" fn gale_source(ptr: *const u8, len: usize) {
    unsafe { SOURCES.push(text(ptr, len).to_owned()) };
}
#[cfg(feature = "gale")]
/// Sets optional static AOT hints (see `gale::Hints::parse`) for the next `gale_compile`.
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub unsafe extern "C" fn gale_hints(ptr: *const u8, len: usize) {
    unsafe { HINTS = Some(text(ptr, len).to_owned()) };
}
#[cfg(feature = "gale")]
/// Compiles the added scripts' hot functions. Needs a realm in which nothing ran.
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub unsafe extern "C" fn gale_compile(profile: *const u8, len: usize, bits: u32) -> i32 {
    let sources: Vec<&str> = unsafe { SOURCES.iter().map(|s| &**s).collect() };
    let hints_raw = unsafe { HINTS.take() };
    let parsed_hints = match hints_raw.as_deref() {
        Some(raw) => match gale::Hints::parse(raw) {
            Some(h) => Some(h),
            None => {
                reply("unreadable hints");
                return -1;
            }
        },
        None => None,
    };
    let result = if let Some(hints) = parsed_hints.as_ref() {
        match wind::vm::gale::profile::Profile::parse(unsafe { text(profile, len) }) {
            Some(p) => gale::compile_profile(
                &mut realm().0.vm,
                &sources,
                p,
                Some(hints),
                gale::Options::from_bits(bits),
            ),
            None => Err("unreadable profile".into()),
        }
    } else {
        gale::compile(
            &mut realm().0.vm,
            &sources,
            unsafe { text(profile, len) },
            gale::Options::from_bits(bits),
        )
    };
    match result {
        Ok(out) => {
            unsafe { COMPILED = Some(out) };
            0
        }
        Err(error) => {
            reply(&error);
            -1
        }
    }
}
#[cfg(feature = "gale")]
/// Compiles hot functions directly from the live realm's profile and chunks.
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub extern "C" fn gale_compile_live(bits: u32) -> i32 {
    match gale::compile_live(&mut realm().0.vm, gale::Options::from_bits(bits)) {
        Ok(out) => {
            unsafe { COMPILED = Some(out) };
            0
        }
        Err(error) => {
            reply(&error);
            -1
        }
    }
}
#[cfg(feature = "gale")]
/// Drops the cached compiled output before snapshotting linear memory.
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub extern "C" fn gale_clear_compiled() {
    unsafe { COMPILED = None };
}
#[cfg(feature = "gale")]
/// Puts the module (0), its link data (1) or the compiler's log (2) in the reply.
#[unsafe(no_mangle)]
#[allow(static_mut_refs)]
pub extern "C" fn gale_result(which: u32) {
    let Some(out) = (unsafe { COMPILED.as_ref() }) else {
        return;
    };
    reply_bytes(match which {
        0 => &out.wasm,
        1 => &out.meta,
        _ => out.log.as_bytes(),
    });
}
#[cfg(feature = "gale")]
/// Makes a compiled module callable. Its functions are in the table from `base`. Comes right after
/// `js_new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gale_link(meta: *const u8, len: usize, base: u32, stress: u32) -> i32 {
    let meta =
        wind::vm::gale::rt::Meta::from_bytes(unsafe { std::slice::from_raw_parts(meta, len) });
    let (realm, host) = realm();
    match realm.vm.gale_link(host, meta, base, stress) {
        Ok(()) => 0,
        Err(error) => {
            reply(&error);
            -1
        }
    }
}
#[cfg(feature = "gale")]
/// Links a compiled module into a live hot-swapped realm whose linear memory was restored.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gale_link_live(
    meta: *const u8,
    len: usize,
    base: u32,
    stress: u32,
) -> i32 {
    let meta =
        wind::vm::gale::rt::Meta::from_bytes(unsafe { std::slice::from_raw_parts(meta, len) });
    let (realm, host) = realm();
    match realm.vm.gale_link_live(host, meta, base, stress) {
        Ok(()) => 0,
        Err(error) => {
            reply(&error);
            -1
        }
    }
}
#[cfg(feature = "gale")]
#[unsafe(no_mangle)]
pub extern "C" fn __gale_preamble_addr() -> usize {
    gale::emit::preamble_addr()
}
#[cfg(feature = "gale")]
#[unsafe(no_mangle)]
pub extern "C" fn gale_stats() {
    let text = realm().0.vm.gale_stats();
    reply(&text);
}
// ---- V8: node ids, name numbers and value numbers in, the same out. 0 is null. ----
#[inline(always)]
fn id(raw: u32) -> NodeId {
    unsafe { NodeId::from_raw(raw).unwrap_unchecked() }
}
#[inline(always)]
fn raw(node: Option<NodeId>) -> u32 {
    node.map_or(0, NodeId::raw)
}
macro_rules! exports { ($(fn $name:ident($op:expr $(, $arg:ident)*) -> $ret:ty $body:block)*) => { $(#[unsafe(no_mangle)] pub unsafe extern "C" fn $name($($arg: u32),*) -> $ret { count($op); $body })* }; }
exports! {
    fn d_root(8) -> u32 { dom().doc.root().raw() }
    fn d_type(0, n) -> u32 { dom().node_type(id(n)) }
    // Name number plus one, or 0 when `n` is not an element.
    fn d_name(1, n) -> u32 { dom().element_name(id(n)).map_or(0, |name| name + 1) }
    fn d_parent(3, n) -> u32 { raw(dom().doc.links(id(n)).and_then(|l| l.parent)) }
    fn d_first(4, n) -> u32 { raw(dom().doc.links(id(n)).and_then(|l| l.first_child())) }
    fn d_last(5, n) -> u32 { raw(dom().doc.last_child(id(n))) }
    fn d_next(6, n) -> u32 { raw(dom().doc.links(id(n)).and_then(|l| l.next_sibling)) }
    fn d_prev(7, n) -> u32 { raw(dom().doc.prev_sibling(id(n))) }
    fn d_create(9, name) -> u32 { dom().create_element(name).raw() }
    fn d_text(10, ptr, len) -> u32 { dom().doc.create_text(unsafe { text(ptr as *const u8, len as usize) }).raw() }
    fn d_insert(11, parent, child, before) -> u32 { u32::from(dom().insert(id(parent), id(child), NodeId::from_raw(before))) }
    fn d_remove(13, parent, child) -> u32 { u32::from(dom().remove_child(id(parent), id(child))) }
    fn d_get_text_content(14, n) -> () { let text = dom().doc.text_content(id(n)); reply(&text) }
    fn d_set_text_content(15, n, ptr, len) -> () { dom().set_text_content(id(n), unsafe { text(ptr as *const u8, len as usize) }) }
    fn d_get_data(16, n) -> () { let d = dom(); d.out.clear(); if let Some(text) = d.data(id(n)).map(str::to_owned) { d.out.extend_from_slice(text.as_bytes()); } }
    fn d_set_data(17, n, ptr, len) -> () { dom().doc.set_text(id(n), unsafe { text(ptr as *const u8, len as usize) }); }
    fn d_set_attr(18, n, name, value) -> () { let d = dom(); let value = unsafe { &*(&*d.values[value as usize] as *const str) }; d.set_attr(id(n), name, value) }
    fn d_set_attr_text(18, n, name, ptr, len) -> () { dom().set_attr(id(n), name, unsafe { text(ptr as *const u8, len as usize) }) }
    // Number of the value in Wave's string table plus one, or 0 when absent.
    fn d_attr(19, n, name) -> u32 { dom().attr_value_index(id(n), name).map_or(0, |index| index + 1) }
    fn d_remove_attr(20, n, name) -> () { dom().remove_attr(id(n), name) }
    fn d_get_value(22, n) -> () { let d = dom(); d.out.clear(); let text = d.live_value(id(n)).or_else(|| d.doc.attr(id(n), &markup5ever::local_name!("value"))).unwrap_or(if wind_dom::is_checkable(id(n)) { "on" } else { "" }).to_owned(); d.out.extend_from_slice(text.as_bytes()) }
    fn d_set_value(23, n, ptr, len) -> () { dom().doc.set_text_input_value(id(n), unsafe { text(ptr as *const u8, len as usize) }); }
    fn d_checked(24, n) -> u32 { u32::from(dom().checked(id(n))) }
    fn d_set_checked(25, n, on) -> () { dom().doc.set_checkbox_checked(id(n), on != 0); }
    fn d_selection_start(26, n) -> u32 { dom().selection(id(n)).0 as u32 }
    fn d_selection_end(26, n) -> u32 { dom().selection(id(n)).1 as u32 }
    fn d_set_focus(27, n) -> () { dom().set_focus(NodeId::from_raw(n)) }
    fn d_focus(27) -> u32 { raw(dom().focus) }
    fn d_query(28, n, ptr, len) -> u32 { raw(dom().doc.query_selector(id(n), unsafe { text(ptr as *const u8, len as usize) }).ok().flatten()) }
    fn d_by_id(28, ptr, len) -> u32 { raw(dom().doc.get_element_by_id(unsafe { text(ptr as *const u8, len as usize) })) }
    fn d_ns(0, n) -> u32 { dom().ns_of(id(n)) }
    fn d_create_ns(9, ns, ptr, len) -> u32 { dom().create_ns(ns, unsafe { text(ptr as *const u8, len as usize) }).raw() }
    fn d_comment(10, ptr, len) -> u32 { dom().doc.create_comment(unsafe { text(ptr as *const u8, len as usize) }).raw() }
    fn d_fragment(10) -> u32 { dom().doc.create_node(wave_dom::NodeKind::Document).raw() }
    // Number of matches, or -1 for a bad selector.
    fn d_query_all(28, n, ptr, len) -> i32 { match dom().doc.query_selector_all(id(n), unsafe { text(ptr as *const u8, len as usize) }) { Ok(found) => { dom().found = found; dom().found.len() as i32 } Err(e) => { reply(&e); -1 } } }
    fn d_found(28, i) -> u32 { raw(dom().found.get(i as usize).copied()) }
    fn d_inserted(11) -> u32 { dom().inserted.len() as u32 }
    fn d_inserted_at(11, i) -> u32 { raw(dom().inserted.get(i as usize).copied()) }
    fn d_inserted_clear(11) -> () { dom().inserted.clear() }
    fn d_matches(28, n, ptr, len) -> i32 { match dom().doc.try_parse_selector_list(unsafe { text(ptr as *const u8, len as usize) }) { Ok(list) => i32::from(dom().doc.matches_selector_raw(id(n), &list)), Err(e) => { reply(&e); -1 } } }
    fn d_closest(28, n, ptr, len) -> i32 { match dom().doc.try_parse_selector_list(unsafe { text(ptr as *const u8, len as usize) }) { Ok(list) => raw(dom().doc.closest_raw(id(n), &list)) as i32, Err(e) => { reply(&e); -1 } } }
    fn d_get_inner(29, n) -> () { let text = dom().doc.inner_html(id(n)); reply(&text) }
    fn d_get_outer(29, n) -> () { let text = dom().doc.outer_html(id(n)); reply(&text) }
    fn d_set_inner(15, n, ptr, len) -> () { let n = id(n); while let Some(child) = dom().doc.links(n).and_then(|l| l.first_child()) { dom().doc.detach_node(child); } if len > 0 { dom().doc.set_inner_html(n, unsafe { text(ptr as *const u8, len as usize) }); } }
    fn d_clone(9, n, deep) -> u32 { dom().clone_node(id(n), deep != 0).raw() }
    fn d_connected(3, n) -> u32 { u32::from(dom().doc.is_in_document(id(n))) }
    fn d_template(4, n) -> u32 { raw(dom().doc.template_contents(id(n))) }
    fn d_stylesheet(18, n, ptr, len) -> () { dom().doc.add_linked_stylesheet(id(n), unsafe { text(ptr as *const u8, len as usize) }, None) }
    fn d_attr_names(29, n) -> () { let d = dom(); let text = d.doc.element(id(n)).map(|el| el.attrs(d.doc.attr_pool()).iter().map(dom::qualified).collect::<Vec<_>>().join(" ")).unwrap_or_default(); reply(&text) }
}
/// The number of a name, registering it on first use.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn d_name_number(ptr: *const u8, len: usize) -> u32 {
    let local = LocalName::from(unsafe { text(ptr, len) });
    dom().name_id(local)
}
#[unsafe(no_mangle)]
pub extern "C" fn d_name_text(number: u32) {
    let name = dom().names[number as usize].to_string();
    reply(&name);
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn d_value_number(ptr: *const u8, len: usize) -> u32 {
    let values = &mut dom().values;
    values.push(unsafe { text(ptr, len) }.into());
    values.len() as u32 - 1
}
/// Attribute value text by the number `d_attr` returned, minus one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn d_attr_text(n: u32, name: u32) {
    let text = dom().attr_text(id(n), name).unwrap_or("").to_owned();
    reply(&text);
}
#[allow(dead_code)]
fn _unused(_: Value) {}
