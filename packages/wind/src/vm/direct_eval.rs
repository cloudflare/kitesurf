// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct eval runtime execution and arguments object construction.

use core::ops::ControlFlow;
use alloc::sync::Arc;
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError, error_parts, error_wrap};
use crate::heap::{ClosureData, FLAG_CALLABLE, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::string::EvalSource;
use crate::value::{ChunkId, StringId, SymbolId, Value};

use crate::compiler::lazy_store::{EvalLazy, MIN_LAZY_EVAL_SOURCE};
use crate::parser::ast::Program;
use crate::vm::eval_scope::{EvalScope, parse_eval_scope};
use crate::vm::frame::{CallFrame, FRAME_IS_STRICT};
use crate::vm::{call, iter, property, property_cold, upvalue, ExtOutcome, Vm};

use super::{data_script, global_declarations};
use super::{ExtArgs, Step, holder_window_values, put, read_reg, set_dest, unhandled, with_env};

#[rustfmt::skip]
#[optimize(size)]
fn chunk_named(vm: &Vm, chunk: ChunkId, name: &str) -> bool {
    vm.atoms.resolve(vm.chunk_name(chunk)) == Some(name)
}
const LEXICAL_MARKER_BIT: u32 = 0x4000_0000;
// Small direct-eval bundles run most of their functions immediately, so deferring them
// double-parses and raises peak memory. Forced mode still uses MIN_LAZY_EVAL_SOURCE.
const MIN_LAZY_DIRECT_EVAL_SOURCE: usize = 64 * 1024;
const GLOBAL_VAR_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::ENUMERABLE);

#[optimize(size)]
fn lexical_marker(atom: Atom) -> Atom {
    Atom::from_symbol(SymbolId(atom.0 | LEXICAL_MARKER_BIT))
}

#[optimize(size)]
pub(super) fn is_lexical_global(vm: &Vm, atom: Atom) -> bool {
    vm.global_index.contains(lexical_marker(atom))
}

#[optimize(size)]
fn global_name(vm: &Vm, atom: Atom) -> String {
    vm.atoms.resolve(atom).unwrap_or("<global>").to_owned()
}

#[optimize(size)]
pub(crate) fn tdz_error(vm: &Vm, atom: Atom) -> JsError {
    let name = global_name(vm, atom);
    error_wrap(
        ErrorKind::ReferenceError,
        "Cannot access '",
        &name,
        "' before initialization",
    )
}

#[optimize(size)]
fn not_defined_error(vm: &Vm, atom: Atom) -> JsError {
    let name = global_name(vm, atom);
    error_parts(
        ErrorKind::ReferenceError,
        &[name.as_str(), " is not defined"],
    )
}

pub(crate) enum GlobalLookup {
    Value(Value),
    Tdz,
    Missing,
}

#[optimize(size)]
pub(crate) fn lookup_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
) -> Result<GlobalLookup, JsError> {
    if vm.uses_hidden_global(atom) {
        return match vm.hidden_global(atom) {
            Some(value) => Ok(GlobalLookup::Value(value)),
            None => Ok(GlobalLookup::Missing),
        };
    }
    lookup_page_global(vm, host, atom)
}

/// Resolves a global name against page bindings and `globalThis`, ignoring `hidden_globals`.
/// Indirect data scripts call this so builtin callback frames cannot read internal values.
#[optimize(size)]
pub(crate) fn lookup_page_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
) -> Result<GlobalLookup, JsError> {
    if let Some(&(ns_atom, prop_atom)) = vm.live_globals.get(&atom) {
        let Some(namespace) = vm.global_binding(ns_atom).map(|b| b.value) else {
            return Ok(GlobalLookup::Missing);
        };
        let value = property::get_property(vm, host, namespace, prop_atom)?;
        return Ok(GlobalLookup::Value(value));
    }
    if let Some(binding) = vm.global_binding(atom) {
        return Ok(if binding.defined {
            GlobalLookup::Value(binding.value)
        } else {
            GlobalLookup::Tdz
        });
    }
    if let Some(global) = vm.global_object {
        let target = Value::from_object(global);
        if property_cold::has_property_full(vm, host, target, atom)? {
            let value = property::get_property(vm, host, target, atom)?;
            return Ok(GlobalLookup::Value(value));
        }
    }
    Ok(GlobalLookup::Missing)
}

#[optimize(size)]
pub(crate) fn is_global_object(vm: &Vm, value: Value) -> bool {
    matches!((value.as_object(), vm.global_object), (Some(id), Some(global)) if id == global)
}

