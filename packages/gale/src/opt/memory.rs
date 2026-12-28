// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What loads and stores are about. An address says it: compiled code reaches everything from a few
//! words at fixed places, and different kinds of memory never overlap.
use super::ir::*;
use crate::emit::HELPERS;
use wind::vm::gale::rt::{Abs, CLEAN, IS_PROTO};

/// Kinds of memory.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Kind {
    /// At a constant address: words of the engine, and those of the module's area.
    Fixed,
    /// In an object's cell. `base` is the object's number.
    Cell,
    /// Dynamic-offset inline property slot (`>= 32`) inside a cell. `base` is the object.
    CellSlot,
    /// Properties past the inline slots. `base` is where they are among the cells.
    Over,
    /// Dynamic-offset overflow property slot.
    OverDyn,
    /// The record of an array's elements: kind, pointer and length. `base` is its number.
    Record,
    /// The elements themselves.
    Data,
    /// A TypedArray view record.
    Typed,
    /// An ArrayBuffer record.
    Buffer,
    /// Raw byte storage of an ArrayBuffer.
    Bytes,
    /// Dynamic string arena slots (`Option<JsStringData>`).
    String,
    /// Immutable heap bytes of a flat string.
    StringBytes,
    /// The registers of this function and those it inlined.
    Regs,
    Frames,
    Upvalue,
    Global,
    Dict,
    Entry,
    Closure,
    /// The numbers of a closure's upvalues.
    Ups,
    /// The collector's flags for elements and upvalues.
    Bits,
    /// Lists of property names, which never change.
    Names,
    /// No memory, but answers that the builder noted: `offset` is the question and `base` what it
    /// is about. They hold until other code runs.
    Noted,
    /// The same about an array's elements, until an array changes.
    Listed,
    Other,
}
/// A place in memory. Those with the same kind and base overlap when their offsets do. With another
/// base they may.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Place {
    pub kind: Kind,
    pub offset: u32,
    pub base: Id,
}
/// What is known of a value that serves as an address.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pointer {
    No,
    /// The start of all memory of a kind.
    Start(Kind),
    At(Kind, Id),
}
/// What the passes know about the engine.
#[derive(Clone, Debug)]
pub struct World {
    pub abs: Abs,
    /// Offsets of the pointer and the length in an array's record.
    pub data: u32,
    pub length: u32,
    /// Where the module's own words are.
    pub area: std::ops::Range<u32>,
    /// Addresses of the top-level variables, by number.
    pub globals: Vec<u32>,
    /// The number of the module's function `call_any`.
    pub call_any: u32,
}

/// Header words of a cell.
pub const SHAPE: u32 = 0;
pub const ELEMENTS: u32 = 8;
pub const STORAGE: u32 = 12;
pub const FLAGS: u32 = 24;

