// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Destination-driven register emitter, jump patching, and bytecode verifier.
//! Encoding: `GetPropIc` `r[a]=r[b].prop(ic[c])`, `SetPropIc` `r[a].prop(ic[c])=r[b]`;
//! `CallMethodIc` window `[dst, receiver, args..]` at `a` (`b=argc`, `c=ic`); `Ext` is two
//! words (`encode_abx(Ext, op, arg0)` + payload); jumps are relative to the next instruction.


use smallvec::SmallVec;

use crate::atom::Atom;
use crate::branchless::branchless_lower_bound;
use crate::compiler::bytecode::*;
use crate::compiler::analyze::walk::Facts;
use crate::compiler::scope::{Binding, BindingKind, ScopeFrame, UpvalueCache};
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::heap::Heap;
use crate::small_map::SmallMap;

pub use crate::compiler::verify::verify_chunk;
use crate::value::{ChunkId, Value};

mod scope_ops;

/// Returns the constant value in `regs` for register `reg`.
pub(crate) fn const_reg(regs: &[(u8, Value)], reg: u8) -> Option<Value> {
    let index = branchless_lower_bound(regs, reg, |&(r, _)| r);
    match regs.get(index) {
        Some(&(r, value)) if r == reg => Some(value),
        _ => None,
    }
}

/// Stores `value` as the constant in `regs` for register `reg`, keeping `regs` sorted.
pub(crate) fn set_const_reg(regs: &mut Vec<(u8, Value)>, reg: u8, value: Value) {
    let index = branchless_lower_bound(regs, reg, |&(r, _)| r);
    let present = matches!(regs.get(index), Some(&(r, _)) if r == reg);
    if present {
        regs[index].1 = value;
    } else {
        regs.insert(index, (reg, value));
    }
}

pub(crate) const MAX_LOCAL_REG: u16 = 255;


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
    Rel24,
    ExtRel24,
}

/// One label-relative jump site.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fixup {
    pub pc: usize,
    pub label: usize,
    pub kind: FixupKind,
}

/// Per-function emission state on the compiler stack.
pub(crate) struct FuncCtx {
    pub parent: Option<usize>,
    pub strict: bool,
    pub code: Vec<u32>,
    pub consts: Vec<Value>,
    pub const_map: FxHashMap<u64, u32>,
    pub chunk_atoms: Vec<Atom>,
    pub atom_map: FxHashMap<Atom, u16>,
    pub upvalues: Vec<UpvalueDesc>,
    pub upvalue_cache: UpvalueCache,
    pub dynamic_scopes: Vec<crate::compiler::dynamic_scope::DynamicScope>,
    pub handlers_pending: Vec<PendingHandler>,
    pub child_chunks: Vec<ChunkId>,
    pub labels: SmallVec<[Option<usize>; 8]>,
    pub last_op: Option<usize>,
    pub last_label: Option<usize>,
    pub fixups: SmallVec<[Fixup; 8]>,
    pub locals_next: u16,
    pub wide_locals_next: u16,
    pub temp_live: u16,
    pub max_regs: u16,
    pub scopes: Vec<ScopeFrame>,
    pub func_scope: usize,
    pub locals: crate::compiler::analyze::value_facts::LocalFacts,
    pub name: Atom,
    pub flags: u16,
    pub param_count: u16,
    pub eval: crate::compiler::dynamic_scope::EvalState,
    pub source_span: Span,
    /// The label of `ChunkBody::body_start`.
    pub body_label: Option<usize>,
    pub expected_slots: u8,
    pub ctor_samples: u8,
    /// `(label atom, break label, continue label)` for enclosing breakable statements.
    pub break_stack: SmallVec<[(Option<Atom>, usize, usize); 4]>,
    /// `scopes.len()` at each entry of `break_stack`.
    pub break_depths: SmallVec<[usize; 8]>,
    /// Incremented each time a binding of this function is captured by a child chunk.
    pub capture_events: u32,
    /// Leading immutable primitive constants keyed by local register.
    pub const_regs: Vec<(u8, Value)>,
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
}


