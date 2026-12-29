use super::{Work, bit_contains, mark_proto_words, push_obj_raw, push_slot_words, scan_plain_fast};
use crate::heap::upval_slab::UpvalSlab;
use crate::heap::{
    Arena, ClosureData, Edges, FLAG_INLINE_UPVALS, GeneratorData, UpvalListId, UpvalueCell,
    data::{GEN_FLAG_INLINE_THIS, GenExtra},
};
    marks: &mut [u64],
    generators: &mut Arena<GeneratorData>,
    push_obj_raw(marks, &mut work.gray, next, (word0 >> 32) as u32);
        push_obj_raw(marks, &mut work.gray, next, closure.raw());
    if generator.flags & GEN_FLAG_INLINE_THIS != 0 {
        push_obj_raw(marks, &mut work.gray, next, generator.pc);
    marks: &mut [u64],
    closures: &mut Arena<ClosureData>,
    upvalues: &mut Arena<UpvalueCell>,
    upval_lists: &UpvalSlab,
        mark_proto_words(
        scan_plain_fast(
            push_obj_raw(marks, &mut work.gray, next, env.raw());
            push_obj_raw(marks, &mut work.gray, next, home.raw());
            push_slot_words(marks, str_clean, str_compound, work, next, value);
fn trace_gen_extra(extra: &GenExtra, work: &mut Work) {