#[optimize(size)]
pub(super) fn already_declared(vm: &Vm, atom: Atom) -> JsError {
    let name = global_name(vm, atom);
    error_wrap(
        ErrorKind::SyntaxError,
        "Identifier '",
        &name,
        "' has already been declared",
    )
}
/// Whether `atom` is a global `const` that has its value. The write that gives it one looks like
/// any other, so only the ones after it can be told to be wrong.
#[optimize(size)]
pub(super) fn is_constant_global(vm: &Vm, atom: Atom) -> bool {
    let marker = vm.global_binding(lexical_marker(atom));
    marker.is_some_and(|marker| marker.value == Value::TRUE)
        && vm
            .global_binding(atom)
            .is_some_and(|binding| binding.defined)
}

/// Creates a global lexical binding. `global_declarations::check` has found no conflict.
/// The marker of a `const` is true, for scripts that were compiled without seeing it.
#[optimize(size)]
pub(crate) fn declare_global_lexical(vm: &mut Vm, atom: Atom, constant: bool) {
    let marker = lexical_marker(atom);
    let new = vm.global_binding(marker).is_none();
    if new {
        vm.declare_global(marker, super::bool_value(constant), true);
    }
    // The name can already be a property of the global object, which the declaration hides. The
    // slot of an import has its value before the module declares it.
    let hides = new && !vm.is_module_slot_atom(atom);
    if hides || !vm.global_binding(atom).is_some_and(|b| b.defined) {
        vm.declare_global(atom, Value::EMPTY, false);
    }
}

