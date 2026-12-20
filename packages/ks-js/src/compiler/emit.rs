// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Destination-driven register emitter, jump patching, and bytecode verifier.
//! Encoding: `GetPropIc` `r[a]=r[b].prop(ic[c])`, `SetPropIc` `r[a].prop(ic[c])=r[b]`;
//! `CallMethodIc` window `[dst, receiver, args..]` at `a` (`b=argc`, `c=ic`); `Ext` is two
//! words (`encode_abx(Ext, op, arg0)` + payload); jumps are relative to the next instruction.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::scope::{Binding, BindingKind, ScopeFrame};
use crate::compiler::verify::ext_op_from_byte;
use crate::parser::PError as JsError;
use crate::error::{ErrorKind, Span};
use crate::heap::Heap;
use crate::parser::ast::AstArena;
use crate::parser::ast::StringPool;
use crate::value::{ChunkId, Value};

/// Max normal register index (255 is reserved for the compare fallback scratch).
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
    Fused { op: Opcode, a: u8, b: u8 },
    Rel16 { op: Opcode, a: u8 },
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
    pub spans: Vec<Span>,
    pub consts: Vec<Value>,
    pub const_map: FxHashMap<u64, u16>,
    pub chunk_atoms: Vec<Atom>,
    pub atom_map: FxHashMap<Atom, u16>,
    pub ics: Vec<InlineCache>,
    pub upvalues: Vec<UpvalueDesc>,
    pub upvalue_cache: Vec<(u32, u16)>,
    pub handlers_pending: Vec<PendingHandler>,
    pub child_chunks: Vec<ChunkId>,
    pub labels: SmallVec<[Option<usize>; 8]>,
    pub fixups: SmallVec<[Fixup; 8]>,
    pub locals_next: u16,
    pub temp_live: u16,
    pub max_regs: u16,
    pub scopes: SmallVec<[ScopeFrame; 1]>,
    pub func_scope: usize,
    pub used_scratch: bool,
    pub name: Atom,
    pub flags: u16,
    pub param_count: u16,
    pub source_span: Span,
    pub expected_slots: u8,
    pub ctor_samples: u8,
    /// `(label atom, break label, continue label)` for enclosing breakable statements.
    pub break_stack: SmallVec<[(Option<Atom>, usize, usize); 4]>,
}

const SMALL_MAP_LIMIT: usize = 8;
const CODE_HINT: usize = 24;

impl FuncCtx {
    fn new(parent: Option<usize>, strict: bool, is_arrow: bool, name: Atom) -> Self {
        let _ = is_arrow;
        Self {
            parent,
            strict,
            code: Vec::with_capacity(CODE_HINT),
            spans: Vec::with_capacity(CODE_HINT),
            consts: Vec::new(),
            const_map: FxHashMap::default(),
            chunk_atoms: Vec::new(),
            atom_map: FxHashMap::default(),
            ics: Vec::new(),
            upvalues: Vec::new(),
            upvalue_cache: Vec::new(),
            handlers_pending: Vec::new(),
            child_chunks: Vec::new(),
            labels: SmallVec::new(),
            fixups: SmallVec::new(),
            locals_next: 1,
            temp_live: 0,
            max_regs: 1,
            scopes: SmallVec::new(),
            func_scope: 0,
            used_scratch: false,
            name,
            flags: 0,
            param_count: 0,
            source_span: Span::default(),
            expected_slots: 0,
            ctor_samples: 0,
            break_stack: SmallVec::new(),
        }
    }

