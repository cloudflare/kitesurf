// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The graph that the passes work on: values that are assigned once, and blocks with whatever has
//! a place in them.
use std::fmt::Write as _;

use crate::emit::{F32, F64, HELPERS, I32, I64};

pub type Id = u32;
pub type At = usize;
pub const NONE: Id = Id::MAX;

/// What a value is made of. The bytes are Wasm's opcodes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Op {
    /// `imm` is its position.
    Param,
    /// `imm` holds the bits.
    Const,
    One(u8),
    /// The conversions behind the prefix 0xFC, which never trap.
    Cut(u8),
    Two(u8),
    Select,
    /// One value for each way into the block, in the order of `Blk::preds`.
    Phi,
    /// `imm` is the offset.
    Load(u8),
    Store(u8),
    /// Writes its second argument, a constant, twice side by side.
    Fill,
    Call(u32),
    /// The builder knows that its argument is true.
    Assume,
    /// Whether the answer to question `imm` about its argument was noted before.
    Known,
    /// That answer.
    Recall,
    /// Notes the second argument as the answer.
    Note,
    /// See `SPOILED`.
    Spoiled,
    /// Read of a local, until the reader knows what is in it.
    Get,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Node {
    pub op: Op,
    /// Wasm's type, or 0 without a result.
    pub ty: u8,
    pub imm: u64,
    from: u32,
    count: u32,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Term {
    #[default]
    None,
    Jump(At),
    If(Id, At, At),
    Return(Id),
    /// Unreachable: the code before it has left.
    Stop,
}
#[derive(Clone, Debug, Default)]
pub struct Blk {
    pub phis: Vec<Id>,
    pub body: Vec<Id>,
    pub term: Term,
    pub preds: Vec<At>,
    /// Part of a way to the interpreter, from which nothing comes back.
    pub exit: bool,
}
#[derive(Clone, Debug, Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pool: Vec<Id>,
    pub blocks: Vec<Blk>,
}

impl Op {
    /// Whether the value depends on nothing but its arguments, so that it can be computed anywhere.
    pub fn floats(self) -> bool {
        match self {
            Op::Const | Op::Param | Op::One(_) | Op::Cut(_) | Op::Select => true,
            // Divisions trap.
            Op::Two(op) => !matches!(op, 0x6D..=0x70 | 0x7F..=0x82),
            _ => false,
        }
    }
    /// Whether it does more than to make a value.
    pub fn acts(self) -> bool {
        matches!(
            self,
            Op::Store(_) | Op::Fill | Op::Call(_) | Op::Assume | Op::Note | Op::Spoiled
        )
    }
    pub fn width(self) -> u32 {
        match self {
            Op::Load(0x28 | 0x2A | 0x34 | 0x35) | Op::Store(0x36 | 0x38 | 0x3E) => 4,
            Op::Load(0x2C | 0x2D | 0x30 | 0x31) | Op::Store(0x3A | 0x3C) => 1,
            Op::Load(0x2E | 0x2F | 0x32 | 0x33) | Op::Store(0x3B | 0x3D) => 2,
            Op::Fill => 16,
            _ => 8,
        }
    }
}
/// The type of the result of an instruction with one or two operands.
pub fn type_of(op: u8) -> Option<u8> {
    Some(match op {
        0x45..=0x66 | 0x67..=0x78 | 0xA7 | 0xC0 | 0xC1 => I32,
        0x79..=0x8A | 0xAC | 0xAD | 0xBD | 0xC2..=0xC4 => I64,
        0xB6 => F32,
        0x99..=0xA6 | 0xB7..=0xBB | 0xBF => F64,
        _ => return None,
    })
}
/// Whether an instruction has one operand.
pub fn is_unary(op: u8) -> bool {
    matches!(op, 0x45 | 0x50 | 0x67..=0x69 | 0x79..=0x7B | 0x99..=0x9F | 0xA7..=0xC4)
}