/// Creates a global `var` or function that `global_declarations::check` has allowed.
#[optimize(size)]
pub(crate) fn declare_global_var(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
    function: bool,
) -> Result<(), JsError> {
    if vm.is_hidden_global_atom(atom) && vm.hidden_globals_allowed() {
        if vm.hidden_global(atom).is_none() {
            vm.declare_hidden(atom, Value::UNDEFINED);
        }
        return Ok(());
    }
    let eval_chunk = vm
        .frames
        .last()
        .copied()
        .is_some_and(|f| chunk_named(vm, f.chunk(), "eval"));
    if global_declarations::declare_on_window(vm, host, atom, function, eval_chunk)? {
        return Ok(());
    }
    let flags = if eval_chunk {
        PropertyFlags::DEFAULT
    } else {
        GLOBAL_VAR_FLAGS
    };
    if function && let Some(global) = vm.global_object {
        global_declarations::define_function(vm, host, global, atom, flags)?;
    }
    if vm.global_binding(atom).is_some_and(|b| b.defined) {
        return Ok(());
    }
    let mut value = Value::UNDEFINED;
    if let Some(global) = vm.global_object {
        let key = property::atom_key_value(vm, atom);
        let target = Value::from_object(global);
        if let Some(desc) = property::get_own_property_desc(vm, host, target, key)? {
            // Every read of a getter has to call it, so its value must not be kept.
            if desc.get.is_some() || desc.set.is_some() {
                return Ok(());
            }
            value = desc.value.unwrap_or(Value::UNDEFINED);
        } else if !property_cold::define_data_property(vm, host, global, atom, value, flags)? {
            return Err(property::type_error("cannot define global property"));
        }
    }
    vm.declare_global(atom, value, true);
    Ok(())
}
/// Stores in a global `let`, `const` or class. Initialization goes through `init_global_lexical`,
/// so every assignment reaching here must find an initialized, mutable binding.
#[optimize(size)]
fn assign_lexical(vm: &mut Vm, atom: Atom, value: Value) -> Result<bool, JsError> {
    if !vm.global_binding(atom).is_some_and(|b| b.defined) {
        return Err(tdz_error(vm, atom));
    }
    if is_constant_global(vm, atom) {
        return Err(property::type_error("Assignment to constant variable."));
    }
    vm.declare_global(atom, value, true);
    Ok(true)
}
/// Initializes a global lexical binding from its declaration, bypassing the assignment TDZ check.
/// Rejects non-lexical or already-initialized bindings so assignments cannot reuse this path.
#[optimize(size)]
pub(crate) fn init_global_lexical(vm: &mut Vm, atom: Atom, value: Value) -> Result<(), JsError> {
    if vm.is_hidden_global_atom(atom) && vm.hidden_globals_allowed() {
        vm.declare_hidden(atom, value);
        return Ok(());
    }
    if !is_lexical_global(vm, atom) {
        return Err(property::type_error("Invalid lexical initialization."));
    }
    if vm.global_binding(atom).is_some_and(|b| b.defined) {
        return Err(property::type_error("Assignment to constant variable."));
    }
    vm.declare_global(atom, value, true);
    Ok(())
}
#[optimize(size)]
pub(crate) fn assign_global_identifier(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    if vm.is_hidden_global_atom(atom) && vm.hidden_globals_allowed() {
        vm.declare_hidden(atom, value);
        return Ok(true);
    }
    assign_page_global_identifier(vm, host, atom, value, strict)
}
/// Assigns to a page global binding or `globalThis`, ignoring `hidden_globals`.
/// Indirect data scripts call this so builtin callback frames cannot overwrite internals.
#[optimize(size)]
pub(crate) fn assign_page_global_identifier(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
    value: Value,
    strict: bool,
) -> Result<bool, JsError> {
    if is_lexical_global(vm, atom) {
        return assign_lexical(vm, atom, value);
    }
    if vm.is_module_slot_atom(atom) {
        vm.declare_global(atom, value, true);
        return Ok(true);
    }
    let has_binding = vm.global_binding(atom).is_some();
    let Some(global) = vm.global_object else {
        if strict && !has_binding {
            return Err(not_defined_error(vm, atom));
        }
        vm.declare_global(atom, value, true);
        return Ok(true);
    };
    let target = Value::from_object(global);
    let has_property = property_cold::has_property_full(vm, host, target, atom)?;
    if strict && !has_binding && !has_property {
        return Err(not_defined_error(vm, atom));
    }
    let written = property::set_property(vm, host, target, atom, value, strict)?;
    if written {
        cache_global_write(vm, atom, value);
    }
    Ok(written)
}
#[rustfmt::skip]
#[optimize(size)]
pub(crate) fn sync_global_write(vm: &mut Vm, atom: Atom, value: Value) {
    if vm.is_module_slot_atom(atom) { return; }
    if !is_lexical_global(vm, atom) { cache_global_write(vm, atom, value); }
}
/// Follows a `defineProperty` on the global object. A plain write reports its value, but this can
/// also turn the property into a getter, which every read of the name has to call.
#[optimize(size)]
pub(crate) fn sync_global_definition(vm: &mut Vm, id: crate::value::ObjectId, atom: Atom) {
    // A proxy decides for itself what a definition does, and it has no properties to read back.
    let global = vm.global_object == Some(id) && vm.heap.kind_of(id) != ObjectKind::Proxy;
    if !global || vm.is_module_slot_atom(atom) || is_lexical_global(vm, atom) {
        return;
    }
    match property::own_private(vm, id, atom) {
        Some((flags, value, _)) if !flags.is_accessor() => vm.declare_global(atom, value, true),
        _ => clear_global_identifier(vm, atom),
    }
}
/// Keeps a binding for a written global, except when the value went to the page's window or to a
/// setter. A read then has to ask again, because either can answer with something else.
#[optimize(size)]
fn cache_global_write(vm: &mut Vm, atom: Atom, value: Value) {
    // A write can end on the page's window, or in a setter that the global inherits.
    let clear = vm.global_object.is_some_and(|global| {
        property::is_window_backed(vm, global, atom)
            || (vm.heap.kind_of(global) == ObjectKind::Ordinary
                && property::own_private(vm, global, atom)
                    .is_none_or(|(flags, ..)| flags.is_accessor()))
    });
    if clear {
        clear_global_identifier(vm, atom);
    } else {
        vm.declare_global(atom, value, true);
    }
}
#[rustfmt::skip]
#[optimize(size)]
pub(crate) fn clear_global_identifier(vm: &mut Vm, atom: Atom) {
    if is_lexical_global(vm, atom) { return; }
    vm.remove_binding(atom);
}
#[optimize(size)]
fn is_intrinsic_eval(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return false;
    }
    vm.natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| vm.atoms.resolve(native.name) == Some("eval"))
}

fn has_no_eval_decls(program: &Program) -> bool {
    program.statements().iter().all(|&id| {
        matches!(
            program.arena.stmt(id).kind,
            crate::parser::ast::StmtKind::Expr { .. }
                | crate::parser::ast::StmtKind::Empty
                | crate::parser::ast::StmtKind::Debugger
        )
    })
}