impl World {
    pub fn pointer(&self, g: &Graph, known: &mut Vec<Option<Pointer>>, v: Id) -> Pointer {
        if known.len() < g.nodes.len() {
            known.resize(g.nodes.len(), None);
        }
        if let Some(p) = known[v as usize] {
            return p;
        }
        let n = *g.node(v);
        let p = match n.op {
            Op::Load(0x28) => {
                let at = self.place(g, known, g.args(v)[0], n.imm);
                self.loaded(at)
            }
            Op::One(0xA7) => {
                let src = g.args(v)[0];
                let sn = *g.node(src);
                if sn.op == Op::Load(0x29) {
                    let at = self.place(g, known, g.args(src)[0], sn.imm);
                    self.loaded(at)
                } else {
                    Pointer::No
                }
            }
            Op::Call(f) => match HELPERS.get(f as usize) {
                Some(("h_keys_of" | "h_forin", ..)) => Pointer::Start(Kind::Names),
                Some(("h_closure_ups", ..)) => Pointer::Start(Kind::Ups),
                _ => Pointer::No,
            },
            // Ways that meet bring the same kind of pointer.
            Op::Phi => self.phi_pointer(g, known, v),
            Op::Two(0x6A) => {
                let (a, b) = (g.args(v)[0], g.args(v)[1]);
                match (self.pointer(g, known, a), self.pointer(g, known, b)) {
                    (Pointer::Start(k), _) => within(g, k, b, v),
                    (_, Pointer::Start(k)) => within(g, k, a, v),
                    (Pointer::At(Kind::Bytes, _), _) | (_, Pointer::At(Kind::Bytes, _)) => {
                        Pointer::At(Kind::Bytes, v)
                    }
                    (Pointer::At(Kind::Record, _), _) if g.constant(b).is_some_and(|c| c >= 4) => {
                        Pointer::Start(Kind::Data)
                    }
                    (_, Pointer::At(Kind::Record, _)) if g.constant(a).is_some_and(|c| c >= 4) => {
                        Pointer::Start(Kind::Data)
                    }
                    (Pointer::At(Kind::Over, _), _) | (_, Pointer::At(Kind::Over, _)) => {
                        Pointer::At(Kind::OverDyn, v)
                    }
                    (Pointer::At(Kind::Cell, obj), _) if !g.constant(b).is_some_and(|c| c < 32) => {
                        Pointer::At(Kind::CellSlot, obj)
                    }
                    (_, Pointer::At(Kind::Cell, obj)) if !g.constant(a).is_some_and(|c| c < 32) => {
                        Pointer::At(Kind::CellSlot, obj)
                    }
                    _ => Pointer::No,
                }
            }
            _ => Pointer::No,
        };
        known[v as usize] = Some(p);
        p
    }
    /// Merges pointer kinds across all non-null arguments of a closed `Phi`.
    fn phi_pointer(&self, g: &Graph, known: &mut Vec<Option<Pointer>>, v: Id) -> Pointer {
        let args = g.args(v);
        if args.len() < 2 {
            return Pointer::No;
        }
        known[v as usize] = Some(Pointer::No);
        let mut found: Option<Kind> = None;
        for &a in args {
            if a == NONE || g.constant(a) == Some(0) {
                continue;
            }
            let k = match self.pointer(g, known, a) {
                Pointer::Start(k) => k,
                Pointer::At(Kind::Bytes, _) => Kind::Bytes,
                _ => return Pointer::No,
            };
            if found.is_some_and(|prev| prev != k) {
                return Pointer::No;
            }
            found = Some(k);
        }
        found.map_or(Pointer::No, Pointer::Start)
    }
    /// What a word loaded from there points to.
    fn loaded(&self, at: Place) -> Pointer {
        let a = &self.abs;
        let kind = match (at.kind, at.offset) {
            (Kind::Fixed, o) if o == a.cells_ptr => Kind::Cell,
            (Kind::Fixed, o) if o == a.regs_ptr => Kind::Regs,
            (Kind::Fixed, o) if o == a.frames_ptr => Kind::Frames,
            (Kind::Fixed, o) if o == a.elements_slots => Kind::Record,
            (Kind::Fixed, o) if o == a.upvalues => Kind::Upvalue,
            (Kind::Fixed, o) if o == a.globals_ptr => Kind::Global,
            (Kind::Fixed, o) if o == a.dicts => Kind::Dict,
            (Kind::Fixed, o) if o == a.closures => Kind::Closure,
            (Kind::Fixed, o) if o == a.typed_arrays => Kind::Typed,
            (Kind::Fixed, o) if o == a.array_buffers => Kind::Buffer,
            (Kind::Fixed, o) if o == a.strings => Kind::String,
            (Kind::Fixed, o)
                if o == a.elements_clean
                    || o == a.upvalues_clean
                    || o == a.watched
                    || o == a.canonical_words =>
            {
                Kind::Bits
            }
            (Kind::Record, o) if o == self.data => Kind::Data,
            (Kind::Buffer, o) if o == a.ab_bytes_ptr => Kind::Bytes,
            (Kind::String, o) if o == a.string_ptr => Kind::StringBytes,
            (Kind::Dict, o) if o == a.dict_entries => Kind::Entry,
            (Kind::Fixed, o) if o == a.upval_chunks => Kind::Ups,
            (Kind::Ups, _) => Kind::Ups,
            (Kind::Names, _) => Kind::Names,
            _ => return Pointer::No,
        };
        Pointer::Start(kind)
    }
    pub fn place(
        &self,
        g: &Graph,
        known: &mut Vec<Option<Pointer>>,
        address: Id,
        offset: u64,
    ) -> Place {
        let offset = offset as u32;
        if let Some(c) = g.constant(address) {
            return Place {
                kind: Kind::Fixed,
                offset: (c as u32).wrapping_add(offset),
                base: NONE,
            };
        }
        let (kind, base) = match self.pointer(g, known, address) {
            Pointer::At(kind, base) => (kind, base),
            // Nothing is read right at the start of the cells or records.
            Pointer::Start(
                k @ (Kind::Data | Kind::Bytes | Kind::StringBytes | Kind::Ups | Kind::Names),
            ) => (k, address),
            Pointer::Start(_) | Pointer::No => (Kind::Other, address),
        };
        Place { kind, offset, base }
    }
}
/// The address `v`, which is `index` past the start of a kind of memory.
fn within(g: &Graph, kind: Kind, index: Id, v: Id) -> Pointer {
    let parts = |op: u8| {
        let n = g.node(index);
        let args = g.args(index);
        (n.op == Op::Two(op)).then(|| (args[0], g.constant(args[1])))
    };
    match kind {
        // The number of a cell counts steps of 16 bytes.
        Kind::Cell => match (parts(0x74), parts(0x71)) {
            (Some((id, Some(4))), _) => Pointer::At(Kind::Cell, id),
            (_, Some((_, Some(mask)))) if mask as u32 == !15 => Pointer::At(Kind::Over, index),
            _ => Pointer::No,
        },
        Kind::Record => match parts(0x6C).or_else(|| parts(0x74)) {
            Some((record, Some(_))) => Pointer::At(Kind::Record, record),
            _ => Pointer::No,
        },
        // Registers and frames are counted from those of this function, its first parameters.
        Kind::Regs => match parts(0x74) {
            Some((base, Some(3))) if is_param(g, base, 0) => Pointer::At(Kind::Regs, NONE),
            _ => Pointer::At(Kind::Regs, v),
        },
        Kind::Frames => match parts(0x6C) {
            Some((depth, Some(_))) if is_param(g, depth, 1) => Pointer::At(Kind::Frames, NONE),
            _ => Pointer::No,
        },
        _ => Pointer::At(kind, v),
    }
}
fn is_param(g: &Graph, v: Id, k: u64) -> bool {
    let n = g.node(v);
    n.op == Op::Param && n.imm == k
}