impl Graph {
    pub fn node(&self, v: Id) -> &Node {
        &self.nodes[v as usize]
    }
    pub fn args(&self, v: Id) -> &[Id] {
        let n = &self.nodes[v as usize];
        &self.pool[n.from as usize..(n.from + n.count) as usize]
    }
    pub fn args_mut(&mut self, v: Id) -> &mut [Id] {
        let n = &self.nodes[v as usize];
        &mut self.pool[n.from as usize..(n.from + n.count) as usize]
    }
    pub fn add(&mut self, op: Op, ty: u8, imm: u64, args: &[Id]) -> Id {
        let from = self.pool.len() as u32;
        self.pool.extend_from_slice(args);
        self.nodes.push(Node {
            op,
            ty,
            imm,
            from,
            count: args.len() as u32,
        });
        self.nodes.len() as Id - 1
    }
    /// Gives a value other arguments, also another number of them.
    pub fn set_args(&mut self, v: Id, args: &[Id]) {
        let from = self.pool.len() as u32;
        self.pool.extend_from_slice(args);
        let n = &mut self.nodes[v as usize];
        (n.from, n.count) = (from, args.len() as u32);
    }
    /// How large everything is, for `forget`.
    pub fn mark(&self) -> (usize, usize, usize) {
        (self.nodes.len(), self.pool.len(), self.blocks.len())
    }
    pub fn forget(&mut self, (nodes, pool, blocks): (usize, usize, usize)) {
        self.nodes.truncate(nodes);
        self.pool.truncate(pool);
        self.blocks.truncate(blocks);
    }
    pub fn block(&mut self) -> At {
        self.blocks.push(Blk::default());
        self.blocks.len() - 1
    }
    pub fn constant(&self, v: Id) -> Option<u64> {
        let n = self.node(v);
        (n.op == Op::Const).then_some(n.imm)
    }
    pub fn succ(&self, b: At) -> impl Iterator<Item = At> + use<> {
        let (x, y) = match self.blocks[b].term {
            Term::Jump(a) => (Some(a), None),
            Term::If(_, a, b) => (Some(a), Some(b)),
            _ => (None, None),
        };
        x.into_iter().chain(y)
    }
    /// Reachable blocks in reverse postorder.
    pub fn order(&self) -> Vec<At> {
        let mut post = Vec::new();
        let mut seen = vec![false; self.blocks.len()];
        seen[0] = true;
        let mut stack = vec![(0, self.succ(0))];
        while let Some((at, next)) = stack.last_mut() {
            if let Some(s) = next.next() {
                if !std::mem::replace(&mut seen[s], true) {
                    stack.push((s, self.succ(s)));
                }
            } else {
                post.push(*at);
                stack.pop();
            }
        }
        post.reverse();
        post
    }
    /// Notes the ways into each reachable block, each once: no block branches twice to another.
    pub fn link(&mut self) -> Vec<At> {
        let order = self.order();
        self.blocks.iter_mut().for_each(|b| b.preds.clear());
        for &b in &order {
            for s in self.succ(b) {
                self.blocks[s].preds.push(b);
            }
        }
        order
    }
    pub fn name(&self, v: Id) -> String {
        let n = self.node(v);
        match n.op {
            Op::Const if n.ty == F64 => format!("{:?}", f64::from_bits(n.imm)),
            Op::Const if n.ty == I32 && n.imm < 100_000 => format!("{}", n.imm),
            Op::Const => format!("{:#x}", n.imm),
            _ => format!("v{v}"),
        }
    }
    /// The graph as text, for whoever looks for a mistake.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for (b, block) in self.blocks.iter().enumerate() {
            if block.term == Term::None {
                continue;
            }
            let exit = if block.exit { " exit" } else { "" };
            let _ = writeln!(out, "b{b}{exit} from {:?}", block.preds);
            for &v in block.phis.iter().chain(&block.body) {
                let n = self.node(v);
                let args: Vec<_> = self.args(v).iter().map(|&a| self.name(a)).collect();
                let what = match n.op {
                    Op::One(op) | Op::Two(op) => mnemonic(op).to_owned(),
                    Op::Call(f) => HELPERS
                        .get(f as usize)
                        .map_or_else(|| format!("call {f}"), |h| h.0.to_owned()),
                    op => format!("{op:x?}"),
                };
                let _ = writeln!(out, "  v{v} = {what} {} +{:#x}", args.join(" "), n.imm);
            }
            let _ = match block.term {
                Term::If(c, y, n) => writeln!(out, "  if {} b{y} else b{n}", self.name(c)),
                Term::Return(v) => writeln!(out, "  return {}", self.name(v)),
                t => writeln!(out, "  {t:?}"),
            };
        }
        out
    }
}
fn mnemonic(op: u8) -> &'static str {
    match op {
        0x45 => "eqz",
        0x46 => "eq",
        0x47 => "ne",
        0x48 => "lt_s",
        0x49 => "lt_u",
        0x4A => "gt_s",
        0x4B => "gt_u",
        0x4C => "le_s",
        0x4D => "le_u",
        0x4E => "ge_s",
        0x4F => "ge_u",
        0x51 => "eq64",
        0x52 => "ne64",
        0x53 => "lt_s64",
        0x54 => "lt_u64",
        0x61..=0x66 => "compare_f",
        0x6A => "add",
        0x6B => "sub",
        0x6C => "mul",
        0x71 => "and",
        0x72 => "or",
        0x73 => "xor",
        0x74 => "shl",
        0x75 => "shr_s",
        0x76 => "shr_u",
        0x77 => "rotl",
        0x78 => "rotr",
        0x7C => "add64",
        0x7D => "sub64",
        0x7E => "mul64",
        0x83 => "and64",
        0x84 => "or64",
        0x86 => "shl64",
        0x88 => "shr_u64",
        0xA0 => "add_f",
        0xA1 => "sub_f",
        0xA2 => "mul_f",
        0xA3 => "div_f",
        0xA7 => "wrap",
        0xAC => "widen_s",
        0xAD => "widen_u",
        0xB7 => "to_f",
        0xBD => "bits_of_f",
        0xBF => "f_of_bits",
        _ => "?",
    }
}