/// Checks the names that sloppy eval code adds to the globals and creates its functions.
#[optimize(size)]
fn declare_eval_functions(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    program: &Program,
) -> Result<(), JsError> {
    if program.strict || has_no_eval_decls(program) {
        return Ok(());
    }
    let functions = top_function_names(program);
    let mut vars = program.eval_declared_names();
    vars.retain(|name| !functions.contains(name));
    let names = global_declarations::Declarations {
        lexicals: Vec::new(),
        functions,
        vars: vars.to_vec(),
    };
    global_declarations::check(vm, host, &names)?;
    if let Some(global) = vm.global_object {
        for &atom in &names.functions {
            let flags = PropertyFlags::DEFAULT;
            global_declarations::define_function(vm, host, global, atom, flags)?;
        }
    }
    Ok(())
}

const MAX_OUTER_PARENS: usize = 8;
const MAX_LITERAL_NATIVE_DEPTH: u32 = 64;

fn trim_json_ws(bytes: &[u8], mut start: usize, mut end: usize) -> (usize, usize) {
    while start < end && matches!(bytes[start], b' ' | b'\t' | b'\n' | b'\r') {
        start += 1;
    }
    while end > start && matches!(bytes[end - 1], b' ' | b'\t' | b'\n' | b'\r') {
        end -= 1;
    }
    (start, end)
}

/// Strips outer JSON whitespace, trailing semicolons, and balanced `(...)` pairs so bare
/// `{...}` blocks and non-literal scripts bail out in O(1) before invoking `json_codec`.
fn peel_json_literal(text: &str) -> Option<core::ops::Range<usize>> {
    let bytes = text.as_bytes();
    let (mut start, mut end) = trim_json_ws(bytes, 0, bytes.len());
    while end > start && bytes[end - 1] == b';' {
        (_, end) = trim_json_ws(bytes, start, end - 1);
    }
    let mut parens = 0usize;
    while parens < MAX_OUTER_PARENS
        && end - start >= 2
        && bytes[start] == b'('
        && bytes[end - 1] == b')'
    {
        parens += 1;
        (start, end) = trim_json_ws(bytes, start + 1, end - 1);
    }
    if start >= end {
        return None;
    }
    let slice = &bytes[start..end];
    let first = slice[0];
    let last = slice[slice.len() - 1];
    let ok = match first {
        b'[' => last == b']',
        b'{' => parens > 0 && last == b'}',
        b'"' => parens > 0 && last == b'"' && slice.len() >= 2,
        b't' => parens > 0 && slice == b"true",
        b'f' => parens > 0 && slice == b"false",
        b'n' => parens > 0 && slice == b"null",
        b'-' | b'0'..=b'9' => parens > 0 && last.is_ascii_digit(),
        _ => false,
    };
    ok.then_some(start..end)
}

/// Evaluates a JSON-shaped literal directly into `vm.heap`, returning `None` on any syntax
/// or limit outside the fast path so the JS parser and compiler run unchanged.
fn try_parse_literal(vm: &mut Vm, text: &str, known_ascii: bool) -> Option<Result<Value, JsError>> {
    if vm.installing_builtins
        || vm.frames.len() >= crate::vm::frame::MAX_CALL_DEPTH
        || vm.native_depth >= MAX_LITERAL_NATIVE_DEPTH
    {
        return None;
    }
    let range = peel_json_literal(text)?;
    let inner = &text[range];
    if !known_ascii && crate::names::has_stand_in(inner) {
        return None;
    }
    let value = crate::builtins::json_codec::json_parse_js_literal(vm, inner).ok()?;
    vm.clear_pending_thrown();
    if vm.fuel != u64::MAX
        && let Err(err) = vm.charge_work(inner.len() as u64)
    {
        return Some(Err(err));
    }
    Some(Ok(value))
}

/// Entry point for top-level scripts and `ks_eval_page` when source is already a `&str`.
/// Roots VM state under `gc_zeal` when `peel_json_literal` matches and parsing may allocate.
pub(super) fn try_eval_literal_str(vm: &mut Vm, text: &str) -> Option<Result<Value, JsError>> {
    if cfg!(feature = "gc_zeal") && peel_json_literal(text).is_some() {
        let base = vm.enter_roots();
        let result = try_parse_literal(vm, text, false);
        vm.exit_roots(base);
        return result;
    }
    try_parse_literal(vm, text, false)
}

