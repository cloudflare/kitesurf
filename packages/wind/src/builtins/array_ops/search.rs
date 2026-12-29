use crate::heap::{DenseView, ElementsKind, Heap, ObjectKind};
use crate::value::{BigIntId, ElementsId, ObjectId, ShapeId, StringId, Value};
/// Bounds a dense slice for a direction: `[bound..]` forward, `[..=bound]` reverse.
#[inline(always)]
fn bound_slice<T>(data: &[T], bound: u32, rev: bool) -> Option<&[T]> {
    if rev {
        data.get(..=bound as usize)
    } else {
        data.get(bound as usize..)
    }
}

/// Dense shortcut search: `None` bails to the generic path, `Some` carries the hit.
#[inline(always)]
fn shortcut_search<const REV: bool>(
) -> Option<DenseHit> {
    let id = array.as_object()?;
        return None;
        return Some(DenseHit::NOT_FOUND);
    let kind = vm.heap.elements.get(elements)?;
    let len = kind.len();
    let bound = if REV { len.saturating_sub(1) } else { 0 };
    let hit = match kind.as_dense()? {
        DenseView::Empty => return Some(DenseHit::NOT_FOUND),
        DenseView::I32(data) => search_i32::<REV>(data, wanted, bound),
        DenseView::F64(data) => search_f64::<REV>(data, wanted, bound, mode),
        return None;
    let visited = if let Some(index) = hit.index() {
        if REV { len - index } else { index + 1 }
    } else {
        len
    };
        return None;
    Some(hit)
}

pub(crate) fn search_shortcut_fwd(
    vm: &mut Vm,
    array: Value,
    wanted: Value,
    mode: IndexEqMode,
) -> Value {
    let Some(hit) = shortcut_search::<false>(vm, array, wanted, mode) else {
        return Value::EMPTY;
    };
    let Some(hit) = shortcut_search::<true>(vm, array, wanted, IndexEqMode::StrictEq) else {
/// Shared dense search body; `bound` is the start index forward and the end index reverse.
fn dense_search<const REV: bool>(
    bound: u64,
    let Ok(bound) = u32::try_from(bound) else {
    let max = kind.len();
    if REV && max == 0 {
        return DenseHit::NOT_FOUND;
    }
    let bound = if REV { bound.min(max - 1) } else { bound };
    match kind.as_dense() {
        Some(DenseView::Empty) => DenseHit::NOT_FOUND,
        Some(DenseView::I32(data)) => search_i32::<REV>(data, search, bound),
        Some(DenseView::F64(data)) => search_f64::<REV>(data, search, bound, mode),
        None => DenseHit::BAIL,
pub(crate) fn search_dense_fwd(
    vm: &mut Vm,
    target: Value,
    search: Value,
    from: u64,
    len: u64,
    mode: IndexEqMode,
) -> DenseHit {
    dense_search::<false>(vm, target, search, from, len, mode)
}

    dense_search::<true>(vm, target, search, start, len, IndexEqMode::StrictEq)
    match elements.as_dense()? {
        DenseView::Empty => None,
        DenseView::I32(data) => search_i32::<false>(data, target, from).index(),
        DenseView::F64(data) => search_f64::<false>(data, target, from, mode).index(),
        DenseView::Values(data) => {
                find_number::<false>(slice, target, mode)
fn search_i32<const REV: bool>(data: &[i32], target: Value, bound: u32) -> DenseHit {
    let Some(slice) = bound_slice(data, bound, REV) else {
    let base = if REV { 0 } else { bound };
    find_i32::<REV>(slice, needle).map_or(DenseHit::NOT_FOUND, |rel| {
        DenseHit::found(base + rel as u32)
fn search_f64<const REV: bool>(
    data: &[f64],
    target: Value,
    bound: u32,
    mode: IndexEqMode,
) -> DenseHit {
    if number.is_nan() && (REV || mode == IndexEqMode::StrictEq) {
    let Some(slice) = bound_slice(data, bound, REV) else {
    let base = if REV { 0 } else { bound };
    let found = if number.is_nan() {
        slice.iter().position(|value| value.is_nan())
    } else {
        find_f64::<REV>(slice, number)
    };
    found.map_or(DenseHit::NOT_FOUND, |rel| {
        DenseHit::found(base + rel as u32)
    })
fn search_values<const REV: bool>(
    vm: &mut Vm,
    elements: ElementsId,
    bound: u32,
    proto: Option<ObjectId>,
    let proto_clear = single || crate::vm::inherits_no_index(vm, proto);
    let Some(DenseView::Values(data)) = vm.heap.elements.get_dense(elements) else {
        return DenseHit::NOT_FOUND;
    };
    let heap = &vm.heap;
    let Some(slice) = bound_slice(data, bound, REV) else {
        } else {
        };
        if find_u64::<false>(rest, Value::EMPTY.to_bits()).is_some() {
        DenseHit::found(if REV { rel as u32 } else { bound + rel as u32 })
    }
        NumTarget::Zero => find_zero::<REV>(slice),
        NumTarget::Float(float) => find_u64::<REV>(slice, float.to_bits()),
            if REV || mode == IndexEqMode::StrictEq {
            slice
                .iter()
                .position(|value| value.is_f64() && value.as_f64_unchecked().is_nan())
fn find_zero<const REV: bool>(slice: &[Value]) -> Option<usize> {
    if REV {
        slice.iter().rposition(|value| is_zero_value(*value))
    } else {
        slice.iter().position(|value| is_zero_value(*value))
    }

fn find_string<const REV: bool>(
    let matches = |value: Value| -> bool {
            return true;
            return false;
            return data.len() == target_len
                && string_matches_data(
                    strings,
                    data,
                    other_id,
                    target_id,
                    target_hash,
                    target_text,
                );
        }
        target_len <= 1 && static_string_matches(strings, other_id, target_id, target_len)
    };
    if REV {
    } else {
fn find_bigint<const REV: bool>(
    let matches = |value: Value| {
        value.to_bits() == target_bits
            || value
                .as_bigint()
                .is_some_and(|other_id| heap.bigint(other_id) == target_val)
    };
    if REV {
    } else {
/// Scans `slice` over `N`-wide chunks in `REV` order, then the tail.
#[inline(always)]
fn scan<const REV: bool, const N: usize, T>(
    slice: &[T],
    mask_of: impl Fn(&[T; N]) -> u32,
    matches: impl Fn(&T) -> bool,
    let (chunks, tail) = slice.as_chunks::<N>();
    let base = chunks.len() * N;
    if REV {
            return Some(base + offset);
        }
        for (index, chunk) in chunks.iter().enumerate().rev() {
            let mask = mask_of(chunk);
            if mask != 0 {
                return Some(index * N + mask.ilog2() as usize);
            }
        return None;
        let mask = mask_of(chunk);
        if mask != 0 {
            return Some(index * N + mask.trailing_zeros() as usize);
fn find_u64<const REV: bool>(slice: &[Value], target: u64) -> Option<usize> {
    scan::<REV, 4, Value>(
        slice,
        |chunk| u64_lane_mask4(chunk, target),
        |value| value.to_bits() == target,
    )
fn find_u64_pair<const REV: bool>(slice: &[Value], a: u64, b: u64) -> Option<usize> {
    scan::<REV, 2, Value>(
        slice,
        |chunk| u64_pair_mask2(chunk, a, b),
        |value| {
            let bits = value.to_bits();
            bits == a || bits == b
        },
    )
}

fn find_i32<const REV: bool>(slice: &[i32], needle: i32) -> Option<usize> {
    scan::<REV, 4, i32>(
        slice,
        |chunk| i32_lane_mask4(chunk, needle),
        |value| *value == needle,
    )
fn find_f64<const REV: bool>(slice: &[f64], needle: f64) -> Option<usize> {
    scan::<REV, 4, f64>(
        slice,
        |chunk| f64_lane_mask4(chunk, needle),
        |value| *value == needle,
    )
