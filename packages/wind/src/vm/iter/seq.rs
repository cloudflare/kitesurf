//! Canonical dense sequence: one bounds-checked view over packed elements and dense
//! `TypedArray` bytes, so iterating, unpacking and spreading share one element reader.
use crate::heap::{DenseView, ElementsKind, ObjHeader, ObjectKind};
/// A dense sequence of values: packed array elements or a local fixed-length value
/// `TypedArray`'s bytes. Holes and out-of-range slots read as `None`.
#[derive(Clone, Copy)]
pub(in crate::vm::iter) enum DenseSeq<'a> {
    Dense(DenseView<'a>),
    Typed { bytes: &'a [u8], kind: u8 },
}

impl<'a> DenseSeq<'a> {
    /// The dense sequence of an elements buffer. Sparse storage has none, and missing storage
    /// is an empty sequence.
    #[inline(always)]
    pub(in crate::vm::iter) fn of_elements(elements: Option<&'a ElementsKind>) -> Option<Self> {
        match elements {
            Some(ElementsKind::Sparse(_)) => None,
            Some(kind) => kind.as_dense().map(Self::Dense),
            None => Some(Self::Dense(DenseView::Empty)),
        }
    }

    /// The dense bytes of a local fixed-length value `TypedArray`. Detached, resized,
    /// external, subarray, and BigInt views have none.
    #[inline(always)]
    pub(in crate::vm::iter) fn of_typed_array(vm: &'a Vm, header: &ObjHeader) -> Option<Self> {
        let fast = (header.payload >> 32) as u32;
        let kind = (fast & 0xF) as u8;
        if fast == 0 || kind > crate::realm::TYPED_FLOAT64 {
            return None;
        }
        Some(Self::Typed { bytes, kind })
    }

    /// Reads one slot. A hole is `None`, like a slot past the end.
    #[inline(always)]
    pub(in crate::vm::iter) fn get(self, index: usize) -> Option<Value> {
        match self {
            Self::Dense(DenseView::Empty) => None,
            Self::Dense(DenseView::I32(data)) => data.get(index).map(|&v| Value::from_i32(v)),
            Self::Dense(DenseView::F64(data)) => data.get(index).map(|&v| Value::from_f64(v)),
            Self::Dense(DenseView::Values(data)) => {
                data.get(index).copied().filter(|value| !value.is_empty())
            }
            Self::Typed { bytes, kind } => read_dense_typed_elem(bytes, kind, index),
        }
    }

    /// Whether any of the first `upto` slots is a hole. Only boxed storage has holes.
    #[inline(always)]
    pub(in crate::vm::iter) fn has_hole(self, upto: usize) -> bool {
        match self {
            Self::Dense(DenseView::Values(data)) => data[..upto.min(data.len())]
                .iter()
                .any(|value| value.is_empty()),
            _ => false,
        }
    }
}

/// Bounds-checked position in a `DenseSeq`.
#[derive(Clone, Copy)]
pub(in crate::vm::iter) struct SeqCursor {
    index: usize,
}

impl SeqCursor {
    #[inline(always)]
    pub(in crate::vm::iter) fn new() -> Self {
        Self { index: 0 }
    }

    /// Reads the value at the cursor and moves past it.
    #[inline(always)]
    pub(in crate::vm::iter) fn take(&mut self, seq: DenseSeq<'_>) -> Option<Value> {
        let value = seq.get(self.index)?;
        self.index += 1;
        Some(value)
    }
}

pub(in crate::vm::iter) fn typed_array_step(
        && super::builtin::typed_array_is_intact(vm);
    super::charge_dense_spread(vm, len)?;
    Ok(Some(super::new_array(vm, elem_kind)))
    super::iter_gen::reserve_spread(out, len)?;
    super::charge_dense_spread(vm, len)?;
        && super::builtin::typed_array_is_intact(vm);
    let Some(len) = super::iter_gen::plain_typed_len(vm, id) else {
    super::iter_gen::reserve_spread(out, len as usize)?;
    super::charge_dense_spread(vm, len as usize)?;
        super::iter_gen::push_rooted(vm, out, item);