/// Evaluates a direct-eval string as a JSON literal without promoting it to a shared source,
/// or returns the source to compile without copying ropes a second time.
#[inline(never)]
fn direct_source(
    vm: &mut Vm,
    source_id: StringId,
) -> ControlFlow<Result<Value, JsError>, (EvalSource, bool)> {
    if let Some(text) = vm.heap.strings.ascii_text(source_id) {
        if peel_json_literal(text).is_some() {
            let taken = vm.heap.strings.take_parse_text(source_id);
            let result = try_parse_literal(vm, taken.as_str(), true);
            vm.heap.strings.restore_parse_text(taken);
            if let Some(result) = result {
                return ControlFlow::Break(result);
            }
        }
        return ControlFlow::Continue(vm.heap.strings.share_eval_source(source_id));
    }
    let known_ascii = vm.heap.strings.is_ascii(source_id);
    let (text, decode_surrogates) = crate::parser::string_source(&vm.heap.strings, source_id);
    if !decode_surrogates && let Some(result) = try_parse_literal(vm, &text, known_ascii) {
        return ControlFlow::Break(result);
    }
    ControlFlow::Continue((EvalSource::Owned(text), decode_surrogates))
}

/// Runs an indirect eval that is a JSON literal or data script, or returns the source to
/// compile. Data leaves no code behind that could share the text, so its string stays flat.
#[inline(never)]
fn indirect_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source_id: StringId,
) -> ControlFlow<Result<Value, JsError>, (EvalSource, bool)> {
    if let Some(text) = vm.heap.strings.ascii_text(source_id) {
        if peel_json_literal(text).is_some() {
            let taken = vm.heap.strings.take_parse_text(source_id);
            let result = try_parse_literal(vm, taken.as_str(), true);
            vm.heap.strings.restore_parse_text(taken);
            if let Some(result) = result {
                return ControlFlow::Break(result);
            }
        }
        let copy = data_script::candidate_text(vm, source_id);
        if let Some((text, false)) = &copy
            && let Some(result) = data_script::try_eval_indirect_data_script(vm, host, text)
        {
            return ControlFlow::Break(result);
        }
        return ControlFlow::Continue(match copy {
            Some((text, decode_surrogates))
                if !vm.heap.strings.can_share_eval_source(source_id) =>
            {
                (EvalSource::Owned(text), decode_surrogates)
            }
            _ => vm.heap.strings.share_eval_source(source_id),
        });
    }
    let known_ascii = vm.heap.strings.is_ascii(source_id);
    let (text, decode_surrogates) = crate::parser::string_source(&vm.heap.strings, source_id);
    if !decode_surrogates {
        if let Some(result) = try_parse_literal(vm, &text, known_ascii) {
            return ControlFlow::Break(result);
        }
        if let Some(result) = data_script::try_eval_indirect_data_script(vm, host, &text) {
            return ControlFlow::Break(result);
        }
    }
    ControlFlow::Continue((EvalSource::Owned(text), decode_surrogates))
}

