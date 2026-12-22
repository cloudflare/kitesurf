// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind alone in Wasm, to compare loading stored functions with compiling them. `bench.mjs`
//! calls one export for each step and takes the time around it.

use std::cell::RefCell;

use wind::error::{JsError, Span};
use wind::stored::{measure, write, Source, SourceHash, StoredFile, Take, WriteOptions};
use wind::value::ChunkId;
use wind::vm::Vm;

#[path = "../core/src/small_alloc.rs"]
#[allow(dead_code, clippy::all)]
mod small_alloc;
#[path = "../core/src/swap_alloc.rs"]
#[allow(dead_code, clippy::all)]
mod swap_alloc;

#[global_allocator]
static ALLOCATOR: swap_alloc::SwapAlloc = swap_alloc::SwapAlloc;

const HASH: SourceHash = [1; 32];
/// The size from which on pages defer functions, see `LAZY_MIN_BYTES` in the core.
const LAZY_MIN_BYTES: u32 = 512;

#[derive(Default)]
struct Bench {
    vm: Option<Vm>,
    /// First chunk of the script that was compiled last.
    first: usize,
    /// Source spans of the functions that ran, sorted.
    wanted: Vec<(u32, u32)>,
    out: Vec<u8>,
}

thread_local! {
    static BENCH: RefCell<Bench> = RefCell::default();
}

fn with<T>(run: impl FnOnce(&mut Bench) -> T) -> T {
    BENCH.with(|bench| run(&mut bench.borrow_mut()))
}

/// # Safety
/// `ptr` and `len` name a buffer that `alloc` returned and JavaScript filled.
unsafe fn bytes<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
    core::slice::from_raw_parts(ptr, len)
}

/// # Safety
/// As for `bytes`.
unsafe fn text<'a>(ptr: *const u8, len: usize) -> &'a str {
    core::str::from_utf8(bytes(ptr, len)).expect("the encoder writes UTF-8")
}

impl Bench {
    fn vm(&mut self) -> &mut Vm {
        self.vm.as_mut().expect("page")
    }

    /// Keeps the text of an error and returns -1 for it.
    fn result(&mut self, result: Result<i32, JsError>) -> i32 {
        result.unwrap_or_else(|error| {
            self.out = format!("{error} at {:?}", error.span).into_bytes();
            -1
        })
    }
}

#[no_mangle]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    Box::into_raw(vec![0u8; len].into_boxed_slice()).cast()
}

/// # Safety
/// `ptr` came from `alloc(len)`.
#[no_mangle]
pub unsafe extern "C" fn dealloc(ptr: *mut u8, len: usize) {
    drop(Box::from_raw(core::ptr::slice_from_raw_parts_mut(ptr, len)));
}

#[no_mangle]
pub extern "C" fn out_ptr() -> *const u8 {
    with(|bench| bench.out.as_ptr())
}

#[no_mangle]
pub extern "C" fn out_len() -> usize {
    with(|bench| bench.out.len())
}

/// Starts a page as the core does.
#[no_mangle]
pub extern "C" fn page() {
    let mut vm = wind::Realm::new_unshared().expect("realm").vm;
    vm.pin_bootstrap_atoms();
    vm.enable_lazy_compilation(LAZY_MIN_BYTES);
    with(|bench| bench.vm = Some(vm));
}

/// Sets the functions that ran, as sorted pairs of start and end.
/// # Safety
/// As for `bytes`.
#[no_mangle]
pub unsafe extern "C" fn want(ptr: *const u8, len: usize) {
    let pairs = bytes(ptr, len).chunks_exact(8);
    let word = |part: &[u8]| u32::from_le_bytes([part[0], part[1], part[2], part[3]]);
    with(|bench| bench.wanted = pairs.map(|pair| (word(pair), word(&pair[4..]))).collect());
}

fn is_wanted(wanted: &[(u32, u32)], span: Span) -> bool {
    wanted.binary_search(&(span.start, span.end)).is_ok()
}

/// Parses a script and compiles what is not deferred. Returns -1 if that fails.
/// # Safety
/// As for `bytes`.
#[no_mangle]
pub unsafe extern "C" fn compile_top(
    ptr: *const u8,
    len: usize,
    url: *const u8,
    end: usize,
) -> i32 {
    let (source, url) = (text(ptr, len), text(url, end));
    with(|bench| {
        bench.first = bench.vm().chunks.len();
        let result = bench.vm().compile_script_deferred(source, Some(url));
        bench.result(result.map(|_| 0))
    })
}

