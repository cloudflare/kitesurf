// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bytecode analysis for the compiler: operands, control flow, loops and liveness.
use std::collections::BTreeMap;

use wind::compiler::bytecode::*;

pub use wind::vm::gale::code::{Arith, len_of};
use wind::vm::gale::engine;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bit {
    And,
    Or,
    Xor,
    Shl,
    Shr,
    Ushr,
}

/// Registers as a bit set. Wide locals past 256 live in memory and are not tracked.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Regs(pub [u64; 4]);
impl Regs {
    pub const ALL: Self = Self([u64::MAX; 4]);
    pub fn has(&self, r: usize) -> bool {
        r < 256 && self.0[r >> 6] >> (r & 63) & 1 != 0
    }
    pub fn add(&mut self, r: usize) {
        if r < 256 {
            self.0[r >> 6] |= 1 << (r & 63);
        }
    }
    pub fn del(&mut self, r: usize) {
        if r < 256 {
            self.0[r >> 6] &= !(1 << (r & 63));
        }
    }
    pub fn join(&mut self, o: &Self) -> bool {
        let old = *self;
        for (a, b) in self.0.iter_mut().zip(&o.0) {
            *a |= b;
        }
        *self != old
    }
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        (0..256).filter(|&r| self.has(r))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Ins {
    pub op: Opcode,
    pub ext: u8,
    pub a: usize,
    pub b: usize,
    pub c: usize,
    pub bx: usize,
    pub word: u32,
    pub payload: u32,
    pub pc: usize,
    pub next: usize,
    /// Jump target, for jumps.
    pub to: usize,
    /// How many registers, from the first parameter on, have the arguments that this reads, as far
    /// as the compiler knows those registers.
    pub kept: usize,
}
fn sext24(raw: u32) -> i64 {
    i64::from(((raw & 0x00FF_FFFF) << 8) as i32 >> 8)
}
pub fn decode(code: &[u32], pc: usize) -> Ins {
    let word = code[pc];
    let op = decode_op(word);
    let len = len_of(op);
    let payload = if len == 2 { code[pc + 1] } else { 0 };
    let next = pc + len;
    let near = matches!(
        op,
        Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse
    );
    let delta = match flow_of(op, decode_a(word)) {
        Flow::Next | Flow::Stop | Flow::Table | Flow::Unknown => 0,
        Flow::Branch if op == Opcode::StepLtJmp => i64::from(decode_imm8(word)),
        Flow::Jump | Flow::Branch if len == 2 => sext24(payload),
        Flow::Jump => i64::from(decode_sjx(word)),
        Flow::Branch if near => i64::from(decode_imm8(word)),
        Flow::Branch => i64::from(decode_sbx(word)),
    };
    let to = if op == Opcode::StepLtJmp {
        (pc as i64 + delta) as usize
    } else {
        (next as i64 + delta) as usize
    };
    Ins {
        op,
        ext: if op == Opcode::Ext { decode_a(word) } else { 0 },
        a: usize::from(decode_a(word)),
        b: usize::from(decode_b(word)),
        c: usize::from(decode_c(word)),
        bx: usize::from(decode_bx(word)),
        word,
        payload,
        pc,
        next,
        to,
        kept: if op == Opcode::KeepArguments {
            usize::from(decode_b(word))
        } else if op == Opcode::Ext
            && decode_a(word) == ExtOp::RestParams as u8
            && (1..REST_MATERIALIZE).contains(&decode_c(word))
        {
            usize::from(decode_c(word))
        } else {
            0
        },
    }
}
pub const fn x(op: ExtOp) -> u8 {
    op as u16 as u8
}
/// How an instruction ends a block.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Flow {
    Next,
    Jump,
    /// Goes to `to` or `next`.
    Branch,
    /// Goes to one of `Code::tables`.
    Table,
    Stop,
    /// An instruction that Wind has and Gale has no code for. The function stays out.
    Unknown,
}
#[allow(
    unreachable_patterns,
    reason = "an instruction that Wind adds costs a function, not the build"
)]
fn flow_of(op: Opcode, ext: u8) -> Flow {
    match op {
        Opcode::Jmp | Opcode::AddIntImmJmp | Opcode::UpdateNumericJmp => Flow::Jump,
        Opcode::JmpIfFalse
        | Opcode::JmpIfTrue
        | Opcode::LtJmpFalse
        | Opcode::LeJmpFalse
        | Opcode::EqJmpFalse
        | Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::StepLtJmp
        | Opcode::CmpJmp
        | Opcode::CmpImmJmp
        | Opcode::CmpPrimJmp
        | Opcode::CmpConstJmp => Flow::Branch,
        Opcode::Switch => Flow::Table,
        Opcode::Return | Opcode::CompileLazy => Flow::Stop,
        Opcode::Invalid => Flow::Unknown,
        Opcode::Mov
        | Opcode::LoadConst
        | Opcode::LoadSmi
        | Opcode::LoadPrim
        | Opcode::Add
        | Opcode::Sub
        | Opcode::Mul
        | Opcode::Div
        | Opcode::Mod
        | Opcode::AddIntImm
        | Opcode::BitAnd
        | Opcode::BitOr
        | Opcode::BitXor
        | Opcode::Shl
        | Opcode::Shr
        | Opcode::Ushr
        | Opcode::Neg
        | Opcode::Not
        | Opcode::StrictEq
        | Opcode::Lt
        | Opcode::Le
        | Opcode::GetPropIc
        | Opcode::SetPropIc
        | Opcode::GetElem
        | Opcode::SetElem
        | Opcode::GetGlobalIc
        | Opcode::GetUpval
        | Opcode::SetUpval
        | Opcode::Call
        | Opcode::CallMethodIc
        | Opcode::Construct
        | Opcode::NewObject
        | Opcode::BitAndImm
        | Opcode::BitOrImm
        | Opcode::BitXorImm
        | Opcode::ShlImm
        | Opcode::ShrImm
        | Opcode::UshrImm
        | Opcode::MulImm
        | Opcode::UpdateNumeric
        | Opcode::GetElemRef
        | Opcode::DefinePropIc
        | Opcode::LoadPrims
        | Opcode::GetElemAt
        | Opcode::SetElemAt
        | Opcode::AddWrap
        | Opcode::GetGlobalSlot
        | Opcode::SetGlobalSlot
        | Opcode::KeepArguments
        | Opcode::ApplyArguments
        | Opcode::BinaryConst => Flow::Next,
        Opcode::Ext => match ExtOp::from_byte(ext) {
            None => Flow::Unknown,
            Some(ext) => match ext {
                ExtOp::ForInNext
                | ExtOp::JmpIfNullish
                | ExtOp::JmpIfNotNullish
                | ExtOp::IterOpen
                | ExtOp::IterStep
                | ExtOp::IterStepPair
                | ExtOp::IterSkipClose
                | ExtOp::AsyncIterOpen
                | ExtOp::AsyncIterStep
                | ExtOp::UnpackArray => Flow::Branch,
                ExtOp::Throw => Flow::Stop,
                ExtOp::Nop
                | ExtOp::Pow
                | ExtOp::BitNot
                | ExtOp::Pos
                | ExtOp::TypeOf
                | ExtOp::TypeOfGlobal
                | ExtOp::Eq
                | ExtOp::NotEq
                | ExtOp::StrictNotEq
                | ExtOp::Gt
                | ExtOp::Ge
                | ExtOp::In
                | ExtOp::InstanceOf
                | ExtOp::DeleteProp
                | ExtOp::DeleteElem
                | ExtOp::SetGlobalIc
                | ExtOp::DeclareGlobalVar
                | ExtOp::DeclareGlobalLex
                | ExtOp::NewClosure
                | ExtOp::NewArray
                | ExtOp::NewArrayWithSpread
                | ExtOp::NewConstArray
                | ExtOp::NewRegExp
                | ExtOp::CheckTdz
                | ExtOp::CloseUpvals
                | ExtOp::ForInStart
                | ExtOp::DefineDataProp
                | ExtOp::DefineGetter
                | ExtOp::DefineSetter
                | ExtOp::DefineComputedProp
                | ExtOp::SetProto
                | ExtOp::CopyDataProps
                | ExtOp::CreateClass
                | ExtOp::DefineClass
                | ExtOp::AddJoin
                | ExtOp::ToAddPrim
                | ExtOp::MulMod
                | ExtOp::AppendLocal
                | ExtOp::SealTail
                | ExtOp::GetSuperProp
                | ExtOp::SetHomeObject
                | ExtOp::SuperConstruct
                | ExtOp::InitFields
                | ExtOp::CallSpread
                | ExtOp::ConstructSpread
                | ExtOp::CallDirectEval
                | ExtOp::PushScope
                | ExtOp::FindScope
                | ExtOp::Yield
                | ExtOp::YieldStar
                | ExtOp::Await
                | ExtOp::GetNewTarget
                | ExtOp::GetImportMeta
                | ExtOp::DynamicImport
                | ExtOp::CreateArguments
                | ExtOp::GetArgumentsLength
                | ExtOp::GetArgument
                | ExtOp::RestParams
                | ExtOp::Debugger
                | ExtOp::ToPropertyKey
                | ExtOp::ToObject
                | ExtOp::TemplateConcat
                | ExtOp::GetWideLocal
                | ExtOp::SetWideLocal
                | ExtOp::GetSuperBase
                | ExtOp::GetSuperElem
                | ExtOp::SetSuperElem
                | ExtOp::CreatePrivateKey
                | ExtOp::GetPrivateKey
                | ExtOp::SetPrivateKey
                | ExtOp::HasPrivateKey
                | ExtOp::DefinePrivateKey
                | ExtOp::ScopeGet
                | ExtOp::ScopeSet
                | ExtOp::ScopeThis
                | ExtOp::ScopeDelete
                | ExtOp::GlobalDelete
                | ExtOp::VariableScope
                | ExtOp::CheckObject
                | ExtOp::GetTemplate
                | ExtOp::LoadConstWide
                | ExtOp::NewRegExpRegs => Flow::Next,
                _ => Flow::Unknown,
            },
        },
        _ => Flow::Unknown,
    }
}
impl Ins {
    pub fn is(&self, op: ExtOp) -> bool {
        self.op == Opcode::Ext && self.ext == x(op)
    }
    pub fn flow(&self) -> Flow {
        flow_of(self.op, self.ext)
    }
    /// Whether a call has `this` in its window. Else it is `undefined`, and the register holds
    /// something from before.
    pub fn has_receiver(&self) -> bool {
        self.op != Opcode::Call || self.c != usize::from(NO_RECEIVER)
    }
    /// How a compare-and-jump compares, and which result jumps.
    pub fn test(&self) -> (CompareTest, bool) {
        (
            CompareTest::from_payload(self.payload).unwrap_or(CompareTest::StrictEq),
            self.payload & JUMP_WHEN_TRUE != 0,
        )
    }
    /// Registers read, and registers written. A register that is written only sometimes counts as
    /// read too. `None` for instructions the compiler leaves to the interpreter.
    #[allow(unreachable_patterns, reason = "see `flow_of`")]
    pub fn operands(&self) -> Option<(Vec<usize>, Vec<usize>)> {
        let (a, b, c, bx) = (self.a, self.b, self.c, self.bx);
        let p = |i: u32| (self.payload >> (8 * i) & 255) as usize;
        Some(match self.op {
            Opcode::Mov | Opcode::Neg | Opcode::Not => (vec![bx], vec![a]),
            Opcode::LoadConst
            | Opcode::LoadSmi
            | Opcode::GetGlobalIc
            | Opcode::GetUpval
            | Opcode::NewObject => (vec![], vec![a]),
            Opcode::LoadPrim => (if bx == 5 { vec![0] } else { vec![] }, vec![a]),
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
            | Opcode::Le
            | Opcode::GetElem => (vec![b, c], vec![a]),
            Opcode::AddIntImm
            | Opcode::UpdateNumeric
            | Opcode::AddIntImmJmp
            | Opcode::UpdateNumericJmp
            | Opcode::MulImm
            | Opcode::BinaryConst
            | Opcode::GetPropIc
            | Opcode::BitAndImm
            | Opcode::BitOrImm
            | Opcode::BitXorImm
            | Opcode::ShlImm
            | Opcode::ShrImm
            | Opcode::UshrImm => (vec![b], vec![a]),
            Opcode::StepLtJmp => (vec![a, b], vec![a]),
            Opcode::Jmp => (vec![], vec![]),
            Opcode::JmpIfFalse
            | Opcode::JmpIfTrue
            | Opcode::LtJmpFalseImm
            | Opcode::LeJmpFalseImm
            | Opcode::EqJmpFalseImm
            | Opcode::SetUpval
            | Opcode::CmpConstJmp
            | Opcode::Switch => (vec![a], vec![]),
            Opcode::Return if c == usize::from(RETURN_ITER_RESULT) => (vec![a, b], vec![]),
            Opcode::Return if bx == usize::from(RETURN_UNDEFINED) => (vec![], vec![]),
            Opcode::Return => (vec![a], vec![]),
            Opcode::LoadPrims => (vec![], (a..a + b).collect()),
            Opcode::AddWrap => (vec![b, c], vec![a]),
            // The register with the index takes its step afterwards, or holds the converted key.
            Opcode::GetElemAt | Opcode::GetElemRef => (vec![b, c], vec![a, c]),
            Opcode::SetElemAt => (vec![a, b, c], vec![b]),
            Opcode::LtJmpFalse
            | Opcode::LeJmpFalse
            | Opcode::EqJmpFalse
            | Opcode::SetPropIc
            | Opcode::DefinePropIc => (vec![a, b], vec![]),
            Opcode::CmpJmp => (vec![a, b], vec![]),
            Opcode::CmpImmJmp | Opcode::CmpPrimJmp => (vec![a], vec![]),
            Opcode::SetElem => (vec![a, b, c], vec![]),
            // The call itself fills in the receiver `undefined`.
            Opcode::Call if c == usize::from(NO_RECEIVER) => (
                core::iter::once(a).chain(a + 2..=a + 1 + b).collect(),
                vec![a],
            ),
            Opcode::Call => ((a..=a + 1 + b).collect(), vec![a]),
            Opcode::CallMethodIc => ((a + 1..=a + 1 + b).collect(), vec![a]),
            Opcode::Construct => ((a..=a + b).collect(), vec![a]),
            Opcode::KeepArguments => ((1..=self.kept).collect(), vec![a]),
            // The object is never made, see `GetArgument`.
            Opcode::ApplyArguments => (
                (1..=self.kept).chain([b, a, a + 1, a + 2]).collect(),
                vec![a],
            ),
            Opcode::Ext => {
                let r = bx & 255;
                match ExtOp::from_byte(self.ext)? {
                    ExtOp::Nop | ExtOp::Debugger | ExtOp::SealTail | ExtOp::CloseUpvals => {
                        (vec![], vec![])
                    }
                    ExtOp::InitFields => (vec![0], vec![]),
                    ExtOp::Pow
                    | ExtOp::Eq
                    | ExtOp::NotEq
                    | ExtOp::StrictNotEq
                    | ExtOp::Gt
                    | ExtOp::Ge
                    | ExtOp::In
                    | ExtOp::InstanceOf
                    | ExtOp::DeleteElem => (vec![p(0), p(1)], vec![r]),
                    ExtOp::MulMod => (vec![p(0), p(1), p(2)], vec![r]),
                    ExtOp::BitNot
                    | ExtOp::Pos
                    | ExtOp::TypeOf
                    | ExtOp::ToAddPrim
                    | ExtOp::ToPropertyKey
                    | ExtOp::ToObject
                    | ExtOp::DeleteProp
                    | ExtOp::GetSuperProp => (vec![p(0)], vec![r]),
                    ExtOp::TypeOfGlobal
                    | ExtOp::NewClosure
                    | ExtOp::NewConstArray
                    | ExtOp::GetSuperBase
                    | ExtOp::CreatePrivateKey
                    | ExtOp::GetTemplate
                    | ExtOp::LoadConstWide
                    | ExtOp::GetWideLocal => (vec![], vec![r]),
                    ExtOp::NewRegExp => match (bx >> 8) as u8 {
                        REGEXP_REPLACE_LIT => (vec![r, r + 1, r + 3], vec![r]),
                        REGEXP_TEST_LIT => (vec![r + 2], vec![r]),
                        _ => (vec![], vec![r]),
                    },
                    ExtOp::AppendLocal => (vec![r, p(0)], vec![r]),
                    ExtOp::SetGlobalIc
                    | ExtOp::Throw
                    | ExtOp::CheckTdz
                    | ExtOp::CheckObject
                    | ExtOp::JmpIfNullish
                    | ExtOp::JmpIfNotNullish
                    | ExtOp::SetWideLocal => (vec![r], vec![]),
                    ExtOp::NewArray | ExtOp::NewArrayWithSpread => {
                        ((p(0)..p(0) + p(1)).collect(), vec![r])
                    }
                    // `f`, `this` and the arguments, or an array of them.
                    ExtOp::CallSpread | ExtOp::ConstructSpread => {
                        let mut uses = vec![r];
                        if self.is(ExtOp::CallSpread) {
                            uses.push(r + 1);
                        }
                        let mut defs = vec![r];
                        match p(2) as u8 {
                            1 => uses.push(p(0)),
                            SPREAD_REST_MODE => {
                                let rest_reg = bx >> 8;
                                uses.push(rest_reg);
                                uses.extend(p(0)..p(0) + p(1));
                                uses.extend(p(3) + 1..=self.kept);
                                defs.push(rest_reg);
                            }
                            SPREAD_TAIL_MODE => uses.extend(p(0)..=p(0) + p(1)),
                            _ => uses.extend(p(0)..p(0) + p(1)),
                        }
                        (uses, defs)
                    }
                    ExtOp::CreateClass | ExtOp::DefineClass => match self.payload >> 16 {
                        0xFFFF => (vec![], vec![r]),
                        parent => (vec![parent as usize & 255], vec![r]),
                    },
                    ExtOp::SetHomeObject => (vec![r, p(0)], vec![]),
                    // It keeps the name that it made of an object, for a write to the same place.
                    ExtOp::GetSuperElem => (vec![p(0), p(1), p(2)], vec![r, p(1)]),
                    ExtOp::SetSuperElem => (vec![r, p(0), p(1), p(2)], vec![]),
                    ExtOp::HasPrivateKey if p(3) == usize::from(engine::HAS_THROUGH_CACHE) => {
                        (vec![p(0)], vec![r])
                    }
                    ExtOp::GetPrivateKey | ExtOp::HasPrivateKey => (vec![p(0), p(1)], vec![r]),
                    ExtOp::SetPrivateKey | ExtOp::DefinePrivateKey => {
                        (vec![p(0), p(1), p(2)], vec![])
                    }
                    ExtOp::NewRegExpRegs => (vec![bx >> 8, p(0)], vec![r]),
                    ExtOp::TemplateConcat | ExtOp::AddJoin => {
                        ((p(0)..p(0) + p(1)).collect(), vec![r])
                    }
                    ExtOp::ForInStart => (vec![p(0)], vec![r]),
                    ExtOp::ForInNext => (vec![bx >> 8], vec![r]),
                    ExtOp::UnpackArray => {
                        let dst = bx >> 8;
                        let count = (self.payload >> 24) as usize;
                        let mut uses = vec![r];
                        uses.extend(dst..dst + count);
                        (uses, (dst..dst + count).collect())
                    }
                    ExtOp::DefineDataProp | ExtOp::DefineGetter | ExtOp::DefineSetter => {
                        (vec![p(0), p(1)], vec![])
                    }
                    ExtOp::DefineComputedProp => (vec![p(0), p(1), p(2)], vec![]),
                    ExtOp::CopyDataProps => {
                        let mode = (bx >> 8) as u8;
                        let mut uses = if mode == 0 { vec![r, p(0)] } else { vec![p(0)] };
                        if p(1) != 0 {
                            uses.push(p(1));
                        }
                        let defs = if mode == 0 { vec![] } else { vec![r] };
                        (uses, defs)
                    }
                    ExtOp::SetProto => (vec![p(0), p(1)], vec![r]),
                    // The registers from `iter` on hold the iterator, its method and whether it is
                    // done.
                    ExtOp::IterOpen | ExtOp::AsyncIterOpen => {
                        let iter = bx >> 8;
                        if self.is(ExtOp::IterOpen) && self.payload >> 24 == 4 {
                            let mut uses = vec![r, iter, iter + 1];
                            uses.extend(1..=self.kept);
                            (uses, vec![r, iter, iter + 1])
                        } else {
                            (vec![r, iter, iter + 1], vec![iter, iter + 1])
                        }
                    }
                    ExtOp::IterStep | ExtOp::AsyncIterStep => {
                        let iter = bx >> 8;
                        (vec![iter, iter + 1, iter + 2, r], vec![r, iter, iter + 2])
                    }
                    // The same for two registers, and nothing changes when there is no pair.
                    ExtOp::IterStepPair => {
                        let iter = bx >> 8;
                        (
                            vec![iter, iter + 1, iter + 2, r, r + 1],
                            vec![r, r + 1, iter, iter + 2],
                        )
                    }
                    ExtOp::IterSkipClose => {
                        let iter = bx >> 8;
                        (vec![iter, iter + 1], vec![iter])
                    }
                    ExtOp::GetArgumentsLength => {
                        let list_reg = bx >> 8;
                        (
                            if list_reg != 0 {
                                vec![list_reg]
                            } else {
                                vec![]
                            },
                            vec![r],
                        )
                    }
                    ExtOp::CreateArguments => ((1..=self.kept).collect(), vec![r]),
                    ExtOp::RestParams if (bx >> 8) as u8 == REST_LENGTH_ONLY => (vec![], vec![r]),
                    ExtOp::RestParams if (bx >> 8) as u8 == REST_MATERIALIZE => {
                        let mut uses = vec![r];
                        uses.extend(self.payload as usize + 1..=self.kept);
                        (uses, vec![r])
                    }
                    ExtOp::RestParams if (bx >> 8) != 0 => {
                        ((self.payload as usize + 1..=self.kept).collect(), vec![r])
                    }
                    // Beside the object, it reads that.
                    ExtOp::RestParams if self.payload & 1 << 31 != 0 => (vec![p(1)], vec![r]),
                    ExtOp::RestParams => {
                        ((self.payload as usize + 1..=self.kept).collect(), vec![r])
                    }
                    // Compiled code leaves for the interpreter before that makes the object, so
                    // the register for it never changes.
                    ExtOp::GetArgument => {
                        let mut uses: Vec<usize> = (1..=self.kept).collect();
                        uses.push(bx >> 8);
                        if self.payload & engine::ARGUMENT_CONSTANT == 0 {
                            uses.push(p(0));
                        }
                        let defs = if self.payload & engine::ARGUMENT_REST != 0 {
                            vec![r, bx >> 8]
                        } else {
                            vec![r]
                        };
                        (uses, defs)
                    }
                    _ => return None,
                }
            }
            _ => return None,
        })
    }
    /// Call windows overlap the caller's registers above `a`, which hold garbage afterwards.
    pub fn clobbers_above(&self) -> Option<usize> {
        if matches!(
            self.op,
            Opcode::Call | Opcode::CallMethodIc | Opcode::Construct | Opcode::ApplyArguments
        ) {
            return Some(self.a);
        }
        if self.is(ExtOp::CallSpread)
            || self.is(ExtOp::ConstructSpread)
            || (self.is(ExtOp::NewRegExp) && (self.bx >> 8) != 0)
        {
            return Some(self.bx & 255);
        }
        None
    }
}