/// Runs code passed to `eval` under another name. Its `let`, `const` and strict `var` bindings
/// belong to the code itself, and only sloppy `var` and functions become globals.
#[optimize(size)]
pub(crate) fn indirect_eval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source_id: StringId,
) -> Result<Value, JsError> {
    let base = vm.enter_roots();
    vm.root_temp(Value::from_string(source_id));
    vm.collect_if_due(host, vm.heap.strings.len(source_id) as usize);
    let found = indirect_source(vm, host, source_id);
    vm.exit_roots(base);
    let (source, decode_surrogates) = match found {
        ControlFlow::Break(result) => return result,
        ControlFlow::Continue(source) => source,
    };
    let lazy = vm.lazy_enabled
        && !vm.installing_builtins
        && !decode_surrogates
        && (cfg!(feature = "preparse_all") || source.as_str().len() >= MIN_LAZY_EVAL_SOURCE);
    let preparse_min_bytes = if !lazy {
        0
    } else if vm.lazy_policy.force || cfg!(feature = "preparse_all") {
        1
    } else {
        vm.lazy_policy.min_bytes
    };
    let rules = crate::parser::EvalRules {
        decode_surrogates,
        proposals: vm.proposals,
        skip_lazy_blocks: !lazy,
        skip_lazy_refs: !lazy,
        preparse_min_bytes,
        in_indirect_eval: true,
        source_text: match &source {
            EvalSource::Shared(arc) => Some(Arc::clone(arc)),
            EvalSource::Owned(_) => None,
        },
        ..Default::default()
    };
    vm.heap.ensure_parse_room(source.as_str().len());
    let (arena, mut lazy_refs) = if lazy {
        vm.chunks.take_parser_scratch(source.as_str().len())
    } else {
        (vm.chunks.take_ast_arena(source.as_str().len()), None)
    };
    let parsed = crate::parser::parse_script_rules_with_scratch(
        source.as_str(),
        &mut vm.atoms,
        false,
        rules,
        arena,
        &mut lazy_refs,
    );
    if lazy {
        vm.chunks.return_lazy_refs(lazy_refs);
    }
    let mut program = parsed?;
    declare_eval_functions(vm, host, &program)?;
    let first = vm.chunks.mark();
    let scope = EvalScope {
        script: true,
        ..EvalScope::default()
    };
    let (script, arc) = match &source {
        EvalSource::Shared(arc) => {
            let script = lazy.then(|| vm.lazy_store.add_script(Arc::clone(arc)));
            (script, Some(Arc::clone(arc)))
        }
        EvalSource::Owned(text) => {
            let arc = lazy.then(|| crate::compiler::bytecode::source_text_from_str(text.as_str()));
            let script = arc
                .as_ref()
                .map(|arc| vm.lazy_store.add_script(Arc::clone(arc)));
            (script, arc)
        }
    };
    let compiled = compile_eval_program(&mut program, vm, &scope, false, script);
    vm.chunks.return_ast_arena(program.arena);
    let chunk = compiled?;
    if !decode_surrogates {
        match (source, arc) {
            (EvalSource::Shared(arc), _) => vm.chunks.set_source_text(first, &arc),
            (EvalSource::Owned(_), Some(arc)) => {
                vm.chunks.add_source(first, &arc);
                let bytes = vm.chunks.page_bytes();
                vm.heap.external.set_code_bytes(bytes);
            }
            (EvalSource::Owned(text), None) => {
                let arc = crate::compiler::bytecode::source_text_from_string(text);
                vm.attach_source_shared(first, &arc);
            }
        }
    } else {
        drop(source);
    }
    let base = vm.enter_roots();
    let closure = crate::builtins::install::alloc_script_closure(vm, chunk);
    vm.root_temp(closure);
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let result = vm.call_value_weighted(
        closure,
        this,
        &[],
        host,
        super::property_cold::ACCESSOR_STACK_WEIGHT,
    );
    vm.exit_roots(base);
    result
}

#[rustfmt::skip]
fn top_function_names(program: &Program) -> Vec<Atom> {
    use crate::parser::ast::StmtKind;
    let arena = &program.arena;
    let mut out = Vec::new();
    for &stmt in program.statements() {
        if let StmtKind::FunctionDecl { func } = &arena.stmt(stmt).kind
            && let Some(atom) = arena.functions[func.0 as usize].name { out.push(atom); }
    }
    out
}
fn make_eval_closure(
    vm: &mut Vm,
    chunk: ChunkId,
    frame_index: usize,
    source: u8,
) -> Result<Value, JsError> {
    let frame = vm.frames[frame_index];
    let descriptors = vm.chunk_body(chunk)?.upvalues.clone();
    let env =
        with_env::source_node(vm, frame.reg_base() as usize, source).and_then(Value::as_object);
    let base = vm.enter_roots();
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= FLAG_CALLABLE;
    let object = vm.heap.alloc_object(SlabClass::Class0, header);
    let value = Value::from_object(object);
    vm.heap.roots.push(value);
    let upvalues = upvalue::resolve_upvalues(vm, frame_index, frame.reg_base(), &descriptors);
    let home = upvalue::closure_home(vm, frame.closure());
    let index = if env.is_none() && upvalues.is_empty() && home.is_none() {
        0
    } else {
        let upvalues = vm.heap.upval_lists.alloc_slice(&upvalues);
        vm.heap.alloc_closure(ClosureData {
            env,
            upvalues,
            home,
        })
    };
    vm.heap
        .set_payload(object, call::closure_payload(index, Some(chunk)));
    vm.exit_roots(base);
    Ok(value)
}