/// Whether a module stub is rare enough to keep out of hot blocks.
pub(super) fn is_rare_stub(f: u32) -> bool {
    let base = CALL_ANY.with(|c| c.get());
    matches!(f.wrapping_sub(base), 4 | 13)
}
/// What a call can change, as far as compiled code reads it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Effect {
    Everything,
    /// Everything of this kind.
    All(Kind),
    /// These bytes of any cell.
    Cells(u32, u32),
    /// Words of the engine that allocation, work charging or string keys can change: when to
    /// collect, what is free, and remembered epochs and canonical state.
    Counters,
    /// All words of the engine: lists can have grown and moved.
    Engine,
    /// The module's own words.
    Area,
    /// This many bytes, and more for each of a constant number of ways, at the constant address
    /// that is the first argument.
    Site(u32, u32),
    /// The words of one top-level variable, whose number is the first argument.
    Variable,
    /// These bits of an object's flags.
    Flags(u32),
}
thread_local! {
    /// The number of `call_any` of the module being improved on this thread.
    static CALL_ANY: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
pub fn effects(function: u32) -> &'static [Effect] {
    use Effect::*;
    const ARRAYS: &[Effect] = &[
        Counters,
        Engine,
        All(Kind::Record),
        All(Kind::Data),
        All(Kind::Bits),
        Cells(ELEMENTS, STORAGE),
    ];
    let Some((name, ..)) = HELPERS.get(function as usize) else {
        let at = CALL_ANY.with(|c| c.get());
        return match function.wrapping_sub(at) {
            1 => &[Counters],
            2 => &[Counters, Flags(IS_PROTO)],
            3 => &[
                Counters,
                Engine,
                All(Kind::Global),
                All(Kind::Cell),
                All(Kind::Over),
                All(Kind::Dict),
                All(Kind::Entry),
                All(Kind::Noted),
            ],
            4 => &[Counters, Flags(IS_PROTO), Site(24, 0)],
            5 | 6 => &[Counters, Flags(IS_PROTO)],
            7 => &[Counters, Flags(IS_PROTO)],
            8 => &[],
            9 => &[
                Counters,
                Engine,
                Cells(32, 40),
                All(Kind::Entry),
                All(Kind::Data),
                All(Kind::Bits),
            ],
            10..=12 => &[Counters],
            13 => &[
                Counters,
                Engine,
                All(Kind::Global),
                All(Kind::Cell),
                All(Kind::Over),
                All(Kind::Dict),
                All(Kind::Entry),
                All(Kind::Noted),
                Site(24, 0),
            ],
            _ => &[Everything],
        };
    };
    match *name {
        "h_failed" | "h_toint32" | "h_upval" | "h_closure_ups" | "h_truthy" | "h_strict_eq"
        | "h_same_value" | "h_strlen" | "h_instanceof" | "h_fmod" | "h_math_pow"
        | "h_math_unary" | "h_math_atan2" | "h_to_number" | "h_get_private" | "h_no_argument"
        | "h_parse_float" | "h_parse_int" | "h_each_get" | "h_date_get_time" | "h_date_get"
        | "h_weakmap_get" | "h_weakmap_has" | "h_get_super_prop" | "h_get_super_base" => &[],
        "h_no_element" => &[],
        // Canonicalizing a string grows canonical words and rewrites their bits.
        "h_typeof" => &[Counters, All(Kind::Bits)],
        "h_keys_of" => &[Counters, All(Kind::Bits), All(Kind::String)],
        "h_forin" => &[Counters, All(Kind::Bits), Flags(IS_PROTO)],
        "h_forin_next" | "h_in" => &[Counters],
        // Element reads can rewrite a string key's cached atom and a regexp epoch.
        "h_get_elem" => &[Counters],
        "h_get_sym_fast" => &[Flags(IS_PROTO)],
        "h_concat"
        | "h_concat3"
        | "h_canon"
        | "h_char_at"
        | "h_char"
        | "h_char_code"
        | "h_clause"
        | "h_str_order"
        | "h_has_own"
        | "h_map_get"
        | "h_map_has"
        | "h_set_has"
        | "h_template_concat"
        | "h_str_index_of"
        | "h_str_affix"
        | "h_str_slice"
        | "h_str_split_at"
        | "h_str_case"
        | "h_str_replace"
        | "h_array_index_of"
        | "h_uri_op"
        | "h_str_trim"
        | "h_str_last_index_of"
        | "h_obj_to_string"
        | "h_array_join"
        | "h_num_to_string"
        | "h_date_to_iso"
        | "h_bool_to_string"
        | "h_iter_step_str" => &[Counters],
        // These change engine bookkeeping, not cells that compiled code reads.
        "h_map_set" | "h_map_delete" | "h_set_add" | "h_set_delete" | "h_weakmap_set"
        | "h_date_set_time" => &[Counters, Engine],
        // Setting a closure's home object mutates closure data.
        "h_set_home_object" => &[Counters, Engine],
        "h_str_split_next" => &[Area, Counters],
        "h_get_named" | "h_get_any" => &[Counters, Flags(IS_PROTO)],
        // Array openers write the iteration epoch; collection openers only watch prototypes.
        "h_iter_open_arr" | "h_iter_skip_close" => &[Counters, Flags(IS_PROTO)],
        "h_iter_open_coll" => &[Flags(IS_PROTO)],
        // Map step checks intact prototypes; Set step only writes the scratch buffer.
        "h_iter_step_pair" => &[Area, Flags(IS_PROTO)],
        "h_iter_step_set" => &[Counters, Engine, Area, Flags(IS_PROTO)],
        "h_close" | "h_close_scope" => &[Engine, All(Kind::Upvalue), All(Kind::Bits)],
        "h_set_upval" => &[
            All(Kind::Regs),
            All(Kind::Upvalue),
            All(Kind::Bits),
            Area,
            Engine,
        ],
        "h_fill_get" | "h_fill_getter" | "h_fill_setter" => &[
            Counters,
            Engine,
            Area,
            All(Kind::Bits),
            Flags(IS_PROTO),
            Site(8, 16),
        ],
        "h_fill_in" | "h_fill_add" => &[Counters, Flags(IS_PROTO), Site(8, 16)],
        "h_fill_str" | "h_fill_num" => &[Counters, Flags(IS_PROTO), Site(24, 0)],
        "h_dict_get" => &[Counters, Flags(IS_PROTO), Site(8, 0)],
        "h_get_keyed" => &[Counters, Flags(IS_PROTO), Site(24, 0)],
        "h_global" => &[Counters, Variable],
        "h_set_global_slot" => &[All(Kind::Global), All(Kind::Entry), All(Kind::Noted), Area],
        // It can make the prototype.
        "h_fill_ctor" => &[
            Counters,
            Engine,
            All(Kind::Cell),
            All(Kind::Over),
            Site(24, 0),
        ],
        "h_keys" => &[Counters, Engine, All(Kind::Bits), All(Kind::String)],
        "h_alloc"
        | "h_array"
        | "h_array_mem"
        | "h_obj_mem"
        | "h_new_array"
        | "h_create_arguments"
        | "h_keys_make"
        | "h_forin_make"
        | "h_new_closure"
        | "h_new_closure_closed"
        | "h_bind_fn"
        | "h_new_regexp"
        | "h_str_split"
        | "h_array_iter"
        | "h_iter_result"
        | "h_array_slice"
        | "h_own_symbols"
        | "h_obj_collect" => &[Counters, Engine],
        // These watch prototype chains, and building the closure template may fill AREA.
        "h_append_local" | "h_seal_tail" => {
            &[Counters, Engine, All(Kind::String), All(Kind::StringBytes)]
        }
        "h_each_map_new" | "h_each_filter_new" | "h_concat_arrays" | "h_array_spread" => {
            &[Counters, Engine, Flags(IS_PROTO)]
        }
        "h_new_closure_vals" => &[Counters, Engine, Area],
        "h_each_pack" | "h_each_filter_push" => &[
            Counters,
            Engine,
            All(Kind::Record),
            All(Kind::Data),
            All(Kind::Bits),
        ],
        "h_array_iter_next" => &[Counters, Engine, Cells(32, 48)],
        // Only the iterator's position slot (offset 40) changes; its target stays.
        "h_coll_iter_next" => &[Counters, Engine, Cells(40, 48)],
        "h_quiet_pure" => &[Counters],
        "h_quiet_alloc" => &[Counters, Engine],
        "h_quiet_rx"
        | "h_regexp_test"
        | "h_regexp_test_lit"
        | "h_regexp_exec"
        | "h_regexp_exec_lit"
        | "h_regexp_exec_bool"
        | "h_regexp_exec_bool_lit"
        | "h_regexp_exec_cap"
        | "h_str_match_cap_lit"
        | "h_str_split_rx"
        | "h_str_split_rx_lit"
        | "h_str_replace_rx"
        | "h_str_replace_rx_lit"
        | "h_str_replace_rx_lit_op"
        | "h_str_match"
        | "h_str_match_lit"
        | "h_str_search"
        | "h_str_search_lit" => &[
            Counters,
            Engine,
            Cells(32, 40),
            All(Kind::Entry),
            All(Kind::Data),
            All(Kind::Bits),
        ],
        "h_push_slot" => &[
            Counters,
            Engine,
            Cells(SHAPE, SHAPE + 4),
            Cells(STORAGE, STORAGE + 4),
            All(Kind::Over),
        ],
        "h_push" | "h_push2" | "h_push_buf" | "h_pop" | "h_answer" | "h_array_push_all"
        | "h_set_array_len" => ARRAYS,
        "h_array_splice2" | "h_array_splice3" | "h_array_shift" | "h_array_unshift1"
        | "h_array_reverse" | "h_array_fill" => &[
            Counters,
            Engine,
            Flags(IS_PROTO),
            All(Kind::Record),
            All(Kind::Data),
            All(Kind::Bits),
            Cells(ELEMENTS, STORAGE),
        ],
        "h_set_elem" => &[
            Counters,
            Engine,
            Area,
            All(Kind::Global),
            All(Kind::Cell),
            All(Kind::Over),
            All(Kind::Dict),
            All(Kind::Entry),
            All(Kind::Noted),
            All(Kind::Record),
            All(Kind::Data),
            All(Kind::Bits),
            All(Kind::Typed),
            All(Kind::Buffer),
            All(Kind::Bytes),
        ],
        "h_set_private" => &[
            All(Kind::Cell),
            All(Kind::Over),
            All(Kind::Entry),
            Flags(CLEAN),
        ],
        "h_set_named" | "h_set_symbol" | "h_set_any" => &[
            Counters,
            Engine,
            Flags(IS_PROTO),
            All(Kind::Global),
            All(Kind::Cell),
            All(Kind::Over),
            All(Kind::Dict),
            All(Kind::Entry),
            All(Kind::Record),
            All(Kind::Data),
            All(Kind::Noted),
        ],
        "h_object_assign" | "h_object_assign3" | "h_define_property" => &[
            Counters,
            Engine,
            Flags(IS_PROTO),
            All(Kind::Global),
            All(Kind::Cell),
            All(Kind::Over),
            All(Kind::Dict),
            All(Kind::Entry),
            All(Kind::Record),
            All(Kind::Data),
            All(Kind::Bits),
            All(Kind::Noted),
        ],
        "h_wrote" => &[Flags(CLEAN)],
        "h_wrote_element" | "h_wrote_upvalue" => &[All(Kind::Bits)],
        "h_cell_written" => &[Area, Engine, All(Kind::Bits)],
        // It moves nothing and changes no object. The registers behind those in use are cleared.
        "h_gc" => &[
            Counters,
            Flags(CLEAN),
            All(Kind::Bits),
            All(Kind::Regs),
            All(Kind::Frames),
        ],
        "h_call"
        | "h_call_spread"
        | "h_str_replace_rx_fn"
        | "h_str_replace_rx_lit_fn"
        | "h_coll_for_each"
        | "h_json_parse"
        | "h_apply_args" => &[Everything],
        _ => &[Everything],
    }
}
impl World {
    /// Records where this module's `call_any` is, for `effects`.
    pub fn remember(&self) {
        CALL_ANY.with(|c| c.set(self.call_any));
    }
    /// Whether an allocation, string key or work charge can change the engine's word here.
    pub fn is_counter(&self, at: u32) -> bool {
        let a = &self.abs;
        let class = |from: u32| (from..from + 20).contains(&at);
        let word64 = |from: u32| at == from || at == from + 4;
        class(a.free_heads)
            || class(a.bump_next)
            || class(a.bump_end)
            || class(a.made)
            || at == a.call_limit
            || at == a.gc_count
            || at == a.strings
            || word64(a.fuel)
            || word64(a.work_rem)
            || word64(a.regex_work_rem)
            || at == a.canonical_words
            || at == a.canonical_words_len
            || at == a.canon_len_mask
            || word64(a.int_named_protos)
            || word64(a.array_iter_epoch)
            || word64(a.regexp_proto_epoch)
    }
}
