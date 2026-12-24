// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Destination-driven register emitter, jump patching, and bytecode verifier.
//! Encoding: `GetPropIc` `r[a]=r[b].prop(ic[c])`, `SetPropIc` `r[a].prop(ic[c])=r[b]`;
//! `CallMethodIc` window `[dst, receiver, args..]` at `a` (`b=argc`, `c=ic`); `Ext` is two
//! words (`encode_abx(Ext, op, arg0)` + payload); jumps are relative to the next instruction.

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::buffers::BufferPool;
use crate::compiler::bytecode::*;
use crate::compiler::const_fold::{eval_const_binary, eval_const_unary};
use crate::compiler::scope::{Binding, BindingKind, ScopeFrame, UpvalueCache};
use crate::compiler::verify::verify_chunk_inner;
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::heap::Heap;

pub use crate::compiler::verify::verify_chunk;
use crate::parser::ast::{
    AstArena, ExprId, ExprKind, PatKind, PropKey, Range, StmtKind, StringPool, VarKind,
};
use crate::value::{ChunkId, Value};

mod scope_ops;
mod shared;
mod tables;

const MAX_FOLD_DEPTH: u32 = 512;

/// Registers that an instruction can name. The last index stays free, because some operands use
/// it to say that there is no register.
pub(crate) const MAX_LOCAL_REG: u16 = 255;

/// Locals with a register that every instruction can name. An expression that needs more than the
/// remaining ones for temporaries has the source compiled again with the smaller limit.
pub(crate) const MAX_FAST_LOCAL: u16 = if crate::tuning::MANY_LOCALS {
    160
} else {
    SMALL_FAST_LOCAL
};
const SMALL_FAST_LOCAL: u16 = 64;

/// One pending exception table entry resolved from labels at finalization.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingHandler {
    pub try_start: usize,
    pub try_end: usize,
    pub handler: usize,
    pub catch_reg: u8,
    pub is_finally: bool,
}

/// Jump fixup kinds patched after code layout stabilizes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum FixupKind {
    Fused {
        op: Opcode,
        a: u8,
        b: u8,
    },
    Rel16 {
        op: Opcode,
        a: u8,
    },
    Rel24,
    ExtRel24,
    /// A jump in the table of a `Switch`, which does not count the rounds of a loop. So it must not
    /// take the place of one that goes back.
    Case,
}

/// One label-relative jump site.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fixup {
    pub pc: usize,
    pub label: usize,
    pub kind: FixupKind,
}

/// Kept rest parameter whose elements stay in frame registers until materialized.
/// When `length_only` is set, `obj_reg` directly holds the integer rest length.
#[derive(Clone, Copy, Debug)]
pub(crate) struct VirtualRest {
    pub atom: Atom,
    pub leading: u8,
    pub obj_reg: u8,
    pub length_only: bool,
}

/// Per-function emission state on the compiler stack.
pub(crate) struct FuncCtx {
    pub parent: Option<usize>,
    pub strict: bool,
    pub code: Vec<u32>,
    pub spans: Vec<Span>,
    pub consts: Vec<Value>,
    pub const_map: FxHashMap<u64, u32>,
    pub chunk_atoms: Vec<Atom>,
    pub atom_map: FxHashMap<Atom, u16>,
    /// Constants with the text of names that found no place in `chunk_atoms`.
    pub name_consts: FxHashMap<Atom, u32>,
    pub ics: Vec<InlineCache>,
    pub upvalues: Vec<UpvalueDesc>,
    pub upvalue_cache: UpvalueCache,
    pub dynamic_scopes: SmallVec<[crate::compiler::dynamic_scope::DynamicScope; 1]>,
    pub handlers_pending: Vec<PendingHandler>,
    pub(super) yield_cleanups: Vec<super::stmt::YieldCleanup>,
    pub child_chunks: Vec<ChunkId>,
    pub labels: SmallVec<[Option<usize>; 8]>,
    pub last_op: Option<usize>,
    pub last_label: Option<usize>,
    pub fixups: SmallVec<[Fixup; 8]>,
    pub locals_next: u16,
    pub wide_locals_next: u16,
    pub temp_live: u16,
    pub max_regs: u16,
    pub scopes: SmallVec<[ScopeFrame; 1]>,
    pub func_scope: usize,
    pub locals: crate::compiler::local_facts::LocalFacts,
    pub name: Atom,
    pub flags: u16,
    pub param_count: u16,
    /// How many arguments stay in their registers because no `arguments` object exists before a
    /// call needs it, or 0 when the function starts by making one.
    pub kept_arguments: u8,
    pub arguments_length_reg: Option<u8>,
    pub virtual_rest: Option<VirtualRest>,
    pub eval: crate::compiler::dynamic_scope::EvalState,
    /// The statements of a function. Looking for them among all functions of a large bundle,
    /// once for each function with a constant, would take longer than compiling it.
    pub body: Range,
    pub source_span: Span,
    pub text_span: Span,
    /// The label of `ChunkBody::body_start`.
    pub body_label: Option<usize>,
    pub expected_slots: u8,
    pub ctor_samples: u8,
    /// `(label atom, break label, continue label)` for enclosing breakable statements.
    pub break_stack: SmallVec<[(Option<Atom>, usize, usize); 4]>,
    /// `scopes.len()` at each entry of `break_stack`.
    pub break_depths: SmallVec<[usize; 4]>,
    /// Incremented each time a binding of this function is captured by a child chunk.
    pub capture_events: u32,
    /// Leading immutable primitive constants keyed by local register.
    pub const_regs: FxHashMap<u8, Value>,
    pub const_scan_done: bool,
    /// Compiles a class field initializer or static block, or an arrow inside one.
    pub class_init: bool,
    /// Compiles a derived constructor, or an arrow or direct eval inside one.
    pub super_call: bool,
    /// True when reading `this` must check that a derived constructor called `super()`.
    pub checks_uninitialized_this: bool,
    /// Compile-time proof that the current frame's `this` is already initialized.
    pub this_initialized: bool,
    /// Set for a derived constructor whose first statement is a direct `super()` call.
    pub prove_this_initialized: bool,
    /// Set when a counter is changed right before a jump. Few functions have such a loop, and
    /// the others need no search for instructions to fuse.
    pub steps_before_jump: bool,
}