#[inline(never)]
#[optimize(size)]
fn compile_eval_program(
    program: &mut Program,
    vm: &mut Vm,
    eval_scope: &EvalScope,
    class_init: bool,
    lazy_script: Option<u32>,
) -> Result<ChunkId, JsError> {
    if let Some(script) = lazy_script {
        let first = vm.chunks.mark();
        let mut store = core::mem::take(&mut vm.lazy_store);
        let policy = store.policy;
        let proposals = vm.proposals;
        let result = {
            let mut lazy = EvalLazy {
                store: &mut store,
                script,
                policy,
                proposals,
            };
            program.compile_direct_eval(
                &mut vm.heap,
                &mut vm.atoms,
                &mut vm.chunks,
                eval_scope,
                class_init,
                Some(&mut lazy),
            )
        };
        if result.is_err() {
            // A collection would free the entries of stubs that stay behind, and by then their
            // numbers can belong to other functions.
            vm.chunks.truncate(first);
            vm.chunks.body_bytes = vm.chunks.body_bytes.saturating_sub(store.undo_pending());
        }
        store.drop_empty_script(script);
        vm.lazy_store = store;
        return result.map_err(crate::parser::PError::into_inner);
    }
    program
        .compile_direct_eval(
            &mut vm.heap,
            &mut vm.atoms,
            &mut vm.chunks,
            eval_scope,
            class_init,
            None,
        )
        .map_err(crate::parser::PError::into_inner)
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
#[optimize(size)]
fn prepare_direct_eval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: CallFrame,
    frame_index: usize,
    strict: bool,
    source: EvalSource,
    decode_surrogates: bool,
    args: ExtArgs,
    source_reg: u8,
) -> Result<(Value, Value), JsError> {
    let mut eval_scope = parse_eval_scope(vm, frame.chunk(), args.atom_hi16());
    let new_target = vm.atoms.known_or_intern(Atom::NEW_TARGET, "new.target");
    let private_names: Vec<String> = eval_scope
        .bindings
        .iter()
        .filter_map(|binding| vm.atoms.resolve(binding.atom))
        .filter_map(|name| name.strip_prefix("\0#").map(str::to_owned))
        .collect();
    let privates = private_names
        .into_iter()
        .map(|name| vm.atoms.intern(&name))
        .collect();
    let class_init = args.b1() & 1 != 0;
    eval_scope.super_call = args.b1() & 4 != 0;
    let min_source = if vm.lazy_policy.force {
        MIN_LAZY_EVAL_SOURCE
    } else {
        MIN_LAZY_DIRECT_EVAL_SOURCE
    };
    let lazy = vm.lazy_enabled
        && !vm.installing_builtins
        && !decode_surrogates
        && (cfg!(feature = "preparse_all") || source.as_str().len() >= min_source);
    let preparse_min_bytes = if !lazy {
        0
    } else if vm.lazy_policy.force || cfg!(feature = "preparse_all") {
        1
    } else {
        vm.lazy_policy.min_bytes
    };
    let rules = crate::parser::EvalRules {
        allow_super: upvalue::closure_home(vm, frame.closure()).is_some(),
        allow_super_call: eval_scope.super_call,
        allow_new_target: eval_scope.bindings.iter().any(|b| b.atom == new_target),
        class_init,
        privates,
        decode_surrogates,
        is_module: false,
        await_reserved: false,
        yield_reserved: false,
        proposals: vm.proposals,
        skip_lazy_blocks: !lazy,
        skip_lazy_refs: !lazy,
        preparse_min_bytes,
        in_direct_eval: true,
        in_indirect_eval: false,
        source_text: match &source {
            EvalSource::Shared(arc) => Some(Arc::clone(arc)),
            EvalSource::Owned(_) => None,
        },
    };
    vm.heap.ensure_parse_room(source.as_str().len());
    let (arena, mut lazy_refs) = vm.chunks.take_parser_scratch(source.as_str().len());
    let parsed = crate::parser::parse_script_rules_with_scratch(
        source.as_str(),
        &mut vm.atoms,
        strict,
        rules,
        arena,
        &mut lazy_refs,
    );
    vm.chunks.return_lazy_refs(lazy_refs);
    let mut program = parsed?;
    if eval_scope.script {
        declare_eval_functions(vm, host, &program)?;
    }
    let first = vm.chunks.mark();
    let (script, owned_source, source) = match source {
        EvalSource::Shared(arc) => {
            let script = lazy.then(|| vm.lazy_store.add_script(Arc::clone(&arc)));
            (script, false, EvalSource::Shared(arc))
        }
        EvalSource::Owned(text) if lazy => {
            let arc = crate::compiler::bytecode::source_text_from_string(text);
            let script = vm.lazy_store.add_script(Arc::clone(&arc));
            (Some(script), true, EvalSource::Shared(arc))
        }
        EvalSource::Owned(text) => (None, true, EvalSource::Owned(text)),
    };
    let compiled = compile_eval_program(&mut program, vm, &eval_scope, class_init, script);
    vm.chunks.return_ast_arena(program.arena);
    let chunk = compiled?;
    if !decode_surrogates {
        match (owned_source, source) {
            (false, EvalSource::Shared(arc)) => vm.chunks.set_source_text(first, &arc),
            (true, EvalSource::Shared(arc)) => vm.attach_source_shared(first, &arc),
            (true, EvalSource::Owned(text)) => {
                let arc = crate::compiler::bytecode::source_text_from_string(text);
                vm.attach_source_shared(first, &arc);
            }
            (false, EvalSource::Owned(_)) => {}
        }
    }
    let closure = make_eval_closure(vm, chunk, frame_index, source_reg)?;
    // Direct eval reads caller `this` through its upvalue; avoid putting EMPTY in frame reg 0.
    // Leaving reg 0 defined keeps call_value_weighted from receiving an uninitialized value.
    let this = read_reg(vm, frame.reg_base() as usize, 0);
    Ok((
        closure,
        if this.is_empty() {
            Value::UNDEFINED
        } else {
            this
        },
    ))
}