/// The last block that is on every way to both. All are positions in the order.
fn meet(idom: &[usize], mut a: usize, mut b: usize) -> usize {
    while a != b {
        while a > b {
            a = idom[a];
        }
        while b > a {
            b = idom[b];
        }
    }
    a
}

/// Dominators and loops of a graph whose blocks are linked.
pub struct Shape {
    /// Position of each block in `order`, or `usize::MAX`.
    pub rank: Vec<usize>,
    pub order: Vec<At>,
    /// By position.
    idom: Vec<usize>,
    /// Header of the innermost loop around each block.
    pub inside: Vec<Option<At>>,
    /// The loop around each loop, by header.
    pub around: Vec<Option<At>>,
    /// Blocks of each loop in reverse postorder, headers first, inner loops included.
    pub loops: Vec<(At, Vec<At>)>,
}
impl Shape {
    pub fn new(g: &Graph, order: Vec<At>) -> Self {
        let mut rank = vec![usize::MAX; g.blocks.len()];
        order.iter().enumerate().for_each(|(i, &b)| rank[b] = i);
        let mut idom = vec![usize::MAX; order.len()];
        idom[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for i in 1..order.len() {
                let mut best = usize::MAX;
                for &p in &g.blocks[order[i]].preds {
                    let p = rank[p];
                    if idom[p] == usize::MAX {
                        continue;
                    }
                    best = if best == usize::MAX {
                        p
                    } else {
                        meet(&idom, p, best)
                    };
                }
                changed |= idom[i] != best;
                idom[i] = best;
            }
        }
        let mut s = Self {
            rank,
            order,
            idom,
            inside: vec![None; g.blocks.len()],
            around: vec![None; g.blocks.len()],
            loops: Vec::new(),
        };
        s.find_loops(g);
        s
    }
    fn find_loops(&mut self, g: &Graph) {
        // From the last header on, so inner loops come before those around them.
        for i in (0..self.order.len()).rev() {
            let h = self.order[i];
            let back = |p: &&At| self.rank[**p] >= i;
            let mut work: Vec<At> = g.blocks[h].preds.iter().filter(back).copied().collect();
            if work.is_empty() {
                continue;
            }
            let mut body = std::collections::HashSet::from([h]);
            while let Some(b) = work.pop() {
                if body.insert(b) {
                    work.extend(&g.blocks[b].preds);
                }
            }
            let mut body: Vec<At> = body.into_iter().collect();
            body.sort_unstable_by_key(|&b| self.rank[b]);
            for &b in &body {
                match self.inside[b] {
                    None => self.inside[b] = Some(h),
                    Some(_) if b != h && self.is_header(b) && self.around[b].is_none() => {
                        self.around[b] = Some(h);
                    }
                    Some(_) => {}
                }
            }
            self.loops.push((h, body));
        }
        self.loops.reverse();
    }
    pub fn is_header(&self, b: At) -> bool {
        self.inside[b] == Some(b)
    }
    pub fn reached(&self, b: At) -> bool {
        self.rank[b] != usize::MAX
    }
    pub fn idom(&self, b: At) -> At {
        self.order[self.idom[self.rank[b]]]
    }
    pub fn dominates(&self, a: At, mut b: At) -> bool {
        let top = self.rank[a];
        while self.rank[b] > top {
            b = self.idom(b);
        }
        a == b
    }
    /// The nearest block that dominates both.
    pub fn common(&self, a: At, b: At) -> At {
        let (mut a, mut b) = (self.rank[a], self.rank[b]);
        while a != b {
            if a > b {
                a = self.idom[a];
            } else {
                b = self.idom[b];
            }
        }
        self.order[a]
    }
    /// How many loops a block is in.
    pub fn depth(&self, b: At) -> usize {
        let mut n = 0;
        let mut at = self.inside[b];
        while let Some(h) = at {
            n += 1;
            at = self.around[h];
        }
        n
    }
    /// Blocks in an order that keeps each loop together, and the end of each loop there.
    pub fn nested(&self) -> (Vec<At>, std::collections::HashMap<At, usize>) {
        let mut out = Vec::new();
        let mut ends = std::collections::HashMap::new();
        self.lay(&self.order, None, &mut out, &mut ends);
        (out, ends)
    }
    fn lay(
        &self,
        list: &[At],
        within: Option<At>,
        out: &mut Vec<At>,
        ends: &mut std::collections::HashMap<At, usize>,
    ) {
        for &b in list {
            if self.inside[b] == within {
                out.push(b);
            } else if self.inside[b] == Some(b) && self.around[b] == within {
                let body = self.loops.iter().find(|l| l.0 == b).map(|l| &l.1[..]);
                self.lay(body.unwrap_or_default(), Some(b), out, ends);
                ends.insert(b, out.len());
            }
        }
    }
}
