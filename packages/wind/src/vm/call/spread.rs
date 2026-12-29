/// Copies validated dense elements into `regs[dst..dst + len]`, kept out of line so
/// callers stay branch-light.
pub(crate) fn copy_elements_to_regs(vm: &mut Vm, elements: ElementsId, dst: usize, len: usize) {
        ElementsKind::PackedValues(items) => {
            for (slot, &item) in slots.iter_mut().zip(items.iter()) {
                *slot = item;
            }
        }
