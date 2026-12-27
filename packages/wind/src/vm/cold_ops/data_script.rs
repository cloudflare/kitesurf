// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct evaluation of large single-binding JSON data scripts without building an AST or chunk.
//! Large object/array literal scripts otherwise keep AST, source copies, and bytecode live at once.

use crate::atom::Atom;
use crate::builtins::json_codec::json_parse_js_literal;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::{StringId, Value};
use crate::vm::{Vm, property};

use super::direct_eval::{self, GlobalLookup};
use super::global_declarations;

/// Scripts shorter than this compile cheaply through the normal path and keep full source spans.
/// Large data files above this size would otherwise allocate tens of megabytes of AST and bytecode.
const MIN_DATA_SCRIPT_BYTES: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    Var,
    Let,
    Const,
}

#[derive(Clone, Copy)]
enum Target<'a> {
    Decl(DeclKind, &'a str),
    Global(&'a str),
    Member { base: &'a str, prop: &'a str },
}

/// Evaluates a top-level assignment or declaration of a JSON object/array directly into the heap.
/// Returns `None` for syntax outside the fast path so the JS compiler runs with exact semantics.
#[optimize(size)]
pub(crate) fn try_eval_data_script(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: &str,
) -> Option<Result<Value, JsError>> {
    if vm.installing_builtins || !vm.frames.is_empty() {
        return None;
    }
    if let Some(result) = direct_eval::try_eval_literal_str(vm, source) {
        return Some(result);
    }
    if source.len() < MIN_DATA_SCRIPT_BYTES {
        return None;
    }
    let (target, rhs) = parse_header(source)?;
    eval_target(vm, host, target, rhs)
}

/// Fast-paths indirect eval assignments, leaving eval-scoped declarations to the JS compiler.
/// Returns `None` for any syntax outside the fast path so the compiler runs with exact semantics.
#[optimize(size)]
pub(crate) fn try_eval_indirect_data_script(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: &str,
) -> Option<Result<Value, JsError>> {
    if vm.installing_builtins || source.len() < MIN_DATA_SCRIPT_BYTES {
        return None;
    }
    let (target, rhs) = parse_assignment(source)?;
    eval_target(vm, host, target, rhs)
}

/// Copies the source of an indirect eval that can be a data script, and tells whether it holds
/// lone surrogates. Flat ASCII is looked at in place, since most of it is code.
#[optimize(size)]
pub(crate) fn candidate_text(vm: &Vm, source: StringId) -> Option<(String, bool)> {
    let strings = &vm.heap.strings;
    if vm.installing_builtins || (strings.len(source) as usize) < MIN_DATA_SCRIPT_BYTES {
        return None;
    }
    let flat = strings.ascii_text(source);
    if flat.is_some_and(|text| parse_assignment(text).is_none()) {
        return None;
    }
    Some(crate::parser::string_source(strings, source))
}

/// Rejects private-use stand-in characters so `json_codec` never misinterprets literal source
/// text as lone surrogates; all other UTF-8 and `\uXXXX` escapes match JS string literals.
#[optimize(size)]
fn eval_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Target<'_>,
    rhs: &str,
) -> Option<Result<Value, JsError>> {
    if crate::names::has_stand_in(rhs) {
        return None;
    }
    let base = vm.enter_roots();
    let result = (|| {
        let value = json_parse_js_literal(vm, rhs).ok()?;
        vm.clear_pending_thrown();
        vm.root_temp(value);
        Some(apply_target(vm, host, target, value))
    })();
    vm.exit_roots(base);
    result
}

#[optimize(size)]
fn apply_target(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Target<'_>,
    value: Value,
) -> Result<Value, JsError> {
    match target {
        Target::Decl(kind, ident) => {
            let atom = vm.atoms.intern(ident);
            bind_global(vm, host, kind, atom, value)?;
            Ok(Value::UNDEFINED)
        }
        Target::Global(ident) => assign_global(vm, host, ident, value),
        Target::Member { base, prop } => assign_member(vm, host, base, prop, value),
    }
}

