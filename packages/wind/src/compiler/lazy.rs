// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lazy function source table and on-demand compilation into verified chunks.

#![forbid(unsafe_code)]

use std::rc::Rc;

use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::ChunkArena;
use crate::compiler::emit::Compiler;
use crate::compiler::verify_chunk;
use crate::error::{ErrorKind, Span};
use crate::heap::Heap;
use crate::parser::PError as CError;
use crate::parser::ast::{ExprKind, FnId, Program, StmtKind};
use crate::parser::lazy::{self, LazyFunctionSpan};
use crate::parser::parse_script;
use crate::value::ChunkId;

/// Shared source buffer plus pre-parsed function spans addressed by `lazy_id`.
#[derive(Clone, Debug)]
pub struct LazySourceTable {
    source: Rc<str>,
    spans: Vec<LazyFunctionSpan>,
}

impl LazySourceTable {
    /// Creates an empty table over `source`.
    pub fn new(source: impl Into<Rc<str>>) -> Self {
        Self {
            source: source.into(),
            spans: Vec::new(),
        }
    }

    /// Returns the shared source text.
    #[inline]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Returns the number of lazy functions.
    pub fn len(&self) -> usize {
        self.spans.len()
    }

    /// Returns `true` when no lazy functions are stored.
    pub fn is_empty(&self) -> bool {
        self.spans.is_empty()
    }

    /// Returns the span for `lazy_id`, if present.
    #[inline]
    pub fn get(&self, lazy_id: usize) -> Option<LazyFunctionSpan> {
        self.spans.get(lazy_id).copied()
    }

    /// Stores `span` and returns its lazy id.
    pub fn push(&mut self, span: LazyFunctionSpan) -> usize {
        let id = self.spans.len();
        self.spans.push(span);
        id
    }

    /// Returns the source slice for `lazy_id`, validating its byte bounds.
    pub fn function_source(&self, lazy_id: usize) -> Result<&str, crate::error::JsError> {
        let span = self
            .get(lazy_id)
            .ok_or_else(|| invalid(format!("invalid lazy function id {lazy_id}")))?;
        let start = span.source_start as usize;
        let end = span.source_end as usize;
        let source = self.source();
        if start > end
            || end > source.len()
            || !source.is_char_boundary(start)
            || !source.is_char_boundary(end)
        {
            return Err(invalid(format!(
                "lazy function {lazy_id} span {start}..{end} is out of bounds"
            )));
        }
        Ok(&source[start..end])
    }
}

fn invalid(message: impl Into<String>) -> crate::error::JsError {
    crate::error::JsError::new(ErrorKind::InternalError, message)
}

fn skip_trivia(bytes: &[u8], mut pos: usize) -> usize {
    loop {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if bytes.get(pos) != Some(&b'/') {
            return pos;
        }
        match bytes.get(pos + 1) {
            Some(b'/') => {
                pos += 2;
                while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
                    pos += 1;
                }
            }
            Some(b'*') => {
                pos += 2;
                while pos + 1 < bytes.len() && !(bytes[pos] == b'*' && bytes[pos + 1] == b'/') {
                    pos += 1;
                }
                pos = (pos + 2).min(bytes.len());
            }
            _ => return pos,
        }
    }
}

fn wrapper_offset(source: &str, flags: u16) -> u32 {
    if flags & lazy::FLAG_ARROW != 0 {
        return 0;
    }
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    if source.starts_with("async")
        && !bytes
            .get(5)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'$')
    {
        pos = 5;
    }
    pos = skip_trivia(bytes, pos);
    if !bytes
        .get(pos..)
        .is_some_and(|rest| rest.starts_with(b"function"))
    {
        return 0;
    }
    pos = skip_trivia(bytes, pos + 8);
    if bytes.get(pos) == Some(&b'*') {
        pos = skip_trivia(bytes, pos + 1);
    }
    u32::from(bytes.get(pos) == Some(&b'('))
}

