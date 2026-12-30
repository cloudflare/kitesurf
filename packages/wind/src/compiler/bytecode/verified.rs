// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Verified bytecode wrapper that only the bytecode verifier can construct.
//! Keeps the inner `ChunkBody` private so unverified bytecode cannot enter the arena.

use core::ops::Deref;

use crate::atom::Atom;
use crate::compiler::bytecode::decode::instruction_words;
use crate::compiler::bytecode::{
    ChunkBody, ChunkFlags, ExtOp, IcKind, InlineCache, Opcode, PicTable, decode_a, decode_bx,
    decode_op, encode_abx,
};
use crate::compiler::verify::{verify_chunk, verify_chunk_inner};
use crate::error::{JsError, Span};
use crate::parser::PError;
use crate::value::{ShapeId, Value};
use crate::vm::GlobalBinding;

#[cold]
#[optimize(size)]
fn pic_table_valid(table: &PicTable) -> bool {
    crate::compiler::verify::verify_pic_table(table).is_ok()
}

/// Bytecode payload accepted by the verifier; its inner body stays private to this module.
/// Transparent layout keeps resident chunk pointers and sizes identical to `ChunkBody`.
#[repr(transparent)]
#[derive(Clone, Debug)]
pub struct VerifiedChunkBody(ChunkBody);

