// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct evaluation of large single-binding JSON data scripts without building an AST or chunk.
//! Large object/array literal scripts otherwise keep AST, source copies, and bytecode live at once.

use crate::atom::Atom;
use crate::builtins::json_codec::json_parse_into_heap;
use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::Value;
use crate::vm::Vm;

use super::{direct_eval, global_declarations};

/// Scripts shorter than this compile cheaply through the normal path and keep full source spans.
/// Large data files above this size would otherwise allocate tens of megabytes of AST and bytecode.
const MIN_DATA_SCRIPT_BYTES: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeclKind {
    Var,
    Let,
    Const,
}

/// Evaluates a top-level `var`/`let`/`const <ident> = <JSON>;` script directly into the heap.
/// Returns `None` for any syntax or feature outside strict ASCII JSON so the JS compiler runs.
pub(crate) fn try_eval_data_script(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    source: &str,
) -> Option<Result<Value, JsError>> {
    if vm.installing_builtins || !vm.frames.is_empty() || source.len() < MIN_DATA_SCRIPT_BYTES {
        return None;
    }
    let (kind, ident, rhs) = parse_header(source)?;
    if !is_plain_ascii_json_candidate(rhs) {
        return None;
    }
    let proto_obj = vm.intrinsics.object_proto;
    let proto_arr = vm.intrinsics.array_proto;
    let Ok(value) = json_parse_into_heap(rhs, &mut vm.heap, &mut vm.atoms, proto_obj, proto_arr)
    else {
        return None;
    };
    vm.clear_pending_thrown();
    let base = vm.enter_roots();
    vm.root_temp(value);
    let atom = vm.atoms.intern(ident);
    let result = bind_global(vm, host, kind, atom, value);
    vm.exit_roots(base);
    Some(result.map(|()| Value::UNDEFINED))
}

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

/// Rejects `__proto__` (which mutates `[[Prototype]]` in JS literals, unlike JSON) and `\u`
/// escapes or non-ASCII text that could hide `__proto__` or diverge on surrogate handling.
fn is_plain_ascii_json_candidate(rhs: &str) -> bool {
    rhs.is_ascii() && !rhs.contains("\"__proto__\"") && !rhs.contains("\\u")
}

fn parse_header(source: &str) -> Option<(DeclKind, &str, &str)> {
    let bytes = source.as_bytes();
    let pos = skip_ws_and_comments(bytes, 0)?;
    let (kind, after_kw) = match_decl_keyword(bytes, pos)?;
    let ident_start = skip_ws_and_comments(bytes, after_kw)?;
    if ident_start == after_kw {
        return None;
    }
    let ident_end = scan_ident(bytes, ident_start)?;
    let ident = &source[ident_start..ident_end];
    if is_reserved_ident(ident) {
        return None;
    }
    let eq_pos = skip_ws_and_comments(bytes, ident_end)?;
    if bytes.get(eq_pos) != Some(&b'=') {
        return None;
    }
    let rhs_start = skip_ws_and_comments(bytes, eq_pos + 1)?;
    let rhs_end = trim_trailing_semi(bytes, rhs_start)?;
    let first = *bytes.get(rhs_start)?;
    let last = *bytes.get(rhs_end.checked_sub(1)?)?;
    if !matches!((first, last), (b'{', b'}') | (b'[', b']')) {
        return None;
    }
    Some((kind, ident, &source[rhs_start..rhs_end]))
}

fn match_decl_keyword(bytes: &[u8], pos: usize) -> Option<(DeclKind, usize)> {
    let rest = bytes.get(pos..)?;
    if rest.starts_with(b"var") {
        Some((DeclKind::Var, pos + 3))
    } else if rest.starts_with(b"let") {
        Some((DeclKind::Let, pos + 3))
    } else if rest.starts_with(b"const") {
        Some((DeclKind::Const, pos + 5))
    } else {
        None
    }
}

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

fn skip_block_comment(bytes: &[u8], mut pos: usize) -> Option<usize> {
    while let Some(&byte) = bytes.get(pos) {
        if byte == b'*' && bytes.get(pos + 1) == Some(&b'/') {
            return Some(pos + 2);
        }
        pos += 1;
    }
    None
}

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

fn trim_trailing_semi(bytes: &[u8], min_start: usize) -> Option<usize> {
    let mut end = trim_trailing_ws(bytes, bytes.len(), min_start);
    if end > min_start && bytes[end - 1] == b';' {
        end = trim_trailing_ws(bytes, end - 1, min_start);
    }
    (end > min_start).then_some(end)
}

fn trim_trailing_ws(bytes: &[u8], mut end: usize, min_start: usize) -> usize {
    while end > min_start && matches!(bytes[end - 1], b' ' | b'\t' | b'\n' | b'\r') {
        end -= 1;
    }
    end
}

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
