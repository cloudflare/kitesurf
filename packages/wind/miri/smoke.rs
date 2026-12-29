// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[test]
fn smoke_holds() {
    assert!(cfg!(miri));
    let mut values = [10u64, 20, 30, 40];
    let ptr = values.as_mut_ptr();
    // SAFETY: offset 2 is inside the four-element array with no other live references.
    // The write and read both derive from `ptr` before any further borrow of `values`.
    let got = unsafe {
        *ptr.add(2) = 99;
        *ptr.add(2)
    };
    assert_eq!(got, 99);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(core::mem::size_of::<usize>(), 8);
    #[cfg(target_pointer_width = "32")]
    assert_eq!(core::mem::size_of::<usize>(), 4);
}

#[test]
fn smoke_ub_aliasing() {
    let mut value = 1u64;
    let ptr: *mut u64 = &mut value;
    // Write through a fresh mutable reference to invalidate `ptr` in Stacked Borrows.
    // The subsequent dereference must fail under Miri's default aliasing model.
    let alias = &mut value;
    *alias = 2;
    unsafe {
        *ptr = 3;
    }
    assert_eq!(value, 3);
}

#[test]
fn smoke_ub_uaf() {
    let mut cells = vec![1u64, 2, 3, 4];
    let stale = cells.as_mut_ptr();
    // Replace the backing allocation so `stale` points into freed memory like a moved cell table.
    // Dereferencing `stale` must be rejected by Miri as a use-after-free.
    let mut moved = Vec::with_capacity(cells.capacity() + 64);
    moved.extend_from_slice(&cells);
    cells = moved;
    let got = unsafe { *stale };
    assert_eq!(got, 1);
}