const SMALL_MAP_LIMIT: usize = 8;

/// Generated data can have more property names than an instruction can address. They leave the
/// end of the table to global variables, because only a property can be named by a register.
const PROPERTY_ATOM_LIMIT: usize = 0xC000;

impl FuncCtx {
    pub(crate) fn new(parent: Option<usize>, strict: bool, is_arrow: bool, name: Atom) -> Self {
        let _ = is_arrow;
        Self {
            parent,
            strict,
            code: Vec::new(),
            spans: Vec::new(),
            consts: Vec::new(),
            const_map: FxHashMap::default(),
            chunk_atoms: Vec::new(),
            atom_map: FxHashMap::default(),
            name_consts: FxHashMap::default(),
            ics: Vec::new(),
            upvalues: Vec::new(),
            upvalue_cache: UpvalueCache::default(),
            dynamic_scopes: SmallVec::new(),
            handlers_pending: Vec::new(),
            yield_cleanups: Vec::new(),
            child_chunks: Vec::new(),
            labels: SmallVec::new(),
            last_op: None,
            last_label: None,
            fixups: SmallVec::new(),
            locals_next: 1,
            wide_locals_next: WIDE_SLOT_BASE,
            temp_live: 0,
            max_regs: 1,
            scopes: SmallVec::new(),
            func_scope: 0,
            locals: Default::default(),
            name,
            flags: 0,
            param_count: 0,
            kept_arguments: 0,
            arguments_length_reg: None,
            virtual_rest: None,
            eval: Default::default(),
            body: Range::EMPTY,
            source_span: Span::default(),
            text_span: Span::default(),
            body_label: None,
            expected_slots: 0,
            ctor_samples: 0,
            break_stack: SmallVec::new(),
            break_depths: SmallVec::new(),
            capture_events: 0,
            const_regs: FxHashMap::default(),
            const_scan_done: false,
            class_init: false,
            super_call: false,
            checks_uninitialized_this: false,
            this_initialized: false,
            prove_this_initialized: false,
            steps_before_jump: false,
        }
    }

    /// Inserts a word in front of the instruction at `at`. Jumps to that instruction then run what
    /// was inserted, too, such as those from the end of a loop body to its update.
    pub(crate) fn insert_word(&mut self, at: usize, word: u32, span: Span) {
        self.last_op = None;
        self.code.insert(at, word);
        self.spans.insert(at, span);
        for pos in self.labels.iter_mut().flatten() {
            if *pos > at {
                *pos += 1;
            }
        }
        for fixup in &mut self.fixups {
            if fixup.pc >= at {
                fixup.pc += 1;
            }
        }
    }
}