impl FuncCtx {
    #[optimize(size)]
    pub(crate) fn new(parent: Option<usize>, strict: bool, is_arrow: bool, name: Atom) -> Self {
        let _ = is_arrow;
        Self {
            parent,
            strict,
            consts: Vec::new(),
            const_map: FxHashMap::default(),
            chunk_atoms: Vec::new(),
            atom_map: FxHashMap::default(),
            upvalues: Vec::new(),
            upvalue_cache: UpvalueCache::default(),
            dynamic_scopes: Vec::new(),
            handlers_pending: Vec::new(),
            child_chunks: Vec::new(),
            labels: SmallVec::new(),
            last_op: None,
            last_label: None,
            fixups: SmallVec::new(),
            locals_next: 1,
            temp_live: 0,
            max_regs: 1,
            scopes: Vec::new(),
            func_scope: 0,
            name,
            flags: 0,
            param_count: 0,
            eval: Default::default(),
            source_span: Span::default(),
            body_label: None,
            expected_slots: 0,
            ctor_samples: 0,
            break_stack: SmallVec::new(),
            break_depths: SmallVec::new(),
            capture_events: 0,
            const_regs: Vec::new(),
            const_scan_done: false,
            class_init: false,
            super_call: false,
            checks_uninitialized_this: false,
            this_initialized: false,
            prove_this_initialized: false,
        }
    }

    pub(crate) fn insert_word(&mut self, at: usize, word: u32, span: Span) {
        self.last_op = None;
        self.code.insert(at, word);
        self.spans.insert(at, span);
        for pos in self.labels.iter_mut().flatten() {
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

/// Module link facts the compiler needs to emit live bindings and `import.meta` directly.
#[derive(Clone, Copy)]
pub(crate) struct ModuleEmit<'a> {
    pub(crate) rename: &'a FxHashMap<Atom, Atom>,
    pub(crate) meta: Atom,
}

/// Whole-program compiler state shared across nested function chunks.
pub(crate) struct Compiler<'a> {
    pub arena: &'a AstArena,
    pub strings: &'a StringPool,
    pub heap: &'a mut Heap,
    pub atoms: &'a mut crate::atom::AtomTable,
    pub chunks: &'a mut ChunkArena,
    pub cur: usize,
    pub next_binding_id: u32,
    pub atom_this: Atom,
    pub atom_arguments: Atom,
    pub atom_new_target: Atom,
    pub atom_eval: Atom,
    pub atom_push: Atom,
    pub const_atoms: FxHashSet<Atom>,
    pub(crate) private_scopes: Vec<Vec<(Atom, Atom)>>,
    /// Set when this source needs more registers than exist. See `spill.rs`.
    pub(crate) spill: bool,
    pub(crate) lazy_script: u32,
    pub(crate) lazy_origin: i64,
    pub(crate) lazy_policy: crate::compiler::lazy_store::LazyPolicy,
    pub(crate) proposals: bool,
    pub(crate) lazy_plan: Option<Box<(usize, crate::compiler::lazy_store::LazyPlan)>>,
    pub(crate) pending_lazy_plan: Option<Box<crate::compiler::lazy_store::LazyPlan>>,
    /// Facts about each function, computed at most once per source.
    pub(crate) facts: SmallMap<FnId, Rc<Facts>>,
    /// Link-time rename and `import.meta` atoms when compiling an ES module.
    pub(crate) module: Option<ModuleEmit<'a>>,
}

impl<'a> Compiler<'a> {
    #[optimize(size)]
    pub(crate) fn new(
        arena: &'a AstArena,
        strings: &'a StringPool,
        heap: &'a mut Heap,
        atoms: &'a mut crate::atom::AtomTable,
        chunks: &'a mut ChunkArena,
        spill: bool,
    ) -> Self {
        // The dot keeps the hidden binding apart from every identifier.
        Self {
            arena,
            strings,
            heap,
            atoms,
            chunks,
            cur: 0,
            next_binding_id: 1,
            atom_this,
            atom_arguments,
            atom_new_target,
            atom_eval,
            atom_push,
            const_atoms: FxHashSet::default(),
            private_scopes: Vec::new(),
            spill,
            lazy_store: None,
            lazy_script: 0,
            lazy_origin: 0,
            lazy_policy: crate::compiler::lazy_store::LazyPolicy::default(),
            proposals: false,
            lazy_plan: None,
            pending_lazy_plan: None,
            facts: SmallMap::default(),
            module: None,
        }
    }

    /// Maps a module root binding to its mangled global name; other atoms pass through.
    #[inline]
    pub(crate) fn global_atom(&self, atom: Atom) -> Atom {
        self.module
            .and_then(|module| module.rename.get(&atom).copied())
            .unwrap_or(atom)
    }

    #[inline]
    pub(crate) fn ctx(&self) -> &FuncCtx {
    }