fn find_function_id(program: &Program) -> Option<FnId> {
    let arena = &program.arena;
    for &stmt_id in program.statements() {
        match &arena.stmt(stmt_id).kind {
            StmtKind::FunctionDecl { func } => return Some(*func),
            StmtKind::Expr { expr } => {
                let mut kind = &arena.expr(*expr).kind;
                while let ExprKind::Paren { inner } = kind {
                    kind = &arena.expr(*inner).kind;
                }
                if let ExprKind::Function(func) | ExprKind::Arrow(func) = kind {
                    return Some(*func);
                }
            }
            _ => {}
        }
    }
    None
}

fn shift_span(span: Span, delta: i64) -> Result<Span, CError> {
    let start = i64::from(span.start) + delta;
    let end = i64::from(span.end) + delta;
    if !(0..=i64::from(u32::MAX)).contains(&start) || !(0..=i64::from(u32::MAX)).contains(&end) {
        return Err(CError::new(
            ErrorKind::InternalError,
            "lazy span shift overflow",
        ));
    }
    Ok(Span::new(start as u32, end as u32))
}

fn shift_chunk_spans(chunks: &mut ChunkArena, first_id: usize, delta: i64) -> Result<(), CError> {
    for index in first_id..chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32 + 1)
            .ok_or_else(|| CError::new(ErrorKind::InternalError, "chunk id overflow"))?;
        let body = chunks
            .get_mut(ChunkId::new(raw))
            .and_then(|chunk| chunk.as_resident_mut())
            .ok_or_else(|| CError::new(ErrorKind::InternalError, "missing lazy chunk"))?;
        body.source_span = shift_span(body.source_span, delta)?;
        for span in &mut body.spans {
            *span = shift_span(*span, delta)?;
        }
    }
    Ok(())
}

/// Compiles one lazy function source into a verified `ChunkId` on demand.
pub fn compile_lazy_function(
    table: &LazySourceTable,
    lazy_id: usize,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
) -> Result<ChunkId, crate::error::JsError> {
    compile_lazy_inner(table, lazy_id, heap, atoms, chunks).map_err(CError::into_inner)
}