#[optimize(size)]
fn assign_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    ident: &str,
    value: Value,
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(ident);
    if direct_eval::is_lexical_global(vm, atom)
        && !vm.global_binding(atom).is_some_and(|b| b.defined)
    {
        return Err(direct_eval::tdz_error(vm, atom));
    }
    direct_eval::assign_global_identifier(vm, host, atom, value, false)?;
    Ok(value)
}

#[optimize(size)]
fn assign_member(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: &str,
    prop: &str,
    value: Value,
) -> Result<Value, JsError> {
    let base_atom = vm.atoms.intern(base);
    let base_val = match direct_eval::lookup_global(vm, host, base_atom)? {
        GlobalLookup::Value(found) => found,
        GlobalLookup::Tdz => return Err(direct_eval::tdz_error(vm, base_atom)),
        GlobalLookup::Missing => {
            return Err(JsError::new(
                ErrorKind::ReferenceError,
                format!("{base} is not defined"),
            ));
        }
    };
    vm.root_temp(base_val);
    let prop_atom = vm.atoms.intern(prop);
    property::set_property(vm, host, base_val, prop_atom, value, false)?;
    Ok(value)
}

#[optimize(size)]
fn bind_global(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    kind: DeclKind,
    atom: Atom,
    value: Value,
) -> Result<(), JsError> {
    let mut decls = global_declarations::Declarations::default();
    match kind {
        DeclKind::Var => decls.vars.push(atom),
        DeclKind::Let | DeclKind::Const => decls.lexicals.push(atom),
    }
    global_declarations::check(vm, host, &decls)?;
    match kind {
        DeclKind::Var => {
            direct_eval::declare_global_var(vm, host, atom, false)?;
            vm.forget_place(atom);
            direct_eval::assign_global_identifier(vm, host, atom, value, false)?;
        }
        DeclKind::Let | DeclKind::Const => {
            direct_eval::declare_global_lexical(vm, atom, kind == DeclKind::Const);
            vm.forget_place(atom);
            vm.declare_global(atom, value, true);
        }
    }
    Ok(())
}

#[optimize(size)]
fn parse_assignment(source: &str) -> Option<(Target<'_>, &str)> {
    parse_header(source).filter(|(target, _)| !matches!(target, Target::Decl(..)))
}

#[optimize(size)]
fn parse_header(source: &str) -> Option<(Target<'_>, &str)> {
    let bytes = source.as_bytes();
    let pos = skip_ws_and_comments(bytes, 0)?;
    let word_end = scan_ident(bytes, pos)?;
    let word = &source[pos..word_end];
    let after = skip_ws_and_comments(bytes, word_end)?;
    let (target, eq_pos) = parse_target(source, bytes, word, word_end, after)?;
    let rhs_start = skip_ws_and_comments(bytes, eq_pos + 1)?;
    let rhs_end = trim_trailing_semi(bytes, rhs_start)?;
    let first = *bytes.get(rhs_start)?;
    let last = *bytes.get(rhs_end.checked_sub(1)?)?;
    if !matches!((first, last), (b'{', b'}') | (b'[', b']')) {
        return None;
    }
    Some((target, &source[rhs_start..rhs_end]))
}

