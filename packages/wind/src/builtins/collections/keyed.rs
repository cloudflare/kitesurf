use crate::heap::{Arena, Entry, ObjHeader, ObjectKind, OrderedTable, SlabClass};
    bigints: &Arena<crate::bigint::BigInt>,
    bigints: &Arena<crate::bigint::BigInt>,
#[inline(always)]
fn is_bit_exact_key(key: Value) -> bool {
}

    let found = if is_bit_exact_key(key) {
    } else {
        table.scan(|stored| same_value_zero_parts(stored, key, strings, bigints))
    };
    match found {
    if is_bit_exact_key(key) {
    } else {
        table
            .scan(|stored| same_value_zero_parts(stored, key, strings, bigints))
            .is_some()
    }
    let existing = if is_bit_exact_key(key) {
    } else {
        table.scan(|stored| same_value_zero_parts(stored, key, strings, bigints))
    };
    if let Some(at) = existing {
            let found = if is_bit_exact_key(key) {
            } else {
            };
            let Some(at) = found else {
pub(crate) fn next_entry<E: Entry>(vm: &mut Vm, payload: u32, cursor: &mut u64) -> Option<E> {