#[optimize(size)]
pub(super) fn direct_eval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    instr_pc: u32,
) -> Step {
    let window = usize::from(args.reg0());
    let spread = args.b1() & 2 != 0;
    let holder_spread = args.b1() & 8 != 0;
    // Verified direct eval allows a == 254 with b0 == 0 (end == 256), where a + 2 overflows u8.
    // Widen to usize and skip empty spreads so boundary windows never wrap or panic.
    let spread_values = if !spread {
        None
    } else if args.b0() == 0 {
        Some(Vec::new())
    } else if let Ok(start) = u8::try_from(window + 2) {
        if holder_spread {
            Some(holder_window_values(vm, base, start, args.b0())?)
        } else {
            Some(iter::spread_arguments(vm, host, base, start, args.b0())?)
        }
    } else {
        Some(Vec::new())
    };
    let callee = read_reg(vm, base, args.reg0());
    if !is_intrinsic_eval(vm, callee) {
        if let Some(values) = spread_values {
            let receiver = vm
                .regs
                .get(base + window + 1)
                .copied()
                .unwrap_or(Value::UNDEFINED);
            let value = vm.call_value(callee, receiver, &values, host)?;
            set_dest(vm, base + window, value);
            return Ok(ExtOutcome::Continue);
        }
        return Ok(call::call_ic(vm, host, args.reg0(), args.b0(), instr_pc, instr_pc + 2).into());
    }
    let source_reg = (args.arg0 >> 8) as u8;
    let arg = if spread {
        spread_values
            .and_then(|values| values.first().copied())
            .unwrap_or(Value::UNDEFINED)
    } else if args.b0() == 0 {
        Value::UNDEFINED
    } else {
        vm.regs
            .get(base + window + 2)
            .copied()
            .unwrap_or(Value::UNDEFINED)
    };
    let Some(source_id) = arg.as_string() else {
        return Ok(put(vm, base, args.reg0(), arg));
    };
    let Some(frame) = vm.frames.last().copied() else {
        return unhandled();
    };
    let root_base = vm.enter_roots();
    vm.root_temp(Value::from_string(source_id));
    vm.collect_if_due(host, vm.heap.strings.len(source_id) as usize);
    let found = direct_source(vm, source_id);
    vm.exit_roots(root_base);
    let (source, decode_surrogates) = match found {
        ControlFlow::Break(result) => {
            set_dest(vm, base + window, result?);
            return Ok(ExtOutcome::Continue);
        }
        ControlFlow::Continue(source) => source,
    };
    let strict = frame.has_flag(FRAME_IS_STRICT);
    if !strict {
        let slot = frame.reg_base() as usize;
        if vm
            .regs
            .get(slot)
            .is_some_and(|value| value.is_undefined() || value.is_null())
            && let Some(global) = vm.global_object
            && let Some(entry) = vm.regs.get_mut(slot)
        {
            *entry = Value::from_object(global);
        }
    }
    let frame_index = vm.frames.len() - 1;
    let (closure, this) = prepare_direct_eval(
        vm,
        host,
        frame,
        frame_index,
        strict,
        source,
        decode_surrogates,
        args,
        source_reg,
    )?;
    let value = vm.call_value_weighted(
        closure,
        this,
        &[],
        host,
        super::property_cold::ACCESSOR_STACK_WEIGHT,
    )?;
    set_dest(vm, base + window, value);
    Ok(ExtOutcome::Continue)
}

#[cfg(test)]
#[path = "direct_eval/literal_tests.rs"]
mod literal_tests;
#[cfg(test)]
#[path = "direct_eval/tests.rs"]
mod tests;