    pub(crate) fn insert_word(&mut self, at: usize, word: u32, span: Span) {
        self.code.insert(at, word);
        self.spans.insert(at, span);
        for pos in self.labels.iter_mut().flatten() {
            if *pos >= at {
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
    pub atom_eval: Atom,
    pub atom_push: Atom,
}

impl<'a> Compiler<'a> {
    pub(crate) fn new(
        arena: &'a AstArena,
        strings: &'a StringPool,
        heap: &'a mut Heap,
        atoms: &'a mut crate::atom::AtomTable,
        chunks: &'a mut ChunkArena,
        _strict: bool,
    ) -> Self {
        let atom_this = atoms.intern("this");
        let atom_arguments = atoms.intern("arguments");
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
            atom_eval,
            atom_push,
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

    pub(crate) fn push_func(
        &mut self,
        parent: Option<usize>,
        strict: bool,
        arrow: bool,
        name: Atom,
    ) {
        let index = self.funcs.len();
        self.funcs.push(FuncCtx::new(parent, strict, arrow, name));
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

    #[inline]
    pub(crate) fn emit_abc(&mut self, op: Opcode, a: u8, b: u8, c: u8, span: Span) {
        self.emit(encode_abc(op, a, b, c), span);
    }

    #[inline]
    pub(crate) fn emit_abx(&mut self, op: Opcode, a: u8, bx: u16, span: Span) {
        self.emit(encode_abx(op, a, bx), span);
    }

    #[inline]
    pub(crate) fn emit_abci(&mut self, op: Opcode, a: u8, b: u8, imm: i8, span: Span) {
        self.emit(encode_abci(op, a, b, imm), span);
    }

    #[inline]
    pub(crate) fn emit_sjx(&mut self, op: Opcode, delta: i32, span: Span) {
        self.emit(encode_sjx(op, delta), span);
    }

    /// Emits a two-word `Ext` instruction: header and payload.
    #[inline]
    pub(crate) fn emit_ext(&mut self, op: ExtOp, arg0: u16, payload: u32, span: Span) {
        let header = encode_abx(Opcode::Ext, op as u8, arg0);
        self.emit(header, span);
        self.emit(payload, span);
    }

    pub(crate) fn new_label(&mut self) -> usize {
        let f = self.ctx_mut();
        f.labels.push(None);
        f.labels.len() - 1
    }

    pub(crate) fn bind_label(&mut self, label: usize) -> usize {
        let pos = self.ctx().code.len();
        if let Some(slot) = self.ctx_mut().labels.get_mut(label) {
            *slot = Some(pos);
        }
        pos
    }

    pub(crate) fn add_fixup(&mut self, pc: usize, label: usize, kind: FixupKind) {
        self.ctx_mut().fixups.push(Fixup { pc, label, kind });
    }

    /// Emits an unconditional 24-bit relative jump to `label`.
    pub(crate) fn emit_jmp_label(&mut self, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_sjx(Opcode::Jmp, 0, span);
        self.add_fixup(pc, label, FixupKind::Rel24);
    }

    /// Emits `JmpIfFalse r[reg]` to `label` (16-bit, expanded if far).
    pub(crate) fn emit_jmp_if_false_label(&mut self, reg: u8, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_abx(Opcode::JmpIfFalse, reg, 0, span);
        self.add_fixup(
            pc,
            label,
            FixupKind::Rel16 {
                op: Opcode::JmpIfFalse,
                a: reg,
            },
        );
    }

    /// Emits `JmpIfTrue r[reg]` to `label`.
    pub(crate) fn emit_jmp_if_true_label(&mut self, reg: u8, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_abx(Opcode::JmpIfTrue, reg, 0, span);
        self.add_fixup(
            pc,
            label,
            FixupKind::Rel16 {
                op: Opcode::JmpIfTrue,
                a: reg,
            },
        );
    }

    /// Emits an `Ext` conditional nullish jump to `label`.
    pub(crate) fn emit_ext_nullish_jump(&mut self, op: ExtOp, reg: u8, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_ext(op, reg as u16, 0, span);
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
                ErrorKind::InternalError,
                "register pressure exceeds 255 registers",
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
        let f = self.ctx_mut();
        // Place hidden locals above live temporaries so allocating one never clobbers them.
        let reg = f.locals_next + f.temp_live;
        if reg >= MAX_LOCAL_REG {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "too many local variables in function",
            ));
        }
        f.locals_next = reg + 1;
        let high = reg + 1;
        if high > f.max_regs {
            f.max_regs = high;
        }
        let _ = span;
        Ok(reg as u8)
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
    pub(crate) fn intern_const(&mut self, value: Value) -> Result<u16, JsError> {
        let bits = value.to_bits();
        let f = self.ctx_mut();
        if f.consts.len() < SMALL_MAP_LIMIT {
            if let Some(idx) = f.consts.iter().position(|v| v.to_bits() == bits) {
                return Ok(idx as u16);
            }
        } else if let Some(&idx) = f.const_map.get(&bits) {
            return Ok(idx);
        }
        if f.consts.len() >= u16::MAX as usize {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "constant pool overflow",
            ));
        }
        let idx = f.consts.len() as u16;
        if idx as usize == SMALL_MAP_LIMIT && f.const_map.is_empty() {
            for (i, entry) in f.consts.iter().enumerate() {
                f.const_map.insert(entry.to_bits(), i as u16);
            }
        }
        f.consts.push(value);
        if idx as usize >= SMALL_MAP_LIMIT {
            f.const_map.insert(bits, idx);
        }
        Ok(idx)
    }

    pub(crate) fn emit_const_value(
        &mut self,
        dst: u8,
        value: Value,
        span: Span,
    ) -> Result<(), JsError> {
        let idx = self.intern_const(value)?;
        self.emit_abx(Opcode::LoadConst, dst, idx, span);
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
        let id = self.heap.strings.intern_utf16(units);
        let value = Value::from_string(id);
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

    /// Allocates or reuses an inline cache slot for `atom` (u8 index limit).
    pub(crate) fn ic_slot(&mut self, atom: Atom) -> Option<u8> {
        let f = self.ctx_mut();
        if f.ics.len() < 256 {
            let idx = f.ics.len() as u8;
            f.ics.push(InlineCache::new(atom));
            return Some(idx);
        }
        let existing = f.ics.iter().position(|ic| ic.atom == atom);
        existing.map(|idx| idx as u8)
    }

    /// Returns a string constant value for dynamic property fallbacks.
    pub(crate) fn string_const_value(&mut self, units: &[u16]) -> Value {
        let id = self.heap.strings.intern_utf16(units);
        Value::from_string(id)
    }

    /// Adds a scope frame and returns its index.
    pub(crate) fn push_scope_frame(&mut self, start_reg: u8) -> usize {
        let f = self.ctx_mut();
        f.scopes.push(ScopeFrame::new(start_reg));
        f.scopes.len() - 1
    }

    pub(crate) fn pop_scope_frame(&mut self) {
        self.ctx_mut().scopes.pop();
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
        let id = self.alloc_binding_id();
        let owner = self.cur;
        let binding = Binding {
            atom,
            reg,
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

    /// Compiles a script body starting from a global/root chunk.
    pub(crate) fn finalize_current(&mut self) -> Result<ChunkId, JsError> {
        let mut f = self.funcs.pop().ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "missing active compiler frame")
        })?;
        crate::compiler::resolve_jumps(&mut f)?;
        let max_regs = if f.used_scratch {
            f.max_regs.max(256)
        } else {
            f.max_regs.max(1)
        };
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
        let body = ChunkBody {
            name: f.name,
            flags: ChunkFlags(f.flags),
            param_count: f.param_count,
            max_regs,
            code: f.code,
            consts: f.consts,
            atoms: f.chunk_atoms,
            ics: f.ics,
            pics: Vec::new(),
            upvalues: f.upvalues,
            handlers,
            child_chunks: f.child_chunks,
            spans: f.spans,
            source_span: f.source_span,
            expected_slots: f.expected_slots,
            ctor_samples: f.ctor_samples,
        };
        verify_chunk_inner(&body)?;
        self.cur = f.parent.unwrap_or(0);
        Ok(self.chunks.push(body))
    }
}

fn invalid(message: impl Into<String>) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

#[inline]
fn check_reg(reg: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(reg) < max_regs {
        return Ok(());
    }
    Err(reg_oob_error(reg, max_regs))
}

#[inline]
fn check_reg2(a: u8, b: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(a) < max_regs && u16::from(b) < max_regs {
        return Ok(());
    }
    Err(regs_oob2_error(a, b, max_regs))
}

#[cold]
#[inline(never)]
fn regs_oob2_error(a: u8, b: u8, max_regs: u16) -> JsError {
    let reg = if u16::from(a) >= max_regs { a } else { b };
    reg_oob_error(reg, max_regs)
}

#[inline]
fn check_reg3(a: u8, b: u8, c: u8, max_regs: u16) -> Result<(), JsError> {
    if u16::from(a) < max_regs && u16::from(b) < max_regs && u16::from(c) < max_regs {
        return Ok(());
    }
    Err(regs_oob3_error(a, b, c, max_regs))
}

#[cold]
#[inline(never)]
fn regs_oob3_error(a: u8, b: u8, c: u8, max_regs: u16) -> JsError {
    let reg = if u16::from(a) >= max_regs {
        a
    } else if u16::from(b) >= max_regs {
        b
    } else {
        c
    };
    reg_oob_error(reg, max_regs)
}

#[cold]
#[inline(never)]
fn reg_oob_error(reg: u8, max_regs: u16) -> JsError {
    invalid(format!(
        "register r{reg} out of bounds (max_regs={max_regs})"
    ))
}

#[inline]
fn check_window(base: u8, count: u16, max_regs: u16) -> Result<(), JsError> {
    let end = usize::from(base) + usize::from(count);
    if end <= usize::from(max_regs) && end <= 256 {
        return Ok(());
    }
    Err(window_oob_error(base, count))
}

#[cold]
#[inline(never)]
fn window_oob_error(base: u8, count: u16) -> JsError {
    invalid(format!("register window r{base}..+{count} out of bounds"))
}

#[inline]
fn check_index(idx: u32, len: usize, what: &str) -> Result<(), JsError> {
    if (idx as usize) < len {
        return Ok(());
    }
    Err(index_oob_error(idx, what))
}

#[cold]
#[inline(never)]
fn index_oob_error(idx: u32, what: &str) -> JsError {
    invalid(format!("{what} index {idx} out of bounds"))
}

fn verify_ext(
    body: &ChunkBody,
    word: u32,
    payload: u32,
    pc: usize,
    jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<(), JsError> {
    let raw = decode_a(word);
    let op = ext_op_from_byte(raw)
        .ok_or_else(|| invalid(format!("unknown Ext sub-opcode {raw} at pc {pc}")))?;
    let arg0 = decode_bx(word);
    let max = body.max_regs;
    let b0 = (payload & 0xFF) as u8;
    let b1 = ((payload >> 8) & 0xFF) as u8;
    let b2 = ((payload >> 16) & 0xFF) as u8;
    let atom_idx = payload >> 8;
    match op {
        ExtOp::Nop | ExtOp::PopWith | ExtOp::Debugger => {}
        ExtOp::Pow
        | ExtOp::Eq
        | ExtOp::NotEq
        | ExtOp::StrictNotEq
        | ExtOp::Gt
        | ExtOp::Ge
        | ExtOp::In
        | ExtOp::InstanceOf => {
            check_reg3(arg0 as u8, b0, b1, max)?;
        }
        ExtOp::BitNot
        | ExtOp::Pos
        | ExtOp::TypeOf
        | ExtOp::ToObject
        | ExtOp::ToPropertyKey
        | ExtOp::CopyDataProps
        | ExtOp::Yield
        | ExtOp::YieldStar
        | ExtOp::Await => {
            check_reg2(arg0 as u8, b0, max)?;
        }
        ExtOp::TypeOfGlobal
        | ExtOp::SetGlobalIc
        | ExtOp::DeclareGlobalVar
        | ExtOp::DeclareGlobalLex => {
            if matches!(op, ExtOp::TypeOfGlobal | ExtOp::SetGlobalIc) {
                check_reg(arg0 as u8, max)?;
            }
            check_index(payload & 0xFFFF, body.atoms.len(), "atom")?;
        }
        ExtOp::DeleteProp | ExtOp::GetSuperProp | ExtOp::GetPrivate | ExtOp::HasPrivate => {
            check_reg2(arg0 as u8, b0, max)?;
            check_index(atom_idx, body.atoms.len(), "atom")?;
        }
        ExtOp::DeleteElem | ExtOp::SetProto | ExtOp::DefineComputedProp => {
            check_reg3(arg0 as u8, b0, b1, max)?;
            if op == ExtOp::DefineComputedProp {
                check_reg(b2, max)?;
            }
        }
        ExtOp::NewClosure => {
            check_reg(arg0 as u8, max)?;
            check_index(payload & 0xFFFF, body.child_chunks.len(), "child chunk")?;
        }
        ExtOp::NewArray | ExtOp::NewArrayWithSpread => {
            check_reg(arg0 as u8, max)?;
            let start = b0;
            let count = payload >> 8;
            check_window(start, count as u16, max)?;
        }
        ExtOp::NewRegExp => {
            check_reg(arg0 as u8, max)?;
            check_index(payload & 0xFFFF, body.consts.len(), "const")?;
            check_index(payload >> 16, body.consts.len(), "const")?;
        }
        ExtOp::Throw | ExtOp::CheckTdz | ExtOp::PushWith | ExtOp::CloseUpvals => {
            check_reg(arg0 as u8, max)?;
        }
        ExtOp::GetIter | ExtOp::ForInStart | ExtOp::IterClose => {
            check_reg2(arg0 as u8, b0, max)?;
        }
        ExtOp::IterNext | ExtOp::ForInNext => {
            check_reg2((arg0 & 0xFF) as u8, (arg0 >> 8) as u8, max)?;
            let delta = sign_extend_24(payload);
            jumps.push((pc, (pc as i64) + 2 + delta));
        }
        ExtOp::DefineDataProp
        | ExtOp::DefineGetter
        | ExtOp::DefineSetter
        | ExtOp::SetSuperProp
        | ExtOp::SetPrivate => {
            check_reg2(b0, b1, max)?;
            check_index(payload >> 16, body.atoms.len(), "atom")?;
        }
        ExtOp::SuperConstruct
        | ExtOp::CallDirectEval
        | ExtOp::DynamicImport
        | ExtOp::CallSpread
        | ExtOp::ConstructSpread => {
            check_reg(arg0 as u8, max)?;
            let start = b0;
            let argc = b1;
            check_window(start, u16::from(argc), max)?;
        }
        ExtOp::CreateClass => {
            check_reg(arg0 as u8, max)?;
            check_index(payload & 0xFFFF, body.child_chunks.len(), "child chunk")?;
            let heritage = payload >> 16;
            if heritage != 0xFFFF {
                check_reg(heritage as u8, max)?;
            }
        }
        ExtOp::GetNewTarget | ExtOp::GetImportMeta | ExtOp::CreateArguments => {
            check_reg(arg0 as u8, max)?;
        }
        ExtOp::RestParams | ExtOp::TemplateConcat => {
            check_reg(arg0 as u8, max)?;
            if op == ExtOp::TemplateConcat {
                check_window(b0, u16::from(b1), max)?;
            }
        }
        ExtOp::JmpIfNullish | ExtOp::JmpIfNotNullish => {
            check_reg(arg0 as u8, max)?;
            let delta = sign_extend_24(payload);
            jumps.push((pc, (pc as i64) + 2 + delta));
        }
    }
    Ok(())
}

fn sign_extend_24(value: u32) -> i64 {
    let raw = (value & 0x00FF_FFFF) as i32;
    i64::from((raw << 8) >> 8)
}

#[inline]
fn verify_instruction(
    body: &ChunkBody,
    pc: usize,
    jumps: &mut SmallVec<[(usize, i64); 8]>,
) -> Result<usize, JsError> {
    let word = body.code[pc];
    let op = decode_op(word);
    let max = body.max_regs;
    let a = decode_a(word);
    let b = decode_b(word);
    let c = decode_c(word);
    match op {
        Opcode::Mov => {
            check_reg2(a, b, max)?;
        }
        Opcode::LoadConst => {
            check_reg(a, max)?;
            check_index(u32::from(decode_bx(word)), body.consts.len(), "const")?;
        }
        Opcode::LoadSmi => check_reg(a, max)?,
        Opcode::LoadPrim => {
            check_reg(a, max)?;
            if decode_bx(word) > PrimKind::This as u16 {
                return Err(invalid("invalid PrimKind immediate"));
            }
        }
        Opcode::Add
        | Opcode::Sub
        | Opcode::Mul
        | Opcode::Div
        | Opcode::Mod
        | Opcode::BitAnd
        | Opcode::BitOr
        | Opcode::BitXor
        | Opcode::Shl
        | Opcode::Shr
        | Opcode::Ushr
        | Opcode::StrictEq
        | Opcode::Lt
        | Opcode::Le => {
            check_reg3(a, b, c, max)?;
        }
        Opcode::AddIntImm => {
            check_reg2(a, b, max)?;
        }
        Opcode::Neg | Opcode::Not => {
            check_reg2(a, decode_bx(word) as u8, max)?;
        }
        Opcode::Jmp => {
            let target = (pc as i64) + 1 + i64::from(decode_sjx(word));
            jumps.push((pc, target));
        }
        Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
            check_reg(a, max)?;
            let target = (pc as i64) + 1 + i64::from(decode_sbx(word));
            jumps.push((pc, target));
        }
        Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
            check_reg2(a, b, max)?;
            let target = (pc as i64) + 1 + i64::from(decode_imm8(word));
            jumps.push((pc, target));
        }
        Opcode::GetPropIc | Opcode::SetPropIc => {
            check_reg2(a, b, max)?;
            check_index(u32::from(c), body.ics.len(), "ic")?;
        }
        Opcode::GetElem | Opcode::SetElem => {
            check_reg3(a, b, c, max)?;
        }
        Opcode::GetGlobalIc => {
            check_reg(a, max)?;
            check_index(u32::from(decode_bx(word)), body.atoms.len(), "atom")?;
        }
        Opcode::GetUpval | Opcode::SetUpval => {
            check_reg(a, max)?;
            check_index(u32::from(decode_bx(word)), body.upvalues.len(), "upvalue")?;
        }
        Opcode::Call => {
            check_window(a, u16::from(b) + 2, max)?;
        }
        Opcode::CallMethodIc => {
            check_window(a, u16::from(b) + 2, max)?;
            check_index(u32::from(c), body.ics.len(), "ic")?;
        }
        Opcode::Construct => {
            check_window(a, u16::from(b) + 1, max)?;
        }
        Opcode::Return => check_reg(a, max)?,
        Opcode::NewObject => {
            check_reg(a, max)?;
            if decode_bx(word) >> 14 > 3 {
                return Err(invalid("invalid NewObject slab class"));
            }
        }
        Opcode::Ext => {
            if pc + 1 >= body.code.len() {
                return Err(invalid("truncated Ext instruction"));
            }
            verify_ext(body, word, body.code[pc + 1], pc, jumps)?;
            return Ok(pc + 2);
        }
    }
    Ok(pc + 1)
}

/// Verifies one compiled chunk's registers, indices, jumps, and handler ranges.
pub fn verify_chunk(body: &ChunkBody) -> Result<(), crate::error::JsError> {
    verify_chunk_inner(body).map_err(JsError::into_inner)
}

#[inline(never)]
fn verify_chunk_inner(body: &ChunkBody) -> Result<(), JsError> {
    if body.max_regs == 0 || body.max_regs > 256 {
        return Err(invalid(format!(
            "invalid max_regs {} (expected 1..=256)",
            body.max_regs
        )));
    }
    if !body.spans.is_empty() && body.spans.len() != body.code.len() {
        return Err(invalid("span table length does not match code length"));
    }
    let mut boundaries: SmallVec<[u64; 4]> = SmallVec::new();
    let words = body.code.len().div_ceil(64) + 1;
    boundaries.resize(words, 0);
    let mut jumps: SmallVec<[(usize, i64); 8]> = SmallVec::new();
    let mut pc = 0usize;
    while pc < body.code.len() {
        boundaries[pc >> 6] |= 1u64 << (pc & 63);
        pc = verify_instruction(body, pc, &mut jumps)?;
    }
    if pc != body.code.len() {
        return Err(invalid("instruction extends past end of code"));
    }
    boundaries[body.code.len() >> 6] |= 1u64 << (body.code.len() & 63);
    let is_boundary = |pc: usize| boundaries[pc >> 6] & (1u64 << (pc & 63)) != 0;
    for (pc, target) in jumps {
        if target < 0 || target >= body.code.len() as i64 {
            return Err(invalid(format!(
                "jump at pc {pc} targets {target} outside code"
            )));
        }
        if !is_boundary(target as usize) {
            return Err(invalid(format!(
                "jump at pc {pc} targets non-instruction boundary {target}"
            )));
        }
    }
    for (index, handler) in body.handlers.iter().enumerate() {
        let start = handler.try_start as usize;
        let end = handler.try_end as usize;
        let handler_pc = handler.handler_pc as usize;
        if start > end || end > body.code.len() {
            return Err(invalid(format!(
                "exception handler {index} range out of bounds"
            )));
        }
        if !is_boundary(start) || !is_boundary(end) {
            return Err(invalid(format!(
                "exception handler {index} range not on instruction boundary"
            )));
        }
        if handler_pc >= body.code.len() || !is_boundary(handler_pc) {
            return Err(invalid(format!(
                "exception handler {index} handler_pc invalid"
            )));
        }
        check_reg(handler.catch_reg, body.max_regs)?;
    }
    for (index, ic) in body.ics.iter().enumerate() {
        if ic.kind() == IcKind::Polymorphic {
            check_index(ic.slot_or_pic, body.pics.len(), "pic")?;
        }
        if index >= 256 {
            return Err(invalid("inline cache table exceeds 8-bit index limit"));
        }
    }
    for pic in &body.pics {
        if pic.len as usize > pic.entries.len() {
            return Err(invalid("pic entry length out of bounds"));
        }
    }
    Ok(())
}
