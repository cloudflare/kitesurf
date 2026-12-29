/// Interns UTF-8 text into the Wind string arena without widening mostly-Latin-1 input to UTF-16.
/// Empty, single-ASCII, Latin-1, and long wide-block cases are all handled by `Heap::alloc_str`.
    vm.heap.alloc_str(text)
}

/// Interns an owned UTF-8 `String` into the Wind string arena without copying buffers >= 4 KiB.
/// Short strings keep inline/static paths while long inputs adopt or stream their buffer in place.
pub fn intern_string(vm: &mut Vm, text: String) -> StringId {
    vm.heap.alloc_string(text)