#[derive(Clone, Debug)]
pub struct Loop {
    pub assigned: Regs,
    /// The body calls, allocates or changes shapes, so nothing known about the heap survives the
    /// back edge.
    pub effects: bool,
    /// The body can allocate or run other code, so its back edge checks the heap.
    pub allocs: bool,
    pub calls: bool,
    /// Rank of the last block inside.
    pub last: usize,
}
/// One function, ready to compile.
#[derive(Clone, Debug)]
pub struct Code {
    pub ins: BTreeMap<usize, Ins>,
    /// Where each slot of a `Switch` goes, and last where a value without a case goes.
    pub tables: BTreeMap<usize, Vec<usize>>,
    /// Reachable block starts in reverse post-order.
    pub order: Vec<usize>,
    pub rank: BTreeMap<usize, usize>,
    pub loops: BTreeMap<usize, Loop>,
    pub live: BTreeMap<usize, Regs>,
    /// Registers that inner functions capture. They stay in memory.
    pub captured: Regs,
    /// Whether it asks how many arguments it got.
    pub counts: bool,
    /// How many registers keep arguments for `arguments[i]`, or zero without that.
    pub kept: usize,
    /// It starts by making an object or an array of the arguments. Until then, those without a
    /// parameter are in the registers of its variables.
    pub collects: bool,
    pub wide: Vec<u32>,
    pub has_handlers: bool,
}