/// Whole-program compiler state shared across nested function chunks.
pub(crate) struct Compiler<'a> {
    pub arena: &'a AstArena,
    pub strings: &'a StringPool,
    pub heap: &'a mut Heap,
    pub atoms: &'a mut crate::atom::AtomTable,
    pub chunks: &'a mut ChunkArena,
    pub funcs: Vec<FuncCtx>,
    pub cur: usize,
    pub next_binding_id: u32,
    pub atom_this: Atom,
    pub atom_arguments: Atom,
    pub atom_new_target: Atom,
    pub atom_eval: Atom,
    pub atom_push: Atom,
    pub const_atoms: FxHashSet<Atom>,
    scratch_jump: Vec<bool>,
    pub(crate) buffers: BufferPool,
    spare_tables: Vec<tables::Tables>,
    pub(crate) pending_instance_fields: Vec<(PropKey, ExprId)>,
    pub(crate) private_scopes: Vec<Vec<(Atom, Atom)>>,
    /// Set when this source needs more registers than exist. See `spill.rs`.
    pub(crate) spill: bool,
    pub(crate) lazy_store: Option<Box<crate::compiler::lazy_store::LazyStore>>,
    pub(crate) lazy_script: u32,
    pub(crate) lazy_origin: i64,
    pub(crate) lazy_policy: crate::compiler::lazy_store::LazyPolicy,
    pub(crate) proposals: bool,
    pub(crate) lazy_plan: Option<Box<(usize, crate::compiler::lazy_store::LazyPlan)>>,
    pub(crate) pending_lazy_plan: Option<Box<crate::compiler::lazy_store::LazyPlan>>,
}

impl<'a> Compiler<'a> {
    pub(crate) fn new(
        arena: &'a AstArena,
        strings: &'a StringPool,
        heap: &'a mut Heap,
        atoms: &'a mut crate::atom::AtomTable,
        chunks: &'a mut ChunkArena,
        spill: bool,
    ) -> Self {
        let atom_this = atoms.intern("this");
        let atom_arguments = atoms.intern("arguments");
        // The dot keeps the hidden binding apart from every identifier.
        let atom_new_target = atoms.intern("new.target");
        let atom_eval = atoms.intern("eval");
        let atom_push = atoms.intern("push");
        Self {
            arena,
            strings,
            heap,
            atoms,
            chunks,
            funcs: Vec::new(),
            cur: 0,
            next_binding_id: 1,
            atom_this,
            atom_arguments,
            atom_new_target,
            atom_eval,
            atom_push,
            const_atoms: FxHashSet::default(),
            scratch_jump: Vec::new(),
            buffers: BufferPool::default(),
            spare_tables: Vec::new(),
            pending_instance_fields: Vec::new(),
            private_scopes: Vec::new(),
            spill,
            lazy_store: None,
            lazy_script: 0,
            lazy_origin: 0,
            lazy_policy: crate::compiler::lazy_store::LazyPolicy::default(),
            proposals: false,
            lazy_plan: None,
            pending_lazy_plan: None,
        }
    }

    #[inline]
    pub(crate) fn ctx(&self) -> &FuncCtx {
        &self.funcs[self.cur]
    }

    #[inline]
    pub(crate) fn ctx_mut(&mut self) -> &mut FuncCtx {
        &mut self.funcs[self.cur]
    }

    /// Stays out of line, because the new state would take stack in every nested class.
    #[inline(never)]
    pub(crate) fn push_func(
        &mut self,
        parent: Option<usize>,
        strict: bool,
        arrow: bool,
        name: Atom,
    ) {
        let index = self.funcs.len();
        let mut ctx = FuncCtx::new(parent, strict, arrow, name);
        self.buffers.lend(&mut ctx);
        if let Some(tables) = self.spare_tables.pop() {
            tables.lend(&mut ctx);
        }
        if let Some(outer) = parent.filter(|_| arrow).map(|parent| &self.funcs[parent]) {
            ctx.class_init = outer.class_init;
            ctx.super_call = outer.super_call;
        }
        self.funcs.push(ctx);
        self.cur = index;
    }

    pub(crate) fn alloc_binding_id(&mut self) -> u32 {
        let id = self.next_binding_id;
        self.next_binding_id = self.next_binding_id.wrapping_add(1).max(1);
        id
    }

    /// Emits one instruction word and records its span.
    #[inline]
    pub(crate) fn emit(&mut self, word: u32, span: Span) {
        let f = &mut self.funcs[self.cur];
        f.code.push(word);
        f.spans.push(span);
    }

    /// Emits an instruction header; raw `emit` is only for payload words.
    #[inline]
    pub(crate) fn emit_op(&mut self, word: u32, span: Span) {
        let f = &mut self.funcs[self.cur];
        f.last_op = Some(f.code.len());
        f.code.push(word);
        f.spans.push(span);
    }

    #[inline]
    pub(crate) fn emit_abc(&mut self, op: Opcode, a: u8, b: u8, c: u8, span: Span) {
        self.emit_op(encode_abc(op, a, b, c), span);
    }

    #[inline]
    pub(crate) fn emit_abx(&mut self, op: Opcode, a: u8, bx: u16, span: Span) {
        self.emit_op(encode_abx(op, a, bx), span);
    }

    #[inline]
    pub(crate) fn emit_abci(&mut self, op: Opcode, a: u8, b: u8, imm: i8, span: Span) {
        self.emit_op(encode_abci(op, a, b, imm), span);
    }