fn compile_lazy_inner(
    table: &LazySourceTable,
    lazy_id: usize,
    heap: &mut Heap,
    atoms: &mut AtomTable,
    chunks: &mut ChunkArena,
) -> Result<ChunkId, CError> {
    let _nesting = crate::nesting::start();
    let span = table.get(lazy_id).ok_or_else(|| {
        CError::new(
            ErrorKind::InternalError,
            format!("invalid lazy function id {lazy_id}"),
        )
    })?;
    let source = table.function_source(lazy_id)?;
    let strict = span.flags & lazy::FLAG_STRICT != 0;
    let offset = wrapper_offset(source, span.flags);
    let wrapped;
    let parsed = if offset == 0 {
        parse_script(source, atoms, strict)?
    } else {
        wrapped = format!("({source})");
        parse_script(&wrapped, atoms, strict)?
    };
    let fn_id = find_function_id(&parsed).ok_or_else(|| {
        CError::new(
            ErrorKind::InternalError,
            "lazy source did not contain a function",
        )
    })?;
    let first_id = chunks.len();
    let (arena, strings) = (&parsed.arena, &parsed.arena.strings);
    let chunk_id =
        super::spill::compile_or_spill(heap, atoms, chunks, |heap, atoms, chunks, spill| {
            let mut compiler = Compiler::new(arena, strings, heap, atoms, chunks, spill);
            compiler.push_func(None, false, false, Atom::INVALID);
            compiler.compile_function_chunk(fn_id, 0, 0)
        })?;
    let delta = i64::from(span.source_start) - i64::from(offset);
    shift_chunk_spans(chunks, first_id, delta)?;
    let body = chunks
        .get(chunk_id)
        .and_then(|chunk| chunk.as_resident())
        .ok_or_else(|| CError::new(ErrorKind::InternalError, "lazy chunk not resident"))?;
    verify_chunk(body)?;
    Ok(chunk_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::bytecode::*;
    use crate::compiler::compile_script;
    use crate::parser::lazy::preparse_function_body;
    use crate::parser::lazy::{FLAG_ARROW, FLAG_ASYNC, FLAG_EXPR_BODY, FLAG_GENERATOR};

    fn compile_eager(source: &str) -> (ChunkArena, AtomTable, Heap, ChunkId) {
        let mut atoms = AtomTable::new();
        let program = parse_script(source, &mut atoms, false).expect("eager parse");
        let mut heap = Heap::new();
        let mut chunks = ChunkArena::new();
        let root = compile_script(&program, &mut heap, &mut atoms, &mut chunks, false)
            .expect("eager compile");
        (chunks, atoms, heap, root)
    }

    fn body_of(chunks: &ChunkArena, id: ChunkId) -> &ChunkBody {
        chunks
            .get(id)
            .and_then(|chunk| chunk.as_resident())
            .expect("resident chunk")
    }

    fn atom_name(atoms: &AtomTable, atom: Atom) -> String {
        if atom.is_invalid() {
            return "<invalid>".to_owned();
        }
        atoms.resolve(atom).unwrap_or("<symbol>").to_owned()
    }

    fn named_chunk<'a>(chunks: &'a ChunkArena, atoms: &AtomTable, name: &str) -> &'a ChunkBody {
        for index in 1..=chunks.len() {
            let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
            let body = body_of(chunks, ChunkId::new(raw));
            if atom_name(atoms, body.name) == name {
                return body;
            }
        }
        panic!("missing chunk named {name}");
    }

    fn canon_consts(body: &ChunkBody, heap: &Heap) -> Vec<String> {
        body.consts
            .iter()
            .map(|value| {
                if let Some(id) = value.as_string() {
                    format!("str:{}", heap.strings.to_rust_string_lossy(id))
                } else {
                    format!("bits:{:016x}", value.to_bits())
                }
            })
            .collect()
    }

    fn canon_atoms(atoms: &AtomTable, list: &[Atom]) -> Vec<String> {
        list.iter().map(|&atom| atom_name(atoms, atom)).collect()
    }

    struct Parity<'a> {
        chunks: &'a ChunkArena,
        atoms: &'a AtomTable,
        heap: &'a Heap,
    }

    fn assert_body_parity(
        left: &ChunkBody,
        left_side: &Parity<'_>,
        right: &ChunkBody,
        right_side: &Parity<'_>,
        path: &str,
    ) {
        assert_eq!(
            atom_name(left_side.atoms, left.name),
            atom_name(right_side.atoms, right.name),
            "{path}: name"
        );
        assert_eq!(left.flags, right.flags, "{path}: flags");
        assert_eq!(left.param_count, right.param_count, "{path}: params");
        assert_eq!(left.max_regs, right.max_regs, "{path}: max_regs");
        assert_eq!(left.code, right.code, "{path}: code");
        assert_eq!(
            canon_consts(left, left_side.heap),
            canon_consts(right, right_side.heap),
            "{path}: consts"
        );
        assert_eq!(
            canon_atoms(left_side.atoms, &left.atoms),
            canon_atoms(right_side.atoms, &right.atoms),
            "{path}: atoms"
        );
        assert_eq!(left.ics.len(), right.ics.len(), "{path}: ics len");
        for (index, (a, b)) in left.ics.iter().zip(right.ics.iter()).enumerate() {
            assert_eq!(
                atom_name(left_side.atoms, a.atom),
                atom_name(right_side.atoms, b.atom),
                "{path}: ic {index} atom"
            );
            assert_eq!(
                (a.shape, a.slot_or_pic, a.aux),
                (b.shape, b.slot_or_pic, b.aux),
                "{path}: ic {index}"
            );
        }
        assert_eq!(left.pics.len(), right.pics.len(), "{path}: pics len");
        assert_eq!(left.upvalues, right.upvalues, "{path}: upvalues");
        assert_eq!(left.handlers, right.handlers, "{path}: handlers");
        assert_eq!(left.spans, right.spans, "{path}: spans");
        assert_eq!(left.source_span, right.source_span, "{path}: source_span");
        assert_eq!(
            left.expected_slots, right.expected_slots,
            "{path}: expected_slots"
        );
        assert_eq!(
            left.ctor_samples, right.ctor_samples,
            "{path}: ctor_samples"
        );
        assert_eq!(
            left.child_chunks.len(),
            right.child_chunks.len(),
            "{path}: child count"
        );
        for index in 0..left.child_chunks.len() {
            let left_child = body_of(left_side.chunks, left.child_chunks[index]);
            let right_child = body_of(right_side.chunks, right.child_chunks[index]);
            assert_body_parity(
                left_child,
                left_side,
                right_child,
                right_side,
                &format!("{path}/child{index}"),
            );
        }
    }

    fn build_table(bundle: &str, ranges: &[(u32, u32)]) -> LazySourceTable {
        let mut table = LazySourceTable::new(bundle.to_owned());
        for &(start, end) in ranges {
            let mut span = preparse_function_body(&bundle[start as usize..end as usize], false)
                .expect("preparse");
            span.source_start = start;
            span.source_end = end;
            table.push(span);
        }
        table
    }

    fn append_function(bundle: &mut String, ranges: &mut Vec<(u32, u32)>, source: &str) {
        let start = bundle.len() as u32;
        bundle.push_str(source);
        let end = bundle.len() as u32;
        ranges.push((start, end));
        bundle.push('\n');
    }

    #[test]
    fn lazy_skip_and_on_first_call_compile_match_eager() {
        let functions = [
            "function alpha(a, b) { let total = 0; for (let i = 0; i < b; i++) { if ((i & 1) === 0) { total = total + a * i; } else { total = total - 1; } } const box = { value: total, label: \"ok\" }; return box.value + (box.label.length > 0 ? 1 : 0); }",
            "function beta(x) { if (x > 10) { return x - 1; } return x + 1; }",
            "(o) => o.value + 1",
            "function delta() { return [1, 2, 3].map((x) => x * 2).join(\",\"); }",
        ];
        let mut bundle = String::new();
        let mut ranges = Vec::new();
        for function in functions {
            append_function(&mut bundle, &mut ranges, function);
        }
        let (eager_chunks, eager_atoms, eager_heap, _) = compile_eager(&bundle);
        let eager_alpha = named_chunk(&eager_chunks, &eager_atoms, "alpha");
        let table = build_table(&bundle, &ranges);
        assert_eq!(table.len(), 4);
        let mut lazy_atoms = AtomTable::new();
        let mut lazy_heap = Heap::new();
        let mut lazy_chunks = ChunkArena::new();
        let alpha_id =
            compile_lazy_function(&table, 0, &mut lazy_heap, &mut lazy_atoms, &mut lazy_chunks)
                .expect("lazy compile alpha");
        assert_eq!(lazy_chunks.len(), 1, "only the called function compiles");
        let lazy_alpha = body_of(&lazy_chunks, alpha_id);
        let eager_side = Parity {
            chunks: &eager_chunks,
            atoms: &eager_atoms,
            heap: &eager_heap,
        };
        let lazy_side = Parity {
            chunks: &lazy_chunks,
            atoms: &lazy_atoms,
            heap: &lazy_heap,
        };
        assert_body_parity(eager_alpha, &eager_side, lazy_alpha, &lazy_side, "alpha");
        let second_id =
            compile_lazy_function(&table, 0, &mut lazy_heap, &mut lazy_atoms, &mut lazy_chunks)
                .expect("lazy compile alpha again");
        let second = body_of(&lazy_chunks, second_id);
        let lazy_side = Parity {
            chunks: &lazy_chunks,
            atoms: &lazy_atoms,
            heap: &lazy_heap,
        };
        assert_body_parity(eager_alpha, &eager_side, second, &lazy_side, "alpha2");
        assert_eq!(crate::eval_fresh("let x = 2; x + 3").expect("control"), "5");
    }

    #[test]
    fn preparse_early_syntax_errors_reject_uncalled_functions() {
        let bad_cases: [(&str, &str, bool); 11] = [
            (
                "unclosed_brace",
                "function bad() { if (true) { return 1; }",
                false,
            ),
            ("mismatched", "function bad() { return (1]; }", false),
            ("invalid_token", "function bad() { return @; }", false),
            (
                "unterminated_string",
                "function bad() { return \"abc; }",
                false,
            ),
            (
                "strict_reserved_binding",
                "function bad() { \"use strict\"; var package = 1; }",
                false,
            ),
            (
                "strict_eval_binding",
                "function bad(eval) { return eval; }",
                true,
            ),
            (
                "strict_with",
                "function bad(o) { \"use strict\"; with (o) {} }",
                false,
            ),
            (
                "strict_octal",
                "function bad() { \"use strict\"; return 010; }",
                false,
            ),
            (
                "nested_unclosed",
                "function bad() { function inner() { return (1; } }",
                false,
            ),
            (
                "strict_reserved_expression",
                "function bad() { \"use strict\"; return package; }",
                false,
            ),
            (
                "unclosed_template",
                "function bad() { return `x${1; }",
                false,
            ),
        ];
        for (name, source, strict) in bad_cases {
            let error = preparse_function_body(source, strict).expect_err(name);
            assert_eq!(error.kind, ErrorKind::SyntaxError, "{name}: {error:?}");
        }
        let good_sources: Vec<(&str, &str, bool)> = vec![
            (
                "strict_valid",
                "function good(a, b) { \"use strict\"; return a + b; }",
                false,
            ),
            (
                "sloppy_package",
                "function sloppy() { var package = 1; return package; }",
                false,
            ),
            (
                "strict_property_names",
                "function ok(o) { \"use strict\"; return o.static + { static: 1 }.static; }",
                false,
            ),
            (
                "strict_generator_yield",
                "function* g() { \"use strict\"; yield 1; }",
                false,
            ),
            (
                "regex_template_division",
                "function f(s) { return /}/.test(`${s + 1}`) && (1) / 1 > 0; }",
                false,
            ),
            ("arrow_expression", "(a, b) => a + b", false),
        ];
        for (name, source, strict) in good_sources {
            preparse_function_body(source, strict).unwrap_or_else(|error| {
                panic!("expected {name} to preparse, got {error:?}");
            });
        }

        let mut chunks = ChunkArena::new();
        let mut atoms = AtomTable::new();
        let mut heap = Heap::new();
        let mut table = LazySourceTable::new(
            "function ok() { return 1; }\nfunction bad() { return (1; }\n".to_owned(),
        );
        let good = preparse_function_body("function ok() { return 1; }", false).expect("good");
        table.push(good);
        let bad = preparse_function_body("function bad() { return (1; }", false);
        assert!(bad.is_err(), "uncalled bad function must fail parse time");
        assert_eq!(
            chunks.len(),
            0,
            "no lazy compilation occurs when preparse rejects"
        );
        let _ = compile_lazy_function(&table, 0, &mut heap, &mut atoms, &mut chunks);
        assert_eq!(chunks.len(), 1);
    }

    #[test]
    fn lazy_compiles_arrow_and_anonymous_function_sources() {
        for source in ["(a, b) => a + b", "function (z) { return z + 1; }"] {
            let bundle = format!("let x = {source};\n");
            let start = bundle.find(source).expect("source offset") as u32;
            let (eager_chunks, eager_atoms, eager_heap, _) = compile_eager(&bundle);
            let eager_body = (1..=eager_chunks.len())
                .map(|i| ChunkId::new(core::num::NonZeroU32::new(i as u32).expect("id")))
                .map(|id| body_of(&eager_chunks, id))
                .find(|body| body.source_span.start == start)
                .expect("eager expression chunk");
            let mut span = preparse_function_body(source, false).expect("preparse");
            span.source_start = start;
            span.source_end = start + source.len() as u32;
            let mut table = LazySourceTable::new(bundle.clone());
            table.push(span);
            let mut atoms = AtomTable::new();
            let mut heap = Heap::new();
            let mut chunks = ChunkArena::new();
            let id = compile_lazy_function(&table, 0, &mut heap, &mut atoms, &mut chunks)
                .expect("lazy compile");
            let eager_side = Parity {
                chunks: &eager_chunks,
                atoms: &eager_atoms,
                heap: &eager_heap,
            };
            let lazy_side = Parity {
                chunks: &chunks,
                atoms: &atoms,
                heap: &heap,
            };
            assert_body_parity(
                eager_body,
                &eager_side,
                body_of(&chunks, id),
                &lazy_side,
                source,
            );
        }
    }

    #[test]
    fn preparse_reports_params_flags_arguments_and_captures() {
        let default_params =
            preparse_function_body("function f(a, b = 1, ...rest) { return a; }", false)
                .expect("params");
        assert_eq!(default_params.param_count, 3);
        assert_eq!(
            default_params.flags & (FLAG_ARROW | FLAG_ASYNC | FLAG_GENERATOR | FLAG_EXPR_BODY),
            0
        );
        assert!(!default_params.references_arguments);
        assert!(!default_params.may_capture_outer);
        let generator =
            preparse_function_body("async function* g(x) { return arguments.length; }", false)
                .expect("generator");
        assert_eq!(generator.param_count, 1);
        assert_ne!(generator.flags & FLAG_ASYNC, 0);
        assert_ne!(generator.flags & FLAG_GENERATOR, 0);
        assert!(generator.references_arguments);
        let arrow = preparse_function_body("(a, b) => a + b", false).expect("arrow");
        assert_eq!(arrow.param_count, 2);
        assert_ne!(arrow.flags & FLAG_ARROW, 0);
        assert_ne!(arrow.flags & FLAG_EXPR_BODY, 0);
        let capture =
            preparse_function_body("function h() { return outerVar; }", false).expect("capture");
        assert!(capture.may_capture_outer);
        let nested_outer = preparse_function_body(
            "function outer(base) { let count = base; function add(n) { count = count + n; return count; } return add; }",
            false,
        )
        .expect("nested outer");
        assert!(!nested_outer.references_arguments);
        assert!(!nested_outer.may_capture_outer);
        let nested_inner = preparse_function_body(
            "function add(n) { count = count + n; return count; }",
            false,
        )
        .expect("nested inner");
        assert!(nested_inner.may_capture_outer);
        let strict_directive =
            preparse_function_body("function strictFn() { \"use strict\"; return 1; }", false)
                .expect("strict");
        assert_ne!(strict_directive.flags & lazy::FLAG_STRICT, 0);
    }

    #[test]
    fn nested_lazy_functions_keep_outer_upvalue_captures() {
        let source = "function outer(base) { let count = base; function add(n) { count = count + n; return count; } const bump = (step) => add(step); return bump; }";
        let (eager_chunks, eager_atoms, eager_heap, _) = compile_eager(source);
        let eager_outer = named_chunk(&eager_chunks, &eager_atoms, "outer");
        assert!(
            eager_outer.child_chunks.len() >= 2,
            "nested functions compiled"
        );
        let mut table = LazySourceTable::new(source.to_owned());
        let span = preparse_function_body(source, false).expect("preparse outer");
        assert_eq!(
            (span.source_start, span.source_end),
            (0, source.len() as u32)
        );
        table.push(span);
        let mut atoms = AtomTable::new();
        let mut heap = Heap::new();
        let mut chunks = ChunkArena::new();
        let id = compile_lazy_function(&table, 0, &mut heap, &mut atoms, &mut chunks)
            .expect("lazy outer");
        let lazy_outer = body_of(&chunks, id);
        let eager_side = Parity {
            chunks: &eager_chunks,
            atoms: &eager_atoms,
            heap: &eager_heap,
        };
        let lazy_side = Parity {
            chunks: &chunks,
            atoms: &atoms,
            heap: &heap,
        };
        assert_body_parity(eager_outer, &eager_side, lazy_outer, &lazy_side, "outer");
        assert!(lazy_outer.child_chunks.len() >= 2);
        assert_eq!(
            crate::eval_fresh(&format!("{source} outer(10)(5)")).expect("nested execution"),
            "15"
        );
    }

    #[test]
    fn lazy_vs_eager_benchmark_500kb_bundle() {
        const FUNCTION_COUNT: usize = 1000;
        const CALLED_COUNT: usize = 100;
        let mut bundle = String::with_capacity(520_000);
        let mut ranges = Vec::with_capacity(FUNCTION_COUNT);
        for index in 0..FUNCTION_COUNT {
            let source = format!(
                "function f{index:04}(a, b) {{ let s = a * 3 + b + {index}; let t = b - 1; let u = a + b + 7; for (let i = 0; i < 4; i++) {{ s = s + (i * 2) + 1; t = t ^ (i + 1); u = u + (s > 50 ? 1 : 2); if (s > 50) {{ s = s - 2; }} else {{ s = s + 2; }} if (t < 0) {{ t = t + 3; }} else {{ t = t - 4; }} t = t + (s % 5); }} u = u - (t % 3); s = s + (a > 2 ? 3 : 4); const p = {{ x: s, y: t, z: s + t, w: u + (a * b), q: s - t }}; const r = {{ m: s * 2, n: t + 1 }}; return p.x + p.y + p.z + p.w + p.q + r.m + r.n + (a > b ? s : t) + (u > 10 ? u : -u); }}"
            );
            let start = bundle.len() as u32;
            bundle.push_str(&source);
            let end = bundle.len() as u32;
            ranges.push((start, end));
            bundle.push('\n');
        }
        assert!(bundle.len() >= 500_000, "bundle is {} bytes", bundle.len());
        assert_eq!(ranges.len(), FUNCTION_COUNT);
        let mut eager_times = Vec::new();
        let mut lazy_times = Vec::new();
        for _ in 0..3 {
            let start = std::time::Instant::now();
            let (eager_chunks, _eager_atoms, _eager_heap, _root) = compile_eager(&bundle);
            eager_times.push(start.elapsed());
            assert!(eager_chunks.len() >= FUNCTION_COUNT);

            let start = std::time::Instant::now();
            let table = build_table(&bundle, &ranges);
            let mut atoms = AtomTable::new();
            let mut heap = Heap::new();
            let mut chunks = ChunkArena::new();
            for lazy_id in (0..FUNCTION_COUNT).step_by(FUNCTION_COUNT / CALLED_COUNT) {
                let id = compile_lazy_function(&table, lazy_id, &mut heap, &mut atoms, &mut chunks)
                    .expect("lazy compile");
                let body = body_of(&chunks, id);
                verify_chunk(body).expect("verify lazy chunk");
            }
            lazy_times.push(start.elapsed());
        }
        eager_times.sort();
        lazy_times.sort();
        let eager_ms = eager_times[1].as_secs_f64() * 1000.0;
        let lazy_ms = lazy_times[1].as_secs_f64() * 1000.0;
        let speedup = eager_times[1].as_secs_f64() / lazy_times[1].as_secs_f64();
        println!(
            "wind lazy benchmark: bundle={} bytes functions={} called={} eager={eager_ms:.2}ms lazy={lazy_ms:.2}ms speedup={speedup:.2}x",
            bundle.len(),
            FUNCTION_COUNT,
            CALLED_COUNT,
        );
        assert!(
            lazy_times[1] < eager_times[1],
            "lazy parse+compile must beat eager"
        );
    }
}
