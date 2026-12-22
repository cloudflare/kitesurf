// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs two instructions of one kind at once. The operands of the second one are read from its
//! own word, and the position moves past it only when it is done as well.

use super::dispatch_cold::{Pin, own_inline_get};
use crate::compiler::bytecode::{IcKind, decode_a, decode_b, decode_bx, decode_c};

#[inline(always)]
pub(super) fn move_pair(pin: &Pin, word: u32, base: usize, pc: &mut u32) {
    let next = pin.second_word(*pc - 1);
    for word in [word, next] {
        let value = pin.reg(base + usize::from(decode_bx(word)));
        pin.set_reg(base + usize::from(decode_a(word)), value);
    }
    *pc += 1;
}

/// `false` when the first read needs a slower path. When only the second one does, the loop
/// finds it next and runs it as usual.
#[inline(always)]
pub(super) fn get_prop_pair(pin: &Pin, word: u32, base: usize, pc: &mut u32) -> bool {
    if !read_own(pin, word, base) {
        return false;
    }
    if read_own(pin, pin.second_word(*pc - 1), base) {
        *pc += 1;
    }
    true
}

#[inline(always)]
fn read_own(pin: &Pin, word: u32, base: usize) -> bool {
    let cache = pin.ic_at(decode_c(word));
    let object = pin.reg(base + usize::from(decode_b(word))).as_object();
    let Some(id) = object.filter(|_| cache.aux & 0xFF == IcKind::OwnInline as u32) else {
        return false;
    };
    let Some(value) = own_inline_get(pin, cache, id) else {
        return false;
    };
    pin.set_reg(base + usize::from(decode_a(word)), value);
    true
}