    #[inline]
    pub(crate) fn emit_sjx(&mut self, op: Opcode, delta: i32, span: Span) {
        self.emit_op(encode_sjx(op, delta), span);
    }

    /// Emits a two-word `Ext` instruction: header and payload.
    #[inline]
    pub(crate) fn emit_ext(&mut self, op: ExtOp, arg0: u16, payload: u32, span: Span) {
        let header = encode_abx(Opcode::Ext, op as u8, arg0);
        self.emit_op(header, span);
        self.emit(payload, span);
    }

    /// Emits an `await` of the temporary `src`, which it may overwrite. The number of registers
    /// in use tells a function what to keep while it waits, and zero stands for all of them.
    pub(crate) fn emit_await_op(&mut self, dst: u8, src: u8, span: Span) {
        let ctx = self.ctx();
        // A hidden local that was taken while temporaries were live makes the sum reach too
        // far, but no register above the highest one so far can have a value.
        let count = (ctx.locals_next + ctx.temp_live).min(ctx.max_regs);
        let has_wide = ctx.wide_locals_next > WIDE_SLOT_BASE;
        let in_use = u8::try_from(count).ok().filter(|_| !has_wide);
        let payload = u32::from(src) | (u32::from(in_use.unwrap_or(0)) << 8);
        self.emit_ext(ExtOp::Await, u16::from(dst), payload, span);
    }

    pub(crate) fn add_fixup(&mut self, pc: usize, label: usize, kind: FixupKind) {
        self.ctx_mut().fixups.push(Fixup { pc, label, kind });
    }

    /// Emits an unconditional 24-bit relative jump to `label`.
    pub(crate) fn emit_jmp_label(&mut self, label: usize, span: Span) {
        let f = self.ctx_mut();
        let pc = f.code.len();
        let previous = f.code.last().map(|&word| decode_op(word));
        let is_step = matches!(previous, Some(Opcode::AddIntImm | Opcode::UpdateNumeric));
        f.steps_before_jump |= is_step;
        self.emit_sjx(Opcode::Jmp, 0, span);
        self.add_fixup(pc, label, FixupKind::Rel24);
    }

    /// Emits `JmpIfFalse r[reg]` to `label` (16-bit, expanded if far).
    pub(crate) fn emit_jmp_if_false_label(&mut self, reg: u8, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_abx(Opcode::JmpIfFalse, reg, 0, span);
        let kind = FixupKind::Rel16 {
            op: Opcode::JmpIfFalse,
            a: reg,
        };
        self.add_fixup(pc, label, kind);
    }

    /// Emits `JmpIfTrue r[reg]` to `label`.
    pub(crate) fn emit_jmp_if_true_label(&mut self, reg: u8, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_abx(Opcode::JmpIfTrue, reg, 0, span);
        let kind = FixupKind::Rel16 {
            op: Opcode::JmpIfTrue,
            a: reg,
        };
        self.add_fixup(pc, label, kind);
    }

    /// Emits a `CmpPrimJmp` branching on strict `null` or `undefined` to `label`.
    /// `PRIM_STRICT_NULLISH` keeps undetectable objects non-nullish, matching `??` and `?.`.
    pub(crate) fn emit_ext_nullish_jump(&mut self, op: ExtOp, reg: u8, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        let when = op == ExtOp::JmpIfNullish;
        self.emit_abx(Opcode::CmpPrimJmp, reg, PRIM_STRICT_NULLISH, span);
        self.emit(if when { JUMP_WHEN_TRUE } else { 0 }, span);
        self.add_fixup(pc, label, FixupKind::ExtRel24);
    }

    /// Emits a jump to `label` that is taken when a built-in iterator needs no call. Its `next`
    /// method and done flag have to be in the two registers after `iter`.
    pub(crate) fn emit_iter_jump(
        &mut self,
        op: ExtOp,
        reg: u8,
        iter: u8,
        label: usize,
        span: Span,
    ) {
        let pc = self.ctx().code.len();
        self.emit_ext(op, u16::from(reg) | (u16::from(iter) << 8), 0, span);
        self.add_fixup(pc, label, FixupKind::ExtRel24);
    }

    #[inline(always)]
    pub(crate) fn temp_mark(&self) -> u16 {
        self.ctx().temp_live
    }

    #[inline(always)]
    pub(crate) fn free_temps(&mut self, mark: u16) {
        self.ctx_mut().temp_live = mark;
    }

    /// Reserves `n` contiguous temporary registers inside the scratch area.
    #[inline(always)]
    pub(crate) fn alloc_temps(&mut self, n: u16, span: Span) -> Result<u8, JsError> {
        let f = self.ctx_mut();
        let base = f.locals_next + f.temp_live;
        if n > 0 && base + n > MAX_LOCAL_REG {
            return Err(JsError::new(
                ErrorKind::SyntaxError,
                super::spill::OUT_OF_REGISTERS,
            ));
        }
        f.temp_live += n;
        let high = base + n;
        if high > f.max_regs {
            f.max_regs = high;
        }
        let _ = span;
        Ok(base as u8)
    }