/// Turns what is live after an instruction into what is live before it.
fn live_before(i: &Ins, handlers: &[(u32, u32, Regs)], set: &mut Regs) {
    let Some((uses, defs)) = i.operands() else {
        *set = Regs::ALL;
        return;
    };
    if let Some(a) = i.clobbers_above() {
        (a..256).for_each(|r| set.del(r));
    }
    // The branch that leaves a for...in keeps the old value.
    if i.flow() != Flow::Branch {
        defs.into_iter().for_each(|r| set.del(r));
    }
    uses.into_iter().for_each(|r| set.add(r));
    for (from, to, regs) in handlers {
        if (*from..*to).contains(&(i.pc as u32)) {
            set.join(regs);
        }
    }
}

pub fn analyze(body: &ChunkBody, children: &[Vec<UpvalueDesc>]) -> Result<Code, String> {
    let code = &body.code;
    let mut ins = BTreeMap::new();
    let mut tables: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    let mut leaders = vec![0];
    let mut work = vec![0];
    while let Some(mut pc) = work.pop() {
        while pc < code.len() && !ins.contains_key(&pc) {
            let i = decode(code, pc);
            ins.insert(pc, i);
            match i.flow() {
                Flow::Next => pc = i.next,
                Flow::Jump => {
                    leaders.push(i.to);
                    work.push(i.to);
                    break;
                }
                Flow::Branch => {
                    leaders.extend([i.to, i.next]);
                    work.extend([i.to, i.next]);
                    if i.is(ExtOp::IterStep)
                        && i.payload & wind::compiler::bytecode::ITER_STEP_SKIP_DONE != 0
                    {
                        leaders.push(i.to + 1);
                        work.push(i.to + 1);
                    }
                    break;
                }
                Flow::Table => {
                    let end = if i.payload == wind::compiler::bytecode::TYPEOF_SWITCH_TABLE {
                        i.next + i.bx
                    } else {
                        i.next + i.bx + 1
                    };
                    let jumps = i.next..=end;
                    let to: Vec<usize> = jumps.map(|at| decode(code, at).to).collect();
                    leaders.extend(&to);
                    work.extend(&to);
                    tables.insert(pc, to);
                    break;
                }
                Flow::Stop | Flow::Unknown => break,
            }
        }
    }
    let kept = ins.values().map(|i| i.kept).max().unwrap_or(0);
    let params = usize::from(body.param_count);
    let rest_mode = |i: &Ins| (i.bx >> 8) as u8;
    let is_spread_rest = |i: &Ins| {
        (i.is(ExtOp::CallSpread) || i.is(ExtOp::ConstructSpread))
            && ((i.payload >> 16) as u8) == SPREAD_REST_MODE
    };
    let is_kept_iter = |i: &Ins| i.is(ExtOp::IterOpen) && i.payload >> 24 == 4;
    let makes = |i: &Ins| {
        i.is(ExtOp::CreateArguments)
            || (i.is(ExtOp::RestParams)
                && rest_mode(i) != REST_LENGTH_ONLY
                && rest_mode(i) != REST_MATERIALIZE)
    };
    for i in ins.values_mut() {
        if i.is(ExtOp::GetArgument) {
            i.kept = if i.payload & engine::ARGUMENT_REST != 0 {
                kept.max(params)
            } else {
                kept
            };
        } else if i.op == Opcode::ApplyArguments {
            i.kept = kept;
        } else if is_spread_rest(i)
            || is_kept_iter(i)
            || (i.is(ExtOp::RestParams) && rest_mode(i) == REST_MATERIALIZE)
        {
            i.kept = kept.max(params);
        } else if makes(i) {
            i.kept = if i.is(ExtOp::RestParams) && rest_mode(i) != 0 {
                kept.max(params)
            } else {
                params
            };
        }
    }
    let collects = ins.values().any(|i| {
        makes(i)
            || is_spread_rest(i)
            || is_kept_iter(i)
            || (i.is(ExtOp::RestParams) && rest_mode(i) == REST_MATERIALIZE)
    });
    // Nothing may write to a variable before its register has given up the argument.
    let mut first = ins
        .values()
        .skip_while(|i| makes(i) || i.is(ExtOp::GetArgumentsLength));
    if collects
        && first.any(|i| {
            makes(i)
                && (!i.is(ExtOp::RestParams) || (i.payload & 1 << 31 == 0 && rest_mode(i) == 0))
        })
    {
        return Err("arguments are collected late".into());
    }
    let counts = kept > 0
        || collects
        || ins.values().any(|i| {
            i.is(ExtOp::GetArgumentsLength)
                || i.is(ExtOp::RestParams)
                || (i.is(ExtOp::GetArgument) && i.payload & engine::ARGUMENT_REST != 0)
                || is_spread_rest(i)
                || is_kept_iter(i)
        });
    leaders.sort_unstable();
    leaders.dedup();
    let succ = |start: usize| -> Vec<usize> {
        let mut pc = start;
        loop {
            let Some(i) = ins.get(&pc) else { return vec![] };
            match i.flow() {
                Flow::Next => {
                    pc = i.next;
                    if leaders.binary_search(&pc).is_ok() {
                        return vec![pc];
                    }
                }
                Flow::Jump => return vec![i.to],
                Flow::Branch => {
                    if i.is(ExtOp::IterStep)
                        && i.payload & wind::compiler::bytecode::ITER_STEP_SKIP_DONE != 0
                    {
                        return vec![i.next, i.to, i.to + 1];
                    }
                    return vec![i.next, i.to];
                }
                Flow::Table => {
                    let mut to = tables[&pc].clone();
                    to.sort_unstable();
                    to.dedup();
                    return to;
                }
                Flow::Stop | Flow::Unknown => return vec![],
            }
        }
    };
    // Depth-first order without recursion; blocks can number thousands.
    let mut post = Vec::new();
    let mut seen = std::collections::HashSet::from([0]);
    let mut stack = vec![(0, succ(0))];
    while let Some((at, next)) = stack.last_mut() {
        if let Some(n) = next.pop() {
            if seen.insert(n) {
                stack.push((n, succ(n)));
            }
        } else {
            post.push(*at);
            stack.pop();
        }
    }
    post.reverse();
    let order = post;
    let rank: BTreeMap<usize, usize> = order.iter().enumerate().map(|(i, &b)| (b, i)).collect();
    let mut preds: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for &b in &order {
        for s in succ(b) {
            preds.entry(s).or_default().push(b);
        }
    }
    let block_ins = |start: usize| -> Vec<Ins> {
        let mut out = Vec::new();
        let mut pc = start;
        while let Some(i) = ins.get(&pc) {
            out.push(*i);
            if i.flow() != Flow::Next || leaders.binary_search(&i.next).is_ok() {
                break;
            }
            pc = i.next;
        }
        out
    };
    let mut loops = BTreeMap::new();
    for &h in &order {
        let back: Vec<usize> = preds.get(&h).map_or(vec![], |p| {
            p.iter().copied().filter(|p| rank[p] >= rank[&h]).collect()
        });
        if back.is_empty() {
            continue;
        }
        let mut inside = std::collections::HashSet::from([h]);
        let mut work = back;
        while let Some(b) = work.pop() {
            if rank[&b] < rank[&h] {
                return Err("irreducible loop".into());
            }
            if inside.insert(b) {
                work.extend(preds.get(&b).into_iter().flatten().copied());
            }
        }
        let mut l = Loop {
            assigned: Regs::default(),
            effects: false,
            allocs: false,
            calls: false,
            last: inside.iter().map(|b| rank[b]).max().unwrap_or(0),
        };
        for &b in &inside {
            for i in block_ins(b) {
                for d in i.operands().map_or(vec![], |(_, defs)| defs) {
                    l.assigned.add(d);
                }
                if let Some(a) = i.clobbers_above() {
                    (a..256).for_each(|r| l.assigned.add(r));
                    l.calls = true;
                }
                l.effects |= !matches!(
                    i.op,
                    Opcode::Mov
                        | Opcode::LoadConst
                        | Opcode::LoadSmi
                        | Opcode::LoadPrim
                        | Opcode::GetPropIc
                        | Opcode::GetGlobalIc
                        | Opcode::StrictEq
                        | Opcode::Lt
                        | Opcode::Le
                        | Opcode::Jmp
                        | Opcode::JmpIfFalse
                        | Opcode::JmpIfTrue
                        | Opcode::LtJmpFalse
                        | Opcode::LeJmpFalse
                        | Opcode::EqJmpFalse
                        | Opcode::LtJmpFalseImm
                        | Opcode::LeJmpFalseImm
                        | Opcode::EqJmpFalseImm
                        | Opcode::CmpJmp
                        | Opcode::CmpImmJmp
                        | Opcode::CmpPrimJmp
                        | Opcode::CmpConstJmp
                        | Opcode::Switch
                        | Opcode::LoadPrims
                        | Opcode::AddWrap
                        | Opcode::GetElemAt
                        | Opcode::Return
                        | Opcode::AddIntImm
                        | Opcode::AddIntImmJmp
                        | Opcode::UpdateNumeric
                        | Opcode::UpdateNumericJmp
                        | Opcode::StepLtJmp
                        | Opcode::BitAnd
                        | Opcode::BitOr
                        | Opcode::BitXor
                        | Opcode::Shl
                        | Opcode::Shr
                        | Opcode::Ushr
                        | Opcode::BitAndImm
                        | Opcode::BitOrImm
                        | Opcode::BitXorImm
                        | Opcode::ShlImm
                        | Opcode::ShrImm
                        | Opcode::UshrImm
                        | Opcode::Add
                        | Opcode::Sub
                        | Opcode::Mul
                        | Opcode::Div
                        | Opcode::Mod
                        | Opcode::BinaryConst
                        | Opcode::Not
                        | Opcode::Neg
                        | Opcode::GetUpval
                        | Opcode::GetElem
                        | Opcode::GetElemRef
                ) && !i.is(ExtOp::StrictNotEq)
                    && !i.is(ExtOp::TypeOf)
                    && !i.is(ExtOp::GetArgument)
                    && !i.is(ExtOp::CheckTdz)
                    && !i.is(ExtOp::BitNot)
                    && !i.is(ExtOp::GetArgumentsLength);
                l.allocs |= !matches!(
                    i.op,
                    Opcode::Mov
                        | Opcode::LoadConst
                        | Opcode::LoadSmi
                        | Opcode::LoadPrim
                        | Opcode::Add
                        | Opcode::Sub
                        | Opcode::Mul
                        | Opcode::Div
                        | Opcode::Mod
                        | Opcode::AddIntImm
                        | Opcode::BitAnd
                        | Opcode::BitOr
                        | Opcode::BitXor
                        | Opcode::Shl
                        | Opcode::Shr
                        | Opcode::Ushr
                        | Opcode::Neg
                        | Opcode::Not
                        | Opcode::StrictEq
                        | Opcode::Lt
                        | Opcode::Le
                        | Opcode::Jmp
                        | Opcode::JmpIfFalse
                        | Opcode::JmpIfTrue
                        | Opcode::LtJmpFalse
                        | Opcode::LeJmpFalse
                        | Opcode::EqJmpFalse
                        | Opcode::LtJmpFalseImm
                        | Opcode::LeJmpFalseImm
                        | Opcode::EqJmpFalseImm
                        | Opcode::GetPropIc
                        | Opcode::GetElem
                        | Opcode::GetElemRef
                        | Opcode::GetElemAt
                        | Opcode::SetElem
                        | Opcode::SetElemAt
                        | Opcode::GetGlobalIc
                        | Opcode::GetUpval
                        | Opcode::Return
                        | Opcode::BitAndImm
                        | Opcode::BitOrImm
                        | Opcode::BitXorImm
                        | Opcode::ShlImm
                        | Opcode::ShrImm
                        | Opcode::UshrImm
                        | Opcode::MulImm
                        | Opcode::BinaryConst
                        | Opcode::AddIntImmJmp
                        | Opcode::UpdateNumeric
                        | Opcode::UpdateNumericJmp
                        | Opcode::StepLtJmp
                        | Opcode::CmpJmp
                        | Opcode::CmpImmJmp
                        | Opcode::CmpPrimJmp
                        | Opcode::CmpConstJmp
                        | Opcode::Switch
                        | Opcode::LoadPrims
                        | Opcode::AddWrap
                ) && !i.is(ExtOp::StrictNotEq)
                    && !i.is(ExtOp::TypeOf)
                    && !i.is(ExtOp::GetArgument)
                    && !i.is(ExtOp::CheckTdz)
                    && !i.is(ExtOp::BitNot)
                    && !i.is(ExtOp::GetArgumentsLength);
            }
        }
        l.allocs |= l.calls;
        loops.insert(h, l);
    }
    let mut captured = Regs::default();
    let mut wide = Vec::new();
    for up in children.iter().flatten().filter(|u| u.is_local) {
        captured.add(usize::from(up.index));
    }
    // `arguments[0] = x` can change the first parameter, and the other way round.
    if ins
        .values()
        .any(|i| i.is(ExtOp::CreateArguments) && i.payload & 1 != 0)
    {
        (1..=params).for_each(|r| captured.add(r));
    }
    for i in ins.values() {
        if i.is(ExtOp::GetWideLocal) || i.is(ExtOp::SetWideLocal) {
            wide.push(i.payload);
        }
    }
    wide.sort_unstable();
    wide.dedup();
    // Liveness, backwards to a fixed point. Handlers read registers that only the exception edge
    // carries.
    let mut live: BTreeMap<usize, Regs> = BTreeMap::new();
    let mut handler_live: Vec<(u32, u32, Regs)> = Vec::new();
    if !body.handlers().is_empty() {
        // Everything a handler could want: exact liveness would need its blocks, which stay in the
        // interpreter.
        for h in body.handlers() {
            handler_live.push((h.try_start, h.try_end, Regs::ALL));
        }
    }
    loop {
        let mut changed = false;
        for &b in order.iter().rev() {
            let list = block_ins(b);
            let mut set = Regs::default();
            for s in succ(b) {
                if let Some(l) = live.get(&s) {
                    set.join(l);
                }
            }
            for i in list.iter().rev() {
                live_before(i, &handler_live, &mut set);
                let entry = live.entry(i.pc).or_default();
                changed |= *entry != set;
                *entry = set;
            }
        }
        if !changed {
            break;
        }
    }
    if collects {
        // The variables have no values yet, and their registers still hold arguments.
        let mut exist = Regs::default();
        (0..=params).for_each(|r| exist.add(r));
        for i in ins.values() {
            if !makes(i) && !i.is(ExtOp::GetArgumentsLength) {
                break;
            }
            if let Some(live) = live.get_mut(&i.pc) {
                live.0
                    .iter_mut()
                    .zip(exist.0)
                    .for_each(|(live, exist)| *live &= exist);
            }
            let made = i.operands().map_or(vec![], |(_, defs)| defs);
            made.into_iter().for_each(|r| exist.add(r));
        }
    }
    Ok(Code {
        ins,
        tables,
        order,
        rank,
        loops,
        live,
        captured,
        counts,
        kept,
        collects,
        wide,
        has_handlers: !body.handlers().is_empty(),
    })
}
impl Code {
    /// The registers of a frame. Whoever collects its arguments, or keeps them, has room for a few
    /// of them even if it has hardly any variables.
    pub fn registers(&self, body: &ChunkBody) -> u16 {
        const LEAST: u16 = 10;
        if self.collects || self.kept > 0 {
            body.max_regs.max(body.param_count + 2).max(LEAST)
        } else {
            body.max_regs
        }
    }
    /// The most arguments that its registers have room for.
    pub fn most(&self, body: &ChunkBody) -> u16 {
        match self.kept {
            0 if self.collects => self.registers(body) - 1,
            0 => u16::MAX,
            kept => kept as u16,
        }
    }
    /// Registers the interpreter needs to continue at `pc`.
    pub fn live_at(&self, pc: usize) -> Regs {
        let mut l = self.live.get(&pc).copied().unwrap_or(Regs::ALL);
        for (a, c) in l.0.iter_mut().zip(&self.captured.0) {
            *a &= !c;
        }
        l
    }
}