impl Deref for VerifiedChunkBody {
    type Target = ChunkBody;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl VerifiedChunkBody {
    /// Verifies `body` and its span index before wrapping it as runnable bytecode.
    /// Rejects invalid bodies so unverified instructions cannot enter the chunk arena.
    pub fn verify(body: ChunkBody) -> Result<Self, JsError> {
        verify_chunk(&body)?;
        Ok(Self(body))
    }

    /// Verifies compiler-built `body`, skipping release span-index rechecks.
    /// Used on compiler paths whose span tables were just packed in-process.
    #[inline]
    pub(crate) fn verify_inner(body: ChunkBody) -> Result<Self, PError> {
        verify_chunk_inner(&body)?;
        Ok(Self(body))
    }

    /// Returns a shared reference to the verified `ChunkBody`.
    /// Explicit accessor avoids deref ambiguity when returning `Option<&ChunkBody>`.
    #[inline(always)]
    pub fn as_body(&self) -> &ChunkBody {
        &self.0
    }

    /// Runs a verified mutation and re-exposes `ChunkBody` and `code` once the borrow ends.
    /// Keeps exposed-address readers (`ACTIVE_BODY`, `ACTIVE_CODE`) valid after `&mut` writes.
    #[inline(always)]
    fn mutate<R>(&mut self, write: impl FnOnce(&mut ChunkBody) -> R) -> R {
        let result = write(&mut self.0);
        let body = &self.0;
        let _ = core::ptr::from_ref(body).expose_provenance();
        let _ = body.code.as_ptr().expose_provenance();
        result
    }

    #[inline]
    pub(crate) fn set_name(&mut self, name: Atom) {
        self.mutate(|body| body.name = name);
    }

    #[inline]
    pub(crate) fn set_inferred_name(&mut self, name: Atom) {
        self.mutate(|body| body.inferred_name = name);
    }

    #[inline]
    pub(crate) fn infer_name(&mut self, name: Atom) -> bool {
        self.mutate(|body| body.infer_name(name))
    }

    #[inline]
    pub(crate) fn set_length(&mut self, length: u16) {
        self.mutate(|body| body.length = length);
    }

    #[inline]
    pub(crate) fn set_source_span(&mut self, span: Span) {
        self.mutate(|body| body.source_span = span);
    }

    #[inline]
    pub(crate) fn shift_spans(&mut self, delta: i64) -> bool {
        self.mutate(|body| body.spans.shift(delta))
    }

    #[inline]
    pub(crate) fn set_source_id(&mut self, source_id: u16) {
        self.mutate(|body| body.source_id = source_id);
    }

    #[inline]
    pub(crate) fn set_expected_slots(&mut self, expected_slots: u8) {
        self.mutate(|body| body.expected_slots = expected_slots);
    }

    #[inline]
    pub(crate) fn mark_async(&mut self) {
        self.mutate(|body| body.flags.0 |= ChunkFlags::ASYNC);
    }

    #[inline]
    pub(crate) fn mark_has_run(&mut self) {
        self.mutate(|body| body.flags.0 |= ChunkFlags::HAS_RUN);
    }

    #[cold]
    #[optimize(size)]
    pub(crate) fn cache_class_shapes(
        &mut self,
        def_idx: u16,
        proto: Option<ShapeId>,
        ctor: Option<ShapeId>,
    ) {
        self.mutate(|body| {
            let Some(def) = body.class_defs_mut().get_mut(usize::from(def_idx)) else {
                return;
            };
            if let Some(shape) = proto {
                def.proto_shape = shape;
            }
            if let Some(shape) = ctor {
                def.ctor_shape = shape;
            }
        });
    }

    /// Materializes warmed IC slots from `ic_atoms` once, preserving slot count and atoms.
    /// Mutual exclusivity of `ics` and `ic_atoms` stays intact for verification and swap.
    #[inline]
    pub(crate) fn warm_ics(&mut self) {
        self.mutate(|body| body.warm_ics());
    }

    /// Clears cached shapes on private-member ICs while leaving every atom unchanged.
    /// Keeps private upvalue indices and non-private caches intact across class re-evaluation.
    #[cold]
    #[optimize(size)]
    pub(crate) fn forget_private_ics(&mut self) {
        self.mutate(|body| body.ics.iter_mut().for_each(InlineCache::forget_private));
    }

    /// Resets inline caches stamped with 32-bit prototype epochs while keeping atoms intact.
    /// Prevents primitive member and shortcut slots from matching again after an epoch reset.
    #[cold]
    #[optimize(size)]
    pub(crate) fn clear_proto_ics(&mut self) {
        self.mutate(|body| {
            for cache in &mut body.ics {
                if matches!(
                    cache.kind(),
                    IcKind::StringMember
                        | IcKind::NumberMember
                        | IcKind::ProtoShortcut
                        | IcKind::OwnShortcut
                ) {
                    *cache = InlineCache::new(cache.atom);
                }
            }
        });
    }

    /// Updates one warmed inline cache slot without changing its atom or breaking PIC bounds.
    /// Preserves private-member upvalue indices and guarantees polymorphic indices stay in range.
    #[optimize(size)]
    pub(crate) fn store_ic(&mut self, index: usize, cache: InlineCache) -> bool {
        self.mutate(|body| {
            let pics_len = body.pics.len();
            let Some(slot) = body.ics.get_mut(index) else {
                return false;
            };
            let pic_oob =
                cache.kind() == IcKind::Polymorphic && (cache.slot_or_pic() as usize) >= pics_len;
            if cache.atom != slot.atom || pic_oob {
                return false;
            }
            *slot = cache;
            true
        })
    }

    /// Appends one validated polymorphic cache table and returns its stable index.
    /// Append-only growth keeps existing polymorphic IC indices valid across upgrades.
    #[cold]
    #[optimize(size)]
    pub(crate) fn alloc_pic(&mut self, table: &PicTable) -> Option<u32> {
        self.mutate(|body| {
            if !pic_table_valid(table) {
                return None;
            }
            let index = u32::try_from(body.pics.len()).ok()?;
            let mut pics = core::mem::take(&mut body.pics).into_vec();
            pics.push(table.clone());
            body.pics = pics.into_boxed_slice();
            Some(index)
        })
    }

    /// Replaces one existing polymorphic cache table after verifying sentinel ordering.
    /// Keeps empty sentinels trailing so `PicTable::len` and verifier checks stay consistent.
    #[cold]
    #[optimize(size)]
    pub(crate) fn store_pic(&mut self, index: u32, table: &PicTable) -> bool {
        self.mutate(|body| {
            if !pic_table_valid(table) {
                return false;
            }
            let Some(slot) = body.pics.get_mut(index as usize) else {
                return false;
            };
            *slot = table.clone();
            true
        })
    }

    /// Updates a cached accessor slot on the live IC or its polymorphic table.
    /// Checks live cache kind and `aux` so reentrant updates cannot corrupt PIC indices.
    #[cold]
    #[optimize(size)]
    pub(crate) fn store_accessor_slot(
        &mut self,
        ic_index: usize,
        shape: ShapeId,
        slot: u32,
        aux: u32,
        is_setter: bool,
    ) -> bool {
        self.mutate(|body| {
            if aux & 0xFF != IcKind::Accessor as u32 {
                return false;
            }
            let Some(ic) = body.ics.get_mut(ic_index) else {
                return false;
            };
            if ic.aux() & 0xFF == IcKind::Accessor as u32 {
                ic.set_slot_or_pic(slot);
                if !is_setter {
                    ic.set_aux(aux);
                }
                return true;
            }
            if ic.aux() != IcKind::Polymorphic as u32 {
                return false;
            }
            let pic_index = ic.slot_or_pic() as usize;
            let Some(table) = body.pics.get_mut(pic_index) else {
                return false;
            };
            let len = table.len();
            let found = table.shape_aux[..len].iter().position(|&shape_aux| {
                let entry_aux = (shape_aux >> 32) as u32;
                ShapeId(shape_aux as u32) == shape && entry_aux & 0xFF == IcKind::Accessor as u32
            });
            let Some(index) = found else {
                return false;
            };
            table.slot_or_target[index] = slot;
            if !is_setter {
                let shape_bits = u64::from(table.shape_aux[index] as u32);
                table.shape_aux[index] = shape_bits | (u64::from(aux) << 32);
            }
            true
        })
    }

    /// Caches a frozen template object into its reserved `EMPTY` constant-pool slot.
    /// Rejects non-empty slots so deduplicated constants and populated caches stay immutable.
    #[cold]
    #[optimize(size)]
    pub(crate) fn cache_template_const(&mut self, index: usize, value: Value) -> bool {
        self.mutate(|body| {
            let Some(slot) = body.consts.get_mut(index) else {
                return false;
            };
            if !slot.is_empty() || value.as_object().is_none() {
                return false;
            }
            *slot = value;
            true
        })
    }

    /// Quickens a verified global access at an executed `pc` without changing width or register.
    /// Rejects mismatched opcodes or registers so instruction boundaries and bounds stay valid.
    #[cold]
    #[optimize(size)]
    pub(crate) fn hold_global_word(&mut self, pc: usize, op: Opcode, reg: u8, slot: u16) -> bool {
        self.mutate(|body| {
            let Some(word) = body.code.get_mut(pc) else {
                return false;
            };
            let prev = *word;
            let matches = match op {
                Opcode::GetGlobalSlot => {
                    matches!(decode_op(prev), Opcode::GetGlobalIc | Opcode::GetGlobalSlot)
                        && decode_a(prev) == reg
                }
                Opcode::SetGlobalSlot => {
                    (decode_op(prev) == Opcode::SetGlobalSlot && decode_a(prev) == reg)
                        || (decode_op(prev) == Opcode::Ext
                            && decode_a(prev) == ExtOp::SetGlobalIc as u8
                            && decode_bx(prev) == u16::from(reg))
                }
                _ => false,
            };
            if !matches {
                return false;
            }
            *word = encode_abx(op, reg, slot);
            true
        })
    }

    /// Rewrites quickened global slot instructions back to name-based lookups on boundaries.
    /// Leaves unmapped `GetGlobalSlot` words intact so atom indices never go out of bounds.
    #[cold]
    #[optimize(size)]
    pub(crate) fn name_globals(&mut self, globals: &[GlobalBinding]) {
        self.mutate(|body| {
            let mut pc = 0;
            while pc < body.code.len() {
                let word = body.code[pc];
                let named = crate::compiler::swap::stored_word(body, word, globals);
                body.code[pc] = named;
                pc += instruction_words(word);
            }
        });
    }

    /// Verifies a hand-built test body and panics with the verifier error on failure.
    /// Keeps unit tests concise without ever bypassing bytecode verification.
    #[cfg(test)]
    pub(crate) fn verified_for_test(body: ChunkBody) -> Self {
        Self::verify(body).expect("test chunk body must verify")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::boxed::Box;
    use crate::compiler::bytecode::{Opcode, PicEntry, SET_GLOBAL_INIT, encode_abx};

    #[test]
    fn unverified_body_is_rejected_by_verified_chunk_body() {
        assert!(VerifiedChunkBody::verify(ChunkBody::default()).is_err());
        assert!(VerifiedChunkBody::verify_inner(ChunkBody::default()).is_err());
        let bad_reg = ChunkBody {
            max_regs: 1,
            code: Box::from([
                encode_abx(Opcode::Mov, 0, 1),
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        assert!(VerifiedChunkBody::verify(bad_reg).is_err());
        let bad_reg = ChunkBody {
            max_regs: 1,
            code: Box::from([
                encode_abx(Opcode::Mov, 0, 1),
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        assert!(VerifiedChunkBody::verify_inner(bad_reg).is_err());
        let valid = ChunkBody {
            max_regs: 1,
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ..ChunkBody::default()
        };
        let verified = VerifiedChunkBody::verify(valid).expect("valid body");
        assert_eq!(verified.clone().code, verified.code);
        let valid = ChunkBody {
            max_regs: 1,
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ..ChunkBody::default()
        };
        assert!(VerifiedChunkBody::verify_inner(valid).is_ok());
    }

    #[test]
    fn verified_chunk_body_matches_chunk_body_layout() {
        assert_eq!(
            core::mem::size_of::<VerifiedChunkBody>(),
            core::mem::size_of::<ChunkBody>()
        );
        assert_eq!(
            core::mem::align_of::<VerifiedChunkBody>(),
            core::mem::align_of::<ChunkBody>()
        );
    }

    #[test]
    fn store_ic_rejects_atom_mismatch_and_oob_pic() {
        let mut body = VerifiedChunkBody::verified_for_test(ChunkBody {
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ic_atoms: Box::from([Atom(1)]),
            ..ChunkBody::default()
        });
        body.warm_ics();
        let own =
            |atom: Atom| InlineCache::with_fields(atom, ShapeId(7), 5, IcKind::OwnInline as u32);
        assert!(!body.store_ic(0, own(Atom(2))));
        let poly = InlineCache::with_fields(Atom(1), ShapeId(7), 0, IcKind::Polymorphic as u32);
        assert!(!body.store_ic(0, poly));
        assert!(!body.store_ic(1, own(Atom(1))));
        assert!(body.store_ic(0, own(Atom(1))));
        let valid = PicTable::default();
        assert_eq!(body.alloc_pic(&valid), Some(0));
        assert!(body.store_ic(0, poly));
        assert!(verify_chunk(&body).is_ok());
    }

    #[test]
    fn clear_proto_ics_resets_epoch_guarded_kinds_only() {
        let atoms: Box<[Atom]> = (1..=6).map(Atom).collect();
        let mut body = VerifiedChunkBody::verified_for_test(ChunkBody {
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ic_atoms: atoms.clone(),
            ..ChunkBody::default()
        });
        body.warm_ics();
        let kinds = [
            IcKind::StringMember,
            IcKind::NumberMember,
            IcKind::ProtoShortcut,
            IcKind::OwnShortcut,
            IcKind::OwnInline,
            IcKind::ProtoConst,
        ];
        for (index, kind) in kinds.into_iter().enumerate() {
            let cache =
                InlineCache::with_fields(Atom(index as u32 + 1), ShapeId(7), 3, kind as u32);
            assert!(body.store_ic(index, cache));
        }
        body.clear_proto_ics();
        for (index, &atom) in atoms.iter().enumerate() {
            let cache = body.ics[index];
            assert_eq!(cache.atom, atom);
            if index < 4 {
                assert_eq!(cache.kind(), IcKind::Uninitialized);
                assert_eq!(cache.shape, ShapeId::EMPTY);
                assert_eq!(cache.slot_aux, 0);
            } else {
                assert_eq!(cache.kind(), kinds[index]);
                assert_eq!(cache.shape, ShapeId(7));
                assert_eq!(cache.slot_or_pic(), 3);
            }
        }
    }

    #[test]
    fn alloc_pic_and_store_pic_enforce_sentinel_order() {
        let mut body = VerifiedChunkBody::verified_for_test(ChunkBody {
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ..ChunkBody::default()
        });
        let mut bad = PicTable::default();
        bad.set_entry(0, PicEntry::EMPTY);
        bad.set_entry(1, PicEntry::new(ShapeId(1), 0, 1));
        let mut good = PicTable::default();
        good.set_entry(0, PicEntry::new(ShapeId(1), 7, 0));
        let mut good2 = PicTable::default();
        good2.set_entry(0, PicEntry::new(ShapeId(2), 8, 0));
        assert_eq!(body.alloc_pic(&bad), None);
        assert_eq!(body.alloc_pic(&good), Some(0));
        assert!(!body.store_pic(0, &bad));
        assert!(!body.store_pic(1, &good));
        assert!(body.store_pic(0, &good2));
        assert!(verify_chunk(&body).is_ok());
    }

    #[test]
    fn hold_global_word_checks_prior_opcode_and_register() {
        let mut raw = ChunkBody {
            max_regs: 2,
            code: Box::from([
                encode_abx(Opcode::GetGlobalIc, 1, 0),
                encode_abx(Opcode::Ext, ExtOp::SetGlobalIc as u8, 1),
                0,
                encode_abx(Opcode::Return, 1, 0),
            ]),
            ..ChunkBody::default()
        };
        raw.atoms_mut().push(Atom(5));
        let mut body = VerifiedChunkBody::verified_for_test(raw);
        assert!(!body.hold_global_word(0, Opcode::GetGlobalSlot, 0, 7));
        assert!(!body.hold_global_word(0, Opcode::SetGlobalSlot, 1, 7));
        assert!(!body.hold_global_word(3, Opcode::GetGlobalSlot, 1, 7));
        assert!(!body.hold_global_word(1, Opcode::SetGlobalSlot, 0, 7));
        assert!(!body.hold_global_word(0, Opcode::Mov, 1, 0));
        assert!(body.hold_global_word(0, Opcode::GetGlobalSlot, 1, 7));
        assert!(body.hold_global_word(0, Opcode::GetGlobalSlot, 1, 9));
        assert!(body.hold_global_word(1, Opcode::SetGlobalSlot, 1, 7));
        assert!(body.hold_global_word(1, Opcode::SetGlobalSlot, 1, 9));
        assert!(verify_chunk(&body).is_ok());
        let mut init_raw = ChunkBody {
            max_regs: 2,
            code: Box::from([
                encode_abx(
                    Opcode::Ext,
                    ExtOp::SetGlobalIc as u8,
                    1u16 | SET_GLOBAL_INIT,
                ),
                0,
                encode_abx(Opcode::Return, 1, 0),
            ]),
            ..ChunkBody::default()
        };
        init_raw.atoms_mut().push(Atom(5));
        let mut init_body = VerifiedChunkBody::verified_for_test(init_raw);
        assert!(!init_body.hold_global_word(0, Opcode::SetGlobalSlot, 1, 7));
        assert!(verify_chunk(&init_body).is_ok());
        let mut bad_flags = ChunkBody {
            max_regs: 2,
            code: Box::from([
                encode_abx(Opcode::Ext, ExtOp::SetGlobalIc as u8, 2 << 8),
                0,
                encode_abx(Opcode::Return, 1, 0),
            ]),
            ..ChunkBody::default()
        };
        bad_flags.atoms_mut().push(Atom(5));
        assert!(verify_chunk(&bad_flags).is_err());
    }

    #[test]
    fn cache_template_const_only_replaces_empty_with_object() {
        let mut body = VerifiedChunkBody::verified_for_test(ChunkBody {
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            consts: vec![Value::EMPTY, Value::UNDEFINED, Value::from_i32(42)],
            ..ChunkBody::default()
        });
        let raw = core::num::NonZeroU32::new(1).expect("nonzero");
        let obj = Value::from_object(crate::value::ObjectId::new(raw));
        assert!(!body.cache_template_const(0, Value::from_i32(1)));
        assert!(!body.cache_template_const(1, obj));
        assert!(!body.cache_template_const(2, obj));
        assert!(!body.cache_template_const(3, obj));
        assert!(body.cache_template_const(0, obj));
        assert_eq!(body.consts[0], obj);
        assert!(!body.cache_template_const(0, obj));
        assert!(verify_chunk(&body).is_ok());
    }

    #[test]
    fn store_accessor_slot_checks_live_ic_and_accessor_aux() {
        let mut body = VerifiedChunkBody::verified_for_test(ChunkBody {
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ic_atoms: Box::from([Atom(1)]),
            ..ChunkBody::default()
        });
        body.warm_ics();
        let accessor_aux = IcKind::Accessor as u32;
        assert!(!body.store_accessor_slot(0, ShapeId(5), 11, accessor_aux, false));
        let accessor = InlineCache::with_fields(Atom(1), ShapeId(5), 11, accessor_aux);
        assert!(body.store_ic(0, accessor));
        assert!(!body.store_accessor_slot(0, ShapeId(5), 12, IcKind::Polymorphic as u32, false));
        let aux = accessor_aux | (1 << 8);
        assert!(body.store_accessor_slot(0, ShapeId(5), 12, aux, false));
        assert_eq!(body.ics[0].slot_or_pic(), 12);
        assert_eq!(body.ics[0].aux(), aux);
        assert!(body.store_accessor_slot(0, ShapeId(5), 13, aux, true));
        assert_eq!(body.ics[0].slot_or_pic(), 13);
        assert_eq!(body.ics[0].aux(), aux);
        let mut table = PicTable::default();
        table.set_entry(0, PicEntry::new(ShapeId(5), 30, accessor_aux));
        assert_eq!(body.alloc_pic(&table), Some(0));
        let poly = InlineCache::with_fields(Atom(1), ShapeId::EMPTY, 0, IcKind::Polymorphic as u32);
        assert!(body.store_ic(0, poly));
        assert!(!body.store_accessor_slot(0, ShapeId(9), 40, aux, false));
        assert!(!body.store_accessor_slot(0, ShapeId(5), 40, IcKind::OwnInline as u32, false));
        assert!(body.store_accessor_slot(0, ShapeId(5), 40, aux, false));
        assert_eq!(body.pics[0].slot_or_target[0], 40);
        assert!(verify_chunk(&body).is_ok());
    }

    #[test]
    fn name_globals_keeps_unmapped_get_global_slot_valid() {
        let mut body = VerifiedChunkBody::verified_for_test(ChunkBody {
            code: Box::from([
                encode_abx(Opcode::GetGlobalSlot, 0, 0),
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        });
        body.name_globals(&[]);
        assert_eq!(decode_op(body.code[0]), Opcode::GetGlobalSlot);
        assert!(verify_chunk(&body).is_ok());
        let mut vm = crate::vm::Vm::new();
        let atom = vm.intern("verifiedGlobal");
        vm.declare_global(atom, Value::from_i32(1), true);
        let slot = u16::try_from(vm.globals.len() - 1).expect("slot");
        let mut raw = ChunkBody {
            code: Box::from([
                encode_abx(Opcode::GetGlobalSlot, 0, slot),
                encode_abx(Opcode::SetGlobalSlot, 0, slot),
                0,
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        raw.atoms_mut().push(atom);
        let mut body = VerifiedChunkBody::verified_for_test(raw);
        body.name_globals(&vm.globals);
        assert_eq!(body.code[0], encode_abx(Opcode::GetGlobalIc, 0, 0));
        assert_eq!(
            body.code[1],
            encode_abx(Opcode::Ext, ExtOp::SetGlobalIc as u8, 0)
        );
        assert!(verify_chunk(&body).is_ok());
    }
}