    #[inline(always)]
    pub(crate) fn alloc_temp(&mut self, span: Span) -> Result<u8, JsError> {
        self.alloc_temps(1, span)
    }

    /// Reserves a permanent hidden local register (catch slot, iterator, etc.).
    #[inline(always)]
    pub(crate) fn alloc_hidden_local(&mut self, span: Span) -> Result<u8, JsError> {
        self.alloc_hidden_locals(1, span)
    }

    /// Reserves `count` hidden locals in a row and returns the first.
    #[inline(always)]
    pub(crate) fn alloc_hidden_locals(&mut self, count: u16, span: Span) -> Result<u8, JsError> {
        let f = self.ctx_mut();
        // Place hidden locals above live temporaries so allocating one never clobbers them.
        let reg = f.locals_next + f.temp_live;
        if reg + count > MAX_LOCAL_REG {
            return Err(JsError::new(
                ErrorKind::InternalError,
                super::spill::OUT_OF_LOCALS,
            ));
        }
        let high = reg + count;
        f.locals_next = high;
        if high > f.max_regs {
            f.max_regs = high;
        }
        let _ = span;
        Ok(reg as u8)
    }

    /// Allocates a local register or a wide local slot past 255.
    pub(crate) fn alloc_local_slot(&mut self, span: Span) -> Result<(u8, Option<u16>), JsError> {
        let limit = match self.spill {
            true => SMALL_FAST_LOCAL,
            false => MAX_FAST_LOCAL,
        };
        if self.ctx().locals_next + self.ctx().temp_live < limit {
            return Ok((self.alloc_hidden_local(span)?, None));
        }
        let f = self.ctx_mut();
        let slot = f.wide_locals_next;
        if slot == u16::MAX {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "too many local variables in function",
            ));
        }
        f.wide_locals_next = slot + 1;
        if slot + 1 > f.max_regs {
            f.max_regs = slot + 1;
        }
        let _ = span;
        Ok((0, Some(slot)))
    }

    /// Copies wide slot `slot` into `dst`. The source of a `Mov` has 16 bits, so reading a wide
    /// slot costs no more than reading a register.
    #[inline]
    pub(crate) fn emit_get_wide_local(&mut self, dst: u8, slot: u16, span: Span) {
        if crate::tuning::MANY_LOCALS {
            self.emit_abx(Opcode::Mov, dst, slot, span);
        } else {
            self.emit_ext(ExtOp::GetWideLocal, u16::from(dst), u32::from(slot), span);
        }
    }

    /// Emits `SetWideLocal` storing `src` into wide slot `slot`.
    #[inline]
    pub(crate) fn emit_set_wide_local(&mut self, src: u8, slot: u16, span: Span) {
        self.emit_ext(ExtOp::SetWideLocal, u16::from(src), u32::from(slot), span);
    }

    /// Initializes a local's TDZ sentinel, using a temp for wide slots.
    pub(crate) fn emit_reset_local(
        &mut self,
        reg: u8,
        wide_slot: Option<u16>,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_prim_local(PrimKind::Empty, reg, wide_slot, span)
    }

    /// Declares a `var` in code that has no parameters. Its register holds whatever an earlier
    /// call left there, and code can read the variable before anything else writes it.
    pub(crate) fn declare_undefined_var(
        &mut self,
        atom: Atom,
        kind: BindingKind,
        span: Span,
    ) -> Result<(), JsError> {
        let (reg, wide) = self.alloc_local_slot(span)?;
        self.bind_local_slot(atom, kind, reg, wide, 0, false, false)?;
        self.emit_undefined_local(reg, wide, span)
    }

    pub(crate) fn emit_undefined_local(
        &mut self,
        reg: u8,
        wide_slot: Option<u16>,
        span: Span,
    ) -> Result<(), JsError> {
        self.emit_prim_local(PrimKind::Undefined, reg, wide_slot, span)
    }

    fn emit_prim_local(
        &mut self,
        prim: PrimKind,
        reg: u8,
        wide_slot: Option<u16>,
        span: Span,
    ) -> Result<(), JsError> {
        let Some(slot) = wide_slot else {
            self.ctx_mut().emit_prim_run(prim, reg, span);
            return Ok(());
        };
        let mark = self.temp_mark();
        let tmp = self.alloc_temp(span)?;
        self.emit_load_prim(prim, tmp, span);
        self.emit_set_wide_local(tmp, slot, span);
        self.free_temps(mark);
        Ok(())
    }

    #[inline(always)]
    pub(crate) fn emit_mov(&mut self, dst: u8, src: u8, span: Span) {
        if dst != src {
            self.emit_abx(Opcode::Mov, dst, src as u16, span);
        }
    }

    #[inline]
    pub(crate) fn emit_load_prim(&mut self, prim: PrimKind, dst: u8, span: Span) {
        self.emit_abx(Opcode::LoadPrim, dst, prim as u16, span);
    }

    #[inline]
    pub(crate) fn emit_undefined(&mut self, dst: u8, span: Span) {
        self.emit_load_prim(PrimKind::Undefined, dst, span);
    }

    #[inline]
    pub(crate) fn emit_bool(&mut self, value: bool, dst: u8, span: Span) {
        let prim = if value {
            PrimKind::True
        } else {
            PrimKind::False
        };
        self.emit_load_prim(prim, dst, span);
    }

    /// Allocates a constant pool slot, deduplicating by value bits.
    pub(crate) fn intern_const(&mut self, value: Value) -> Result<u32, JsError> {
        self.ctx_mut()
            .add_const(value)
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "constant pool overflow"))
    }

    pub(crate) fn emit_const_value(
        &mut self,
        dst: u8,
        value: Value,
        span: Span,
    ) -> Result<(), JsError> {
        let idx = self.intern_const(value)?;
        self.emit_const_idx(dst, idx, span)
    }

    fn emit_const_idx(&mut self, dst: u8, idx: u32, span: Span) -> Result<(), JsError> {
        match u16::try_from(idx) {
            Ok(bx) => self.emit_abx(Opcode::LoadConst, dst, bx, span),
            Err(_) => self.emit_ext(ExtOp::LoadConstWide, u16::from(dst), idx, span),
        }
        Ok(())
    }

    pub(crate) fn emit_number(&mut self, dst: u8, number: f64, span: Span) -> Result<(), JsError> {
        let smi = number.fract() == 0.0
            && (-32768.0..=32767.0).contains(&number)
            && !(number == 0.0 && number.is_sign_negative());
        if smi {
            let raw = number as i16 as u16;
            self.emit_abx(Opcode::LoadSmi, dst, raw, span);
            return Ok(());
        }
        let value = Value::from_number(number);
        self.emit_const_value(dst, value, span)
    }

    /// Interns a string literal into the heap and loads its value.
    pub(crate) fn emit_string_units(
        &mut self,
        dst: u8,
        units: &[u16],
        span: Span,
    ) -> Result<(), JsError> {
        let value = self.string_const_value(units);
        self.emit_const_value(dst, value, span)
    }

    /// Returns the index of an atom in the chunk's atom table.
    pub(crate) fn chunk_atom_idx(&mut self, atom: Atom) -> Result<u16, JsError> {
        let f = self.ctx_mut();
        if f.chunk_atoms.len() < SMALL_MAP_LIMIT {
            if let Some(idx) = f.chunk_atoms.iter().position(|&entry| entry == atom) {
                return Ok(idx as u16);
            }
        } else if let Some(&idx) = f.atom_map.get(&atom) {
            return Ok(idx);
        }
        if f.chunk_atoms.len() >= u16::MAX as usize {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "chunk atom table overflow",
            ));
        }
        let idx = f.chunk_atoms.len() as u16;
        if idx as usize == SMALL_MAP_LIMIT && f.atom_map.is_empty() {
            for (i, &entry) in f.chunk_atoms.iter().enumerate() {
                f.atom_map.insert(entry, i as u16);
            }
        }
        f.chunk_atoms.push(atom);
        if idx as usize >= SMALL_MAP_LIMIT {
            f.atom_map.insert(atom, idx);
        }
        Ok(idx)
    }

    /// Returns the index of a property name, or `None` when properties have filled their share of
    /// the table. The name then has to come from `emit_name_const`.
    pub(crate) fn property_atom_idx(&mut self, atom: Atom) -> Option<u16> {
        let f = self.ctx();
        if f.chunk_atoms.len() >= PROPERTY_ATOM_LIMIT {
            return f.atom_map.get(&atom).copied();
        }
        self.chunk_atom_idx(atom).ok()
    }

    /// Loads the text of a name. All its uses share one constant, because generated data repeats
    /// the names of a few fields in every record.
    pub(crate) fn emit_name_const(
        &mut self,
        atom: Atom,
        dst: u8,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(&idx) = self.ctx().name_consts.get(&atom) {
            return self.emit_const_idx(dst, idx, span);
        }
        let text = self.atoms.resolve(atom).unwrap_or("");
        let value = Value::from_string(self.heap.strings.intern_name(text));
        let idx = self.intern_const(value)?;
        self.ctx_mut().name_consts.insert(atom, idx);
        self.emit_const_idx(dst, idx, span)
    }

    /// Allocates or reuses an inline cache slot for `atom` (u8 index limit).
    pub(crate) fn ic_slot(&mut self, atom: Atom) -> Option<u8> {
        let f = self.ctx_mut();
        if f.ics.len() < 256 {
            let idx = f.ics.len() as u8;
            f.ics.push(InlineCache::new(atom));
            return Some(idx);
        }
        f.shared_ic_slot(atom)
    }

    /// Returns a string constant value for dynamic property fallbacks.
    pub(crate) fn string_const_value(&mut self, units: &[u16]) -> Value {
        Value::from_string(self.heap.strings.literal(units))
    }

    /// Adds a scope frame and returns its index.
    pub(crate) fn push_scope_frame(&mut self, start_reg: u8) -> usize {
        let f = self.ctx_mut();
        let frame = ScopeFrame::new(start_reg, f.wide_locals_next);
        f.scopes.push(frame);
        f.scopes.len() - 1
    }

    pub(crate) fn pop_scope_frame(&mut self) {
        let f = self.ctx_mut();
        f.scopes.pop();
    }

    /// Adds a binding to the current scope frame.
    #[inline]
    pub(crate) fn bind_local(
        &mut self,
        atom: Atom,
        kind: BindingKind,
        reg: u8,
        init_pos: u32,
        needs_tdz: bool,
        global: bool,
    ) -> Result<(), JsError> {
        self.bind_local_slot(atom, kind, reg, None, init_pos, needs_tdz, global)
    }

    /// Adds a binding backed by a wide local slot to the current scope frame.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn bind_local_slot(
        &mut self,
        atom: Atom,
        kind: BindingKind,
        reg: u8,
        wide_slot: Option<u16>,
        init_pos: u32,
        needs_tdz: bool,
        global: bool,
    ) -> Result<(), JsError> {
        if kind == BindingKind::Const || kind == BindingKind::FunctionName {
            self.const_atoms.insert(atom);
        }
        let id = self.alloc_binding_id();
        let owner = self.cur;
        let binding = Binding {
            atom,
            reg,
            wide_slot,
            id,
            owner,
            kind,
            global,
            init_pos,
            needs_tdz,
            captured: false,
        };
        let frame_idx = self.ctx().scopes.len().saturating_sub(1);
        if let Some(frame) = self.ctx_mut().scopes.get_mut(frame_idx) {
            frame.push_binding(binding);
        }
        Ok(())
    }

    /// Returns the primitive value of a statically known leading `const` binding.
    pub(crate) fn const_binding_value(&mut self, atom: Atom, at: u32) -> Option<Value> {
        let cur = self.cur;
        self.const_binding_value_from(cur, atom, at)
    }

    fn const_binding_value_from(&mut self, mut func: usize, atom: Atom, at: u32) -> Option<Value> {
        if !self.const_atoms.contains(&atom) || self.dynamic_shadows(atom) {
            return None;
        }
        loop {
            let found = self.find_in_func_scopes(func, atom);
            if let Some(binding) = found {
                if binding.global
                    || !matches!(binding.kind, BindingKind::Const | BindingKind::FunctionName)
                    || binding.wide_slot.is_some()
                {
                    return None;
                }
                if binding.needs_tdz && at < binding.init_pos {
                    return None;
                }
                let owner = binding.owner;
                self.scan_owner_consts(owner);
                return self
                    .funcs
                    .get(owner)
                    .and_then(|ctx| ctx.const_regs.get(&binding.reg).copied());
            }
            func = self.funcs.get(func)?.parent?;
        }
    }

    /// Evaluates a leading pure-declaration prefix for `owner`'s const bindings.
    pub(crate) fn scan_owner_consts(&mut self, owner: usize) {
        if self.funcs.get(owner).is_none_or(|ctx| ctx.const_scan_done) {
            return;
        }
        self.funcs[owner].const_scan_done = true;
        let arena = self.arena;
        for &stmt_id in arena.stmt_items(self.funcs[owner].body) {
            let (kind, decls) = match &arena.stmt(stmt_id).kind {
                StmtKind::FunctionDecl { .. } | StmtKind::Empty => continue,
                StmtKind::VarDecl { kind, decls } => (*kind, *decls),
                _ => break,
            };
            let mut pure = true;
            for decl in arena.declarators(decls) {
                let (pat, init) = (decl.pat, decl.init);
                let PatKind::Ident(atom) = arena.pat(pat).kind else {
                    pure = false;
                    break;
                };
                if init.is_none() {
                    continue;
                }
                let Some(value) = self.eval_const_expr(init, owner) else {
                    pure = false;
                    break;
                };
                let owner_scope = self.funcs[owner].func_scope;
                if kind == VarKind::Const
                    && let Some(binding) = self.funcs[owner]
                        .scopes
                        .get(owner_scope)
                        .and_then(|frame| frame.find(atom))
                    && matches!(binding.kind, BindingKind::Const | BindingKind::FunctionName)
                    && !binding.global
                    && binding.wide_slot.is_none()
                {
                    self.funcs[owner].const_regs.insert(binding.reg, value);
                }
            }
            if !pure {
                break;
            }
        }
    }

    /// Evaluates a side-effect-free constant expression for `owner`.
    pub(crate) fn eval_const_expr(&mut self, expr: ExprId, owner: usize) -> Option<Value> {
        self.eval_const_expr_depth(expr, owner, 0)
    }

    fn eval_const_expr_depth(&mut self, expr: ExprId, owner: usize, depth: u32) -> Option<Value> {
        if depth > MAX_FOLD_DEPTH {
            return None;
        }
        let arena = self.arena;
        let node = arena.expr(expr);
        let at = node.span.start;
        match node.kind {
            ExprKind::Number(number) => Some(Value::from_number(number)),
            ExprKind::Boolean(value) => Some(if value { Value::TRUE } else { Value::FALSE }),
            ExprKind::Null => Some(Value::NULL),
            ExprKind::Paren { inner } => self.eval_const_expr_depth(inner, owner, depth + 1),
            ExprKind::Identifier(atom) => self.const_binding_value_from(owner, atom, at),
            ExprKind::Unary { op, arg } => {
                let value = self.eval_const_expr_depth(arg, owner, depth + 1)?;
                eval_const_unary(op, value)
            }
            ExprKind::Binary { op, left, right } => {
                let left = self.eval_const_expr_depth(left, owner, depth + 1)?;
                let right = self.eval_const_expr_depth(right, owner, depth + 1)?;
                eval_const_binary(op, left, right)
            }
            _ => None,
        }
    }

    /// Loads a primitive constant directly without a register copy.
    pub(crate) fn emit_plain_const(
        &mut self,
        dst: u8,
        value: Value,
        span: Span,
    ) -> Result<(), JsError> {
        if value.is_i32() {
            let int = value.as_i32_unchecked();
            if (-32768..=32767).contains(&int) {
                self.emit_abx(Opcode::LoadSmi, dst, int as i16 as u16, span);
                return Ok(());
            }
            return self.emit_const_value(dst, value, span);
        }
        if value.is_f64() {
            return self.emit_const_value(dst, value, span);
        }
        if let Some(flag) = value.as_bool() {
            self.emit_bool(flag, dst, span);
        } else if value.is_null() {
            self.emit_load_prim(PrimKind::Null, dst, span);
        } else {
            self.emit_undefined(dst, span);
        }
        Ok(())
    }

    /// Compiles a script body starting from a global/root chunk.
    pub(crate) fn finalize_current(&mut self) -> Result<ChunkId, JsError> {
        let mut f = self.funcs.pop().ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "missing active compiler frame")
        })?;
        crate::compiler::resolve_jumps(&mut f)?;
        let max_regs = f.max_regs.max(1);
        let mut handlers = Vec::with_capacity(f.handlers_pending.len());
        for pending in &f.handlers_pending {
            let try_start = crate::compiler::label_pos(&f, pending.try_start)? as u32;
            let try_end = crate::compiler::label_pos(&f, pending.try_end)? as u32;
            let handler_pc = crate::compiler::label_pos(&f, pending.handler)? as u32;
            handlers.push(ExceptionHandler {
                try_start,
                try_end,
                handler_pc,
                catch_reg: pending.catch_reg,
                is_finally: pending.is_finally,
            });
        }
        let body_start = match f.body_label {
            Some(label) => crate::compiler::label_pos(&f, label)? as u32,
            None => 0,
        };
        let finished = self.buffers.finish(&mut f);
        let mut body = ChunkBody {
            name: f.name,
            inferred_name: Atom::INVALID,
            flags: ChunkFlags(f.flags),
            param_count: f.param_count,
            length: f.param_count,
            max_regs,
            code: finished.code,
            consts: f.consts,
            atoms: f.chunk_atoms,
            ics: finished.ics,
            pics: Vec::new(),
            upvalues: f.upvalues,
            handlers,
            child_chunks: f.child_chunks,
            spans: finished.spans,
            source_span: f.source_span,
            text_span: f.text_span,
            body_start,
            expected_slots: f.expected_slots,
            ctor_samples: f.ctor_samples,
        };
        if f.steps_before_jump {
            crate::compiler::verify::fuse_superinstructions(&mut body, &mut self.scratch_jump);
        }
        verify_chunk_inner(&body)?;
        let tables = tables::Tables {
            const_map: f.const_map,
            atom_map: f.atom_map,
            upvalue_cache: f.upvalue_cache,
            labels: f.labels,
            fixups: f.fixups,
            scopes: f.scopes,
        };
        if tables.is_worth_keeping() {
            self.spare_tables.push(tables);
        }
        self.cur = f.parent.unwrap_or(0);
        Ok(self.chunks.push(body))
    }
}
