// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind alone in one Wasm module, to replay the regular expressions of recorded pages.
#![expect(
    clippy::missing_safety_doc,
    static_mut_refs,
    reason = "only this package's scripts call these, with memory from `alloc`"
)]

use std::alloc::{Layout, alloc as raw_alloc, dealloc as raw_dealloc};
use wind::host::HostHooks;
use wind::realm::Realm;
use wind::vm::Vm;

struct Host;
impl HostHooks<Vm> for Host {}

static mut REALM: Option<Realm> = None;
static mut OUT: Vec<u8> = Vec::new();

fn reply(text: &str) {
    unsafe { OUT = text.as_bytes().to_vec() };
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
    unsafe { OUT.as_ptr() }
}
#[unsafe(no_mangle)]
pub extern "C" fn out_len() -> usize {
    unsafe { OUT.len() }
}

#[unsafe(no_mangle)]
pub extern "C" fn js_new() -> i32 {
    std::panic::set_hook(Box::new(|info| reply(&format!("panic: {info}"))));
    match Realm::new_unshared() {
        Ok(mut realm) => {
            // Pages run with a finite budget.
            realm.vm.reset_fuel(1 << 60);
            unsafe { REALM = Some(realm) };
            0
        }
        Err(error) => {
            reply(&format!("{error:?}"));
            -1
        }
    }
}

/// Whether to answer `test` and failed matches from a table.
#[unsafe(no_mangle)]
pub extern "C" fn re_tables(on: u32) {
    wind::builtins::regexp::engine::use_tables(on != 0);
}

/// Runs a script and its microtasks. A completion value that is a string lands in the reply.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn js_eval(ptr: *const u8, len: usize) -> i32 {
    let source = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) };
    let vm = unsafe { &mut REALM.as_mut().unwrap().vm };
    let result = vm.eval_source_named(&mut Host, source, None);
    let done = result.and_then(|value| {
        wind::finish_job(vm, &mut Host, value, usize::MAX)?;
        Ok(value)
    });
    match done {
        Ok(value) => {
            let text = value.as_string().map(|id| vm.heap.string_code_units(id));
            reply(&text.map_or(String::new(), |units| String::from_utf16_lossy(&units)));
            0
        }
        Err(error) => {
            reply(&format!("{error:?}"));
            -1
        }
    }
}