#[optimize(size)]
fn parse_target<'a>(
    source: &'a str,
    bytes: &[u8],
    word: &'a str,
    word_end: usize,
    after: usize,
) -> Option<(Target<'a>, usize)> {
    if let Some(kind) = decl_keyword(word) {
        if after == word_end {
            return None;
        }
        let ident_end = scan_ident(bytes, after)?;
        let ident = &source[after..ident_end];
        if is_reserved_ident(ident) {
            return None;
        }
        let eq_pos = skip_ws_and_comments(bytes, ident_end)?;
        return (bytes.get(eq_pos) == Some(&b'=')).then_some((Target::Decl(kind, ident), eq_pos));
    }
    if bytes.get(after) == Some(&b'.') {
        if !matches!(word, "window" | "self" | "globalThis") {
            return None;
        }
        let prop_start = skip_ws_and_comments(bytes, after + 1)?;
        let prop_end = scan_ident(bytes, prop_start)?;
        let prop = &source[prop_start..prop_end];
        let eq_pos = skip_ws_and_comments(bytes, prop_end)?;
        let target = Target::Member { base: word, prop };
        return (bytes.get(eq_pos) == Some(&b'=')).then_some((target, eq_pos));
    }
    if bytes.get(after) == Some(&b'=') && !is_reserved_ident(word) {
        return Some((Target::Global(word), after));
    }
    None
}

#[optimize(size)]
fn decl_keyword(word: &str) -> Option<DeclKind> {
    match word {
        "var" => Some(DeclKind::Var),
        "let" => Some(DeclKind::Let),
        "const" => Some(DeclKind::Const),
        _ => None,
    }
}

#[optimize(size)]
fn skip_ws_and_comments(bytes: &[u8], mut pos: usize) -> Option<usize> {
    while let Some(&byte) = bytes.get(pos) {
        if matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
            pos += 1;
            continue;
        }
        if byte == b'/' && bytes.get(pos + 1) == Some(&b'/') {
            pos = skip_line_comment(bytes, pos + 2)?;
            continue;
        }
        if byte == b'/' && bytes.get(pos + 1) == Some(&b'*') {
            pos = skip_block_comment(bytes, pos + 2)?;
            continue;
        }
        break;
    }
    Some(pos)
}

#[optimize(size)]
fn skip_line_comment(bytes: &[u8], mut pos: usize) -> Option<usize> {
    while let Some(&byte) = bytes.get(pos) {
        if !byte.is_ascii() {
            return None;
        }
        pos += 1;
        if byte == b'\n' || byte == b'\r' {
            break;
        }
    }
    Some(pos)
}

#[optimize(size)]
fn skip_block_comment(bytes: &[u8], mut pos: usize) -> Option<usize> {
    while let Some(&byte) = bytes.get(pos) {
        if byte == b'*' && bytes.get(pos + 1) == Some(&b'/') {
            return Some(pos + 2);
        }
        pos += 1;
    }
    None
}

#[optimize(size)]
fn scan_ident(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    if !(first.is_ascii_alphabetic() || first == b'_' || first == b'$') {
        return None;
    }
    let mut end = start + 1;
    while let Some(&byte) = bytes.get(end) {
        if !(byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$') {
            break;
        }
        end += 1;
    }
    Some(end)
}

#[optimize(size)]
fn trim_trailing_semi(bytes: &[u8], min_start: usize) -> Option<usize> {
    let mut end = trim_trailing_ws(bytes, bytes.len(), min_start);
    if end > min_start && bytes[end - 1] == b';' {
        end = trim_trailing_ws(bytes, end - 1, min_start);
    }
    (end > min_start).then_some(end)
}

#[optimize(size)]
fn trim_trailing_ws(bytes: &[u8], mut end: usize, min_start: usize) -> usize {
    while end > min_start && matches!(bytes[end - 1], b' ' | b'\t' | b'\n' | b'\r') {
        end -= 1;
    }
    end
}

#[optimize(size)]
fn is_reserved_ident(ident: &str) -> bool {
    matches!(
        ident,
        "await"
            | "async"
            | "arguments"
            | "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "eval"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "implements"
            | "import"
            | "in"
            | "instanceof"
            | "interface"
            | "let"
            | "new"
            | "null"
            | "package"
            | "private"
            | "protected"
            | "public"
            | "return"
            | "static"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
            | "yield"
    )
}

#[cfg(test)]
#[path = "data_script_tests.rs"]
mod tests;