/// Loads the top level of a script, or returns -1 if the file does not fit.
/// # Safety
/// As for `bytes`. At `take` in the function table is the export of a carrier whose segment holds
/// the `size` bytes that `write_file` returned.
#[no_mangle]
pub unsafe extern "C" fn load_top(
    ptr: *const u8,
    len: usize,
    url: *const u8,
    end: usize,
    take: usize,
    size: u32,
) -> i32 {
    let (text, url) = (text(ptr, len), text(url, end));
    let source = Source { text, hash: HASH };
    let file = StoredFile::from_segment(core::mem::transmute::<usize, Take>(take), size);
    with(|bench| {
        bench.first = bench.vm().chunks.len();
        if let Err(refused) = bench.vm().check_stored(&source, &file) {
            bench.out = format!("{refused:?}").into_bytes();
            return -1;
        }
        let result = bench.vm().load_stored(&source, file, Some(url));
        bench.result(result.map(|_| 0))
    })
}

/// Loads or compiles the functions of the last script that ran.
#[no_mangle]
pub extern "C" fn rest() -> i32 {
    with(|bench| {
        let (first, wanted) = (bench.first, core::mem::take(&mut bench.wanted));
        let accept = |span| is_wanted(&wanted, span);
        let result = measure::call_functions(bench.vm(), first, &accept);
        bench.wanted = wanted;
        bench.result(result.map(|count| count as i32))
    })
}

/// Writes the file of a script. `ran` leaves out the functions that did not run.
/// # Safety
/// As for `bytes`.
#[no_mangle]
pub unsafe extern "C" fn write_file(ptr: *const u8, len: usize, ran: i32) -> i32 {
    let source = Source {
        text: text(ptr, len),
        hash: HASH,
    };
    with(|bench| {
        let wanted = core::mem::take(&mut bench.wanted);
        let accept = |span: Span| is_wanted(&wanted, span);
        let options = WriteOptions {
            only: (ran != 0).then_some(&accept as &dyn Fn(Span) -> bool),
            ..WriteOptions::default()
        };
        let result = write(&source, options);
        bench.wanted = wanted;
        let file = result.map(|file| bench.out = file);
        bench.result(file.map(|()| 0))
    })
}

/// Counters of the loader and the allocator, as JSON.
#[no_mangle]
pub extern "C" fn stats() {
    with(|bench| {
        bench.out = format!(
            "{{\"chunks\":{},\"stored\":\"{:?}\",\"heap\":{}}}",
            bench.vm().chunks.len(),
            bench.vm().stored_counts(),
            swap_alloc::stats_json(),
        )
        .into_bytes();
    });
}

/// Makes the next scripts compile completely, to compare their functions with loaded ones.
#[no_mangle]
pub extern "C" fn defer_nothing() {
    with(|bench| bench.vm().enable_lazy_compilation(u32::MAX));
}

fn atom_text(vm: &Vm, atom: wind::Atom) -> String {
    let private = atom.symbol_id().filter(|_| !atom.is_invalid());
    let raw = private.map_or(atom, |symbol| wind::Atom(symbol.0 & 0x3FFF_FFFF));
    format!("{}{:?}", private.is_some(), vm.atoms.resolve(raw))
}

/// Digests of the chunks that belong to functions that ran, without their children and spans.
#[no_mangle]
pub extern "C" fn digests() {
    use std::hash::{DefaultHasher, Hash, Hasher};
    with(|bench| {
        let wanted = core::mem::take(&mut bench.wanted);
        let vm = bench.vm();
        let mut list = Vec::new();
        for index in 1..=vm.chunks.len() as u32 {
            let id = ChunkId::new(core::num::NonZeroU32::new(index).expect("not zero"));
            let Some(body) = vm.chunks.get(id).and_then(|entry| entry.as_resident()) else {
                continue;
            };
            if !is_wanted(&wanted, body.source_span) {
                continue;
            }
            let mut hash = DefaultHasher::new();
            let numbers = (body.param_count, body.length, body.max_regs, body.flags.0);
            (numbers, &body.code, body.child_chunks.len()).hash(&mut hash);
            (body.source_span, body.text_span, atom_text(vm, body.name)).hash(&mut hash);
            for value in &body.consts {
                match (value.as_string(), value.as_bigint()) {
                    (Some(text), _) => vm.heap.string_code_units(text).hash(&mut hash),
                    (_, Some(number)) => vm.heap.bigint(number).hash(&mut hash),
                    _ => value.to_bits().hash(&mut hash),
                }
            }
            for &atom in &body.atoms {
                atom_text(vm, atom).hash(&mut hash);
            }
            for ic in &body.ics {
                (atom_text(vm, ic.atom), ic.shape.0, ic.slot_or_pic, ic.aux).hash(&mut hash);
            }
            format!("{:?}{:?}", body.upvalues, body.handlers).hash(&mut hash);
            list.push(hash.finish());
        }
        bench.wanted = wanted;
        bench.out = list.iter().flat_map(|hash| hash.to_le_bytes()).collect();
    });
}
