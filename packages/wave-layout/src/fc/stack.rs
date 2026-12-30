//! Stack space guard for recursive layout.

/// Whether too little stack is left to lay out one more level of boxes. The linker puts the stack
/// at the start of the memory and it grows down, so an address in it is the number of bytes left.
#[cfg(target_arch = "wasm32")]
#[inline]
pub(crate) fn stack_is_low() -> bool {
    const RESERVE: usize = 64 * 1024;
    let marker = 0u8;
    (std::hint::black_box(&raw const marker) as usize) < RESERVE
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn stack_is_low() -> bool {
    false
}
