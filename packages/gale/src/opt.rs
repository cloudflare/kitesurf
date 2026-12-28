// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The optimizer. It reads the builder's code of one function back into a graph, improves that, and
//! writes Wasm again. A function that it does not understand keeps the builder's code.
mod ir;
mod lift;
mod lower;
mod memory;
mod peel;
mod plan;
mod state;
mod values;
mod walk;

use crate::emit::Block;
pub use memory::World;

/// V8 takes 50,000 in one function.
const MOST_LOCALS: usize = 49_000;

type Res<T> = Result<T, String>;

/// A pseudo instruction of the builder: the condition on the stack is true. Wasm has none with this
/// number.
pub const ASSUME: u8 = 0xE0;
/// More of these: whether an answer was noted, the answer, and noting one. A number behind the
/// opcode is the question, and a value on the stack what it is about.
pub const KNOWN: u8 = 0xE1;
pub const RECALL: u8 = 0xE2;
pub const NOTE: u8 = 0xE3;
/// This way has no answer that lasts, so it must not go on where others rely on one.
pub const SPOILED: u8 = 0xE4;
/// Set in the numbers of questions about the elements of an array. The answers are 32-bit numbers
/// and hold until an array changes.
pub const ABOUT_ARRAY: u32 = 1 << 30;

/// One function as the builder leaves it. The code of `stubs` follows that of the blocks, and each
/// can go on in a later one.
pub struct Input<'a> {
    pub blocks: &'a [Block],
    pub stubs: &'a [Vec<u8>],
    pub params: &'a [u8],
    pub locals: &'a [u8],
    /// How many parameters another compiled function has.
    pub inner: &'a dyn Fn(u32) -> usize,
    pub world: &'a World,
    /// Whether to take the first round out of loops.
    pub peel: bool,
    /// Whether to describe the graph.
    pub tell: bool,
}
pub struct Better {
    pub code: Vec<u8>,
    pub locals: Vec<u8>,
    pub story: String,
}

/// The function's code and the types of its locals.
pub fn optimize(input: &Input<'_>) -> Res<Better> {
    let mut story = String::new();
    let mut g = lift::lift(input)?;
    if input.tell {
        story.push_str(&g.text());
    }
    let order = g.link();
    let mut shape = ir::Shape::new(&g, order);
    if input.peel && peel::peel(&mut g, &shape) > 0 {
        shape = ir::Shape::new(&g, g.order());
    }
    let g = walk::walk(&g, &shape, input.world);
    if input.tell {
        story.push_str("\n======== after\n");
        story.push_str(&g.text());
    }
    let shape = ir::Shape::new(&g, g.order());
    let plan = plan::plan(&g, &shape);
    let (code, locals) = lower::lower(&g, &shape, &plan, input.params.len())?;
    if input.params.len() + locals.len() > MOST_LOCALS {
        return Err("too many locals".into());
    }
    Ok(Better {
        code,
        locals,
        story,
    })
}
