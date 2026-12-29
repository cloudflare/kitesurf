use crate::heap::{DenseView, ElementsKind, ObjectKind};
use super::generic::{array_concat_is_default, array_species_is_default, slice_source_elements};
enum Part {
    All(Option<ElementsId>),
    let mut parts: SmallVec<[Part; 8]> = SmallVec::new();
    let mut length = 0u64;
                length = length.saturating_add(1);
            Part::All(elements) => {
                let kind = part_kind(vm, *elements);
                length = length.saturating_add(kind.len() as u64);
                integers &= matches!(kind.as_dense(), Some(DenseView::I32(_) | DenseView::Empty));
        if length > u64::from(MAX_DENSE_ARRAY_LEN) {
            return None;
        }
    let length = length as usize;
                Part::All(elements) => {
                    if let Some(DenseView::I32(data)) = part_kind(vm, *elements).as_dense() {
                        joined.extend_from_slice(data);
                    }
                Part::All(elements) => part_kind(vm, *elements).append_to(&mut joined),
    if matches!(kind.as_dense(), Some(DenseView::Values(_))) {
/// The elements buffer of a part, or empty for an array without elements.
fn part_kind(vm: &Vm, elements: Option<ElementsId>) -> &ElementsKind {
    elements
        .and_then(|id| vm.heap.elements.get(id))
        .unwrap_or(&EMPTY_ELEMENTS)
}

fn part(vm: &Vm, item: Value) -> Option<Part> {
        let whole =
            plain_object::read(vm, id, SPREADABLE)?.is_none_or(|value| value.is_undefined());
        return Some(Part::All(None));
    match kind.as_dense()? {
        DenseView::Values(data) if data.iter().any(|value| value.is_empty()) => None,
        _ => Some(Part::All(Some(elements))),
    let dense = kind.as_dense()?;
    let len = dense.len() as u32;
    match dense {
        DenseView::Empty => Some((ElementsKind::Empty, 0)),
        DenseView::I32(data) => {
            let sub = &data[lo..hi];
        DenseView::F64(data) => {
        DenseView::Values(data) => {
    match (lk.as_dense()?, rk.as_dense()?) {
        (DenseView::Empty, DenseView::Empty) => Some(ElementsKind::Empty),
        (DenseView::I32(a), DenseView::I32(b)) => Some(join_i32(a, b, len)),
        (DenseView::I32(a), DenseView::Empty) | (DenseView::Empty, DenseView::I32(a)) => {
            Some(join_i32(a, &[], len))
        }
        (DenseView::F64(a), DenseView::F64(b)) => Some(join_f64(a, b, len)),
        (DenseView::F64(a), DenseView::Empty) | (DenseView::Empty, DenseView::F64(a)) => {
            Some(join_f64(a, &[], len))
        }
        (DenseView::Values(a), DenseView::Values(b)) => join_values(a, b, len),
        (DenseView::Values(a), DenseView::Empty) | (DenseView::Empty, DenseView::Values(a)) => {
            join_values(a, &[], len)
        }
    if matches!(sliced.as_dense(), Some(DenseView::Values(_))) {
        let Some(DenseView::I32(slice)) = vm.heap.elements.get(id)?.as_dense() else {
            return None;
    if matches!(kind.as_dense(), Some(DenseView::Values(_))) {
