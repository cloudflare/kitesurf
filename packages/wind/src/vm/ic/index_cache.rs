use super::proto_cache::watch;
use crate::vm::prop_policy::computes_properties;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Names {
#[cfg(test)]
pub(super) fn cached_names(vm: &Vm, start: ObjectId) -> Option<Names> {
    let shift = u32::BITS - INDEX_CHAINS.trailing_zeros();
    let base = ((start.raw().wrapping_mul(0x9E37_79B1) >> shift) as usize) & !1;
    let epoch = vm.heap.shapes.global_proto_epoch_u32();
    let raw = start.raw();
    let indices = &vm.proto_cache.indices;
    [base, base + 1]
        .into_iter()
        .find(|&w| indices[w].start == raw && indices[w].epoch == epoch)
        .map(|w| indices[w].names)
}