    #[inline]
    pub(crate) fn ctx_mut(&mut self) -> &mut FuncCtx {
    }

    /// Stays out of line, because the new state would take stack in every nested class.
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn push_func(
        &mut self,
        parent: Option<usize>,
        strict: bool,
        arrow: bool,
        name: Atom,
    ) {
        let index = self.funcs.len();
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
        f.code.push(word);
        f.spans.push(span);
    }

    /// Emits an instruction header; raw `emit` is only for payload words.
    #[inline]
    pub(crate) fn emit_op(&mut self, word: u32, span: Span) {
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
    }

    pub(crate) fn add_fixup(&mut self, pc: usize, label: usize, kind: FixupKind) {
        self.ctx_mut().fixups.push(Fixup { pc, label, kind });
    }

    /// Emits an unconditional 24-bit relative jump to `label`.
    pub(crate) fn emit_jmp_label(&mut self, label: usize, span: Span) {
        self.emit_sjx(Opcode::Jmp, 0, span);
        self.add_fixup(pc, label, FixupKind::Rel24);
    }

    fn emit_cond_jump(&mut self, op: Opcode, reg: u8, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_abx(op, reg, 0, span);
        let kind = FixupKind::Rel16 { op, a: reg };
        self.add_fixup(pc, label, kind);
    }

    /// Emits `JmpIfFalse r[reg]` to `label` (16-bit, expanded if far).
    pub(crate) fn emit_jmp_if_false_label(&mut self, reg: u8, label: usize, span: Span) {
        self.emit_cond_jump(Opcode::JmpIfFalse, reg, label, span);
    }

    /// Emits `JmpIfTrue r[reg]` to `label`.
    pub(crate) fn emit_jmp_if_true_label(&mut self, reg: u8, label: usize, span: Span) {
        self.emit_cond_jump(Opcode::JmpIfTrue, reg, label, span);
    }

    fn emit_ext_jump(&mut self, op: ExtOp, arg0: u16, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_ext(op, arg0, 0, span);
        self.add_fixup(pc, label, FixupKind::ExtRel24);
    }

    pub(crate) fn emit_ext_nullish_jump(&mut self, op: ExtOp, reg: u8, label: usize, span: Span) {
    }

        self.emit_ext_jump(op, u16::from(reg) | (u16::from(iter) << 8), label, span);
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
            return Err(super::spill::out_of_registers());
        }
        f.temp_live += n;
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
        let f = self.ctx_mut();
        // Place hidden locals above live temporaries so allocating one never clobbers them.
        }
        let _ = span;
        Ok(reg as u8)
    }

    /// Allocates a local register or a wide local slot past 255.
    #[optimize(size)]
    pub(crate) fn alloc_local_slot(&mut self, span: Span) -> Result<(u8, Option<u16>), JsError> {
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
        f.max_regs = f.max_regs.max(slot + 1);
        let _ = span;
        Ok((0, Some(slot)))
    }

    #[inline]
    pub(crate) fn emit_get_wide_local(&mut self, dst: u8, slot: u16, span: Span) {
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
    }

    pub(crate) fn emit_const_value(
        &mut self,
        dst: u8,
        value: Value,
        span: Span,
    ) -> Result<(), JsError> {
        let idx = self.intern_const(value)?;
        match u16::try_from(idx) {
            Ok(bx) => self.emit_abx(Opcode::LoadConst, dst, bx, span),
            Err(_) => self.emit_ext(ExtOp::LoadConstWide, u16::from(dst), idx, span),
        }
        Ok(())
    }

    pub(crate) fn emit_number(&mut self, dst: u8, number: f64, span: Span) -> Result<(), JsError> {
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
        self.emit_const_value(dst, value, span)
    }

    /// Returns the index of an atom in the chunk's atom table.
    #[optimize(size)]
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

    /// Allocates or reuses an inline cache slot for `atom` (u8 index limit).
    pub(crate) fn ic_slot(&mut self, atom: Atom) -> Option<u8> {
        let f = self.ctx_mut();
        }
    }

    /// Returns a string constant value for dynamic property fallbacks.
    pub(crate) fn string_const_value(&mut self, units: &[u16]) -> Value {
    }

    /// Adds a scope frame and returns its index.
    pub(crate) fn push_scope_frame(&mut self, start_reg: u8) -> usize {
        let f = self.ctx_mut();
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
            frame.push_binding(binding);
        }
        Ok(())
    }
}
