// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::atom::AtomTable;
use crate::compiler::bytecode::{ChunkArena, ChunkFlags, PrimKind};
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{BindingKind, ScopeFrame};
use crate::heap::Heap;
use crate::parser::parse_script;

fn with_compiler<R>(f: impl FnOnce(&mut Compiler<'_>) -> R) -> R {
    let mut atoms = AtomTable::new();
    let program = parse_script("", &mut atoms, false).expect("parse");
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    let mut compiler = Compiler::new(
        &program.arena,
        &program.arena.strings,
        &mut heap,
        &mut atoms,
        &mut chunks,
        false,
    );
    f(&mut compiler)
}

fn pending(start: usize, end: usize, handler: usize, reg: u8, finally: bool) -> PendingHandler {
    PendingHandler {
        try_start: start,
        try_end: end,
        handler,
        catch_reg: reg,
        is_finally: finally,
    }
}

fn finally_cleanup(state: u8, value: u8, label: usize) -> YieldCleanup {
    YieldCleanup::Finally {
        state,
        value,
        label,
    }
}

fn bind_new(c: &mut Compiler<'_>) -> usize {
    let label = c.new_label();
    c.bind_label(label);
    label
}

fn emit_prologue(c: &mut Compiler<'_>, span: Span) {
    c.emit_load_prim(PrimKind::Undefined, 0, span);
    let _ = bind_new(c);
    let scope = c.push_scope_frame(0);
    c.ctx_mut().func_scope = scope;
    let atom = c.atoms.intern("x");
    c.bind_local(atom, BindingKind::Var, 1, 0, false, false)
        .unwrap_or_else(|_| panic!("bind"));
}

fn emit_body(c: &mut Compiler<'_>, span: Span) {
    let skip = c.new_label();
    c.emit_load_prim(PrimKind::True, 0, span);
    c.emit_jmp_label(skip, span);
    c.bind_label(skip);
    let handler = bind_new(c);
    c.ctx_mut()
        .handlers_pending
        .push(pending(skip, handler, handler, 0, false));
    c.ctx_mut().yield_cleanups.push(finally_cleanup(0, 1, skip));
    let scope = c.push_scope_frame(1);
    c.ctx_mut().func_scope = scope;
    let atom = c.atoms.intern("y");
    c.bind_local(atom, BindingKind::Let, 2, 0, true, false)
        .unwrap_or_else(|_| panic!("bind"));
    c.push_break_target(None, skip, handler);
    let _ = c
        .alloc_hidden_local(span)
        .unwrap_or_else(|_| panic!("local"));
    c.emit_abx(Opcode::Return, 0, 0, span);
}

fn finally_parts(cleanup: &YieldCleanup) -> (u8, u8, usize) {
    match *cleanup {
        YieldCleanup::Finally {
            state,
            value,
            label,
        } => (state, value, label),
        YieldCleanup::Iterator(_) => panic!("expected finally cleanup"),
    }
}

fn assert_same_scopes(left: &[ScopeFrame], right: &[ScopeFrame]) {
    assert_eq!(left.len(), right.len());
    for (left, right) in left.iter().zip(right) {
        assert_eq!(left.bindings, right.bindings);
        assert_eq!(
            (
                left.start_reg,
                left.wide_start,
                left.simple_catch,
                left.own_vars
            ),
            (
                right.start_reg,
                right.wide_start,
                right.simple_catch,
                right.own_vars
            )
        );
    }
}

fn assert_same_buf(left: &FuncBuf, right: &FuncBuf) {
    assert_eq!(left.code, right.code);
    assert_eq!(left.spans, right.spans);
    assert_eq!(left.labels, right.labels);
    assert_eq!(format!("{:?}", left.fixups), format!("{:?}", right.fixups));
    assert_eq!(
        format!("{:?}", left.handlers_pending),
        format!("{:?}", right.handlers_pending)
    );
    assert_eq!(left.yield_cleanups.len(), right.yield_cleanups.len());
    for (left, right) in left.yield_cleanups.iter().zip(&right.yield_cleanups) {
        assert_eq!(finally_parts(left), finally_parts(right));
    }
    macro_rules! same {
        ($($field:ident),* $(,)?) => { $(assert_eq!(left.$field, right.$field);)* };
    }
    same!(
        break_stack,
        break_depths,
        body_label,
        last_op,
        last_label,
        func_scope,
        locals_next,
        wide_locals_next,
        temp_live,
        max_regs,
        capture_events,
        steps_before_jump,
        base_depth,
    );
    assert_same_scopes(&left.scopes, &right.scopes);
}

fn build_buf(split: bool) -> FuncBuf {
    with_compiler(|c| {
        c.push_func(None, true, false, Atom::INVALID);
        let span = Span::new(0, 1);
        emit_prologue(c, span);
        let prologue = if split {
            Some(take_buf(c.ctx_mut()))
        } else {
            None
        };
        emit_body(c, span);
        let body = take_buf(c.ctx_mut());
        let Some(prologue) = prologue else {
            return body;
        };
        assert!(check_mergeable(&prologue, &body).is_ok());
        merge_prologue_and_body(prologue, body)
    })
}

#[test]
fn merge_identity_preserves_all_segment_state() {
    assert_same_buf(&build_buf(false), &build_buf(true));
}

fn build_inherited_buf(split: bool) -> FuncBuf {
    with_compiler(|c| {
        c.push_func(None, true, false, Atom::INVALID);
        let span = Span::new(0, 1);
        emit_prologue(c, span);
        let mut prologue = if split {
            Some(take_prologue_buf(c.ctx_mut()))
        } else {
            None
        };
        let base_depth = c.ctx().scopes.len();
        emit_body(c, span);
        let Some(mut prologue) = prologue.take() else {
            return take_buf(c.ctx_mut());
        };
        let mut body = finish_body_buf(c.ctx_mut(), base_depth);
        split_inherited_scopes(&mut prologue, &mut body);
        assert!(check_mergeable(&prologue, &body).is_ok());
        merge_prologue_and_body(prologue, body)
    })
}

#[test]
fn prologue_split_with_inherited_scopes_matches_unsplit() {
    assert_same_buf(&build_inherited_buf(false), &build_inherited_buf(true));
}

fn build_seam_buf(split: bool) -> FuncBuf {
    with_compiler(|c| {
        c.push_func(None, true, false, Atom::INVALID);
        let span = Span::new(0, 1);
        c.emit_undefined_local(1, None, span)
            .unwrap_or_else(|_| panic!("prim"));
        let mut prologue = if split {
            Some(take_prologue_buf(c.ctx_mut()))
        } else {
            None
        };
        let base_depth = c.ctx().scopes.len();
        c.emit_undefined_local(2, None, span)
            .unwrap_or_else(|_| panic!("prim"));
        let Some(mut prologue) = prologue.take() else {
            return take_buf(c.ctx_mut());
        };
        let mut body = finish_body_buf(c.ctx_mut(), base_depth);
        split_inherited_scopes(&mut prologue, &mut body);
        assert!(check_mergeable(&prologue, &body).is_ok());
        merge_prologue_and_body(prologue, body)
    })
}

#[test]
fn split_seam_fuses_consecutive_load_prim_like_unsplit() {
    assert_same_buf(&build_seam_buf(false), &build_seam_buf(true));
}

#[test]
fn merge_shifts_generator_body_label_and_fixups() {
    with_compiler(|c| {
        c.push_func(None, true, false, Atom::INVALID);
        c.ctx_mut().flags |= ChunkFlags::GENERATOR;
        let span = Span::new(0, 1);
        c.emit_load_prim(PrimKind::Undefined, 0, span);
        let _ = bind_new(c);
        let _ = bind_new(c);
        let prologue = take_buf(c.ctx_mut());
        let (prologue_code, prologue_labels) = (prologue.code.len(), prologue.labels.len());
        c.emit_load_prim(PrimKind::True, 1, span);
        let body_label = bind_new(c);
        c.emit_jmp_label(body_label, span);
        c.ctx_mut().body_label = Some(body_label);
        let body = take_buf(c.ctx_mut());
        let merged = merge_prologue_and_body(prologue, body);
        let expected = body_label + prologue_labels;
        assert_eq!(merged.body_label, Some(expected));
        assert_eq!(merged.labels[expected], Some(1 + prologue_code));
        let fixup = merged.fixups.last().expect("fixup");
        assert_eq!((fixup.label, fixup.pc), (expected, 1 + prologue_code));
    });
}

#[test]
fn merge_shifts_handlers_and_yield_cleanups() {
    with_compiler(|c| {
        c.push_func(None, true, false, Atom::INVALID);
        let _ = bind_new(c);
        let prologue = take_buf(c.ctx_mut());
        let shift = prologue.labels.len();
        let try_start = bind_new(c);
        let try_end = bind_new(c);
        let handler = bind_new(c);
        c.ctx_mut()
            .handlers_pending
            .push(pending(try_start, try_end, handler, 3, true));
        c.ctx_mut()
            .yield_cleanups
            .push(finally_cleanup(4, 5, handler));
        let body = take_buf(c.ctx_mut());
        let merged = merge_prologue_and_body(prologue, body);
        let pending = merged.handlers_pending[0];
        assert_eq!(
            (pending.try_start, pending.try_end, pending.handler),
            (try_start + shift, try_end + shift, handler + shift)
        );
        assert_eq!(pending.catch_reg, 3);
        assert_eq!(
            finally_parts(&merged.yield_cleanups[0]),
            (4, 5, handler + shift)
        );
    });
}

#[test]
fn merge_relocates_scope_depth_and_rewrites_owner() {
    with_compiler(|c| {
        c.push_func(None, true, false, Atom::INVALID);
        let span = Span::new(0, 1);
        c.emit_abc(Opcode::AddIntImm, 0, 0, 0, span);
        let base = c.push_scope_frame(0);
        c.ctx_mut().func_scope = base;
        let atom = c.atoms.intern("base");
        assert!(
            c.bind_local(atom, BindingKind::Var, 1, 0, false, false)
                .is_ok()
        );
        c.push_scope_frame(1);
        let mut prologue = take_buf(c.ctx_mut());
        prologue.base_depth = 1;
        for frame in &mut prologue.scopes {
            for b in &mut frame.bindings {
                b.owner = 7;
            }
        }
        let base = c.push_scope_frame(0);
        c.ctx_mut().func_scope = base;
        let body_scope = c.push_scope_frame(1);
        c.ctx_mut().func_scope = body_scope;
        let atom = c.atoms.intern("body");
        assert!(
            c.bind_local(atom, BindingKind::Let, 2, 0, true, false)
                .is_ok()
        );
        c.push_break_target(None, 0, usize::MAX);
        c.emit_sjx(Opcode::Jmp, 0, span);
        let mut body = take_buf(c.ctx_mut());
        body.base_depth = 1;
        for frame in &mut body.scopes[1..] {
            for b in &mut frame.bindings {
                b.owner = 99;
            }
        }
        let merged = merge_prologue_and_body(prologue, body);
        assert!(merged.steps_before_jump);
        assert_eq!(merged.scopes.len(), 3);
        assert_eq!(merged.break_depths.as_slice(), &[3]);
        assert_eq!(merged.func_scope, 2);
        assert_eq!(merged.scopes[2].bindings[0].owner, 7);
        assert_eq!(merged.break_stack[0].2, usize::MAX);
    });
}

#[test]
fn check_mergeable_rejects_live_temporaries() {
    with_compiler(|c| {
        c.push_func(None, true, false, Atom::INVALID);
        let prologue = take_buf(c.ctx_mut());
        let mut body = take_buf(c.ctx_mut());
        body.temp_live = 1;
        assert!(check_mergeable(&prologue, &body).is_err());
    });
}

#[test]
fn merge_spans_prepends_in_place_for_large_body_and_preserves_order() {
    let count = LARGE_SPAN_BYTES / size_of::<Span>();
    let prologue = vec![Span::new(1, 2), Span::new(3, 4), Span::new(5, 6)];
    let mut body = Vec::with_capacity(count + 16);
    body.extend((0..count as u32).map(|i| Span::new(10 + i, 11 + i)));
    let body_ptr = body.as_ptr();
    let merged = merge_spans(prologue.clone(), body);
    assert_eq!(merged.as_ptr(), body_ptr);
    assert_eq!(merged.len(), count + prologue.len());
    assert_eq!(&merged[..3], &prologue[..]);
    assert_eq!(merged[3], Span::new(10, 11));
    assert_eq!(
        merged[merged.len() - 1],
        Span::new(9 + count as u32, 10 + count as u32)
    );

    let mut exact = Vec::with_capacity(count);
    exact.extend((0..count as u32).map(|i| Span::new(20 + i, 21 + i)));
    let merged_exact = merge_spans(prologue.clone(), exact);
    assert_eq!(merged_exact.len(), count + prologue.len());
    assert_eq!(&merged_exact[..3], &prologue[..]);
    assert_eq!(merged_exact[3], Span::new(20, 21));

    let mut empty_pro_body = Vec::with_capacity(count + 4);
    empty_pro_body.extend((0..count as u32).map(|i| Span::new(30 + i, 31 + i)));
    let empty_ptr = empty_pro_body.as_ptr();
    let merged_empty = merge_spans(Vec::new(), empty_pro_body);
    assert_eq!(merged_empty.as_ptr(), empty_ptr);
    assert_eq!(merged_empty.len(), count);
}
