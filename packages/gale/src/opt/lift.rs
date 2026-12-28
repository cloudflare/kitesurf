// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Reads the builder's Wasm back into a graph. Locals become values, `if` becomes blocks, and the
//! ways to the interpreter become blocks from which nothing comes back.
use std::collections::BTreeMap;

use super::ir::*;
use super::{ABOUT_ARRAY, ASSUME, Input, KNOWN, NOTE, RECALL, Res, SPOILED};
use crate::emit::{F32, F64, HELPERS, I32, I64, Term as From, VOID};

/// A read of a local or a write to it. The number orders those of one block.
#[derive(Clone, Copy, Debug)]
pub struct Access {
    pub block: At,
    pub order: usize,
    pub value: Id,
}
/// A variable that is not a value yet: `reads` are placeholders of type `Op::Get`.
#[derive(Clone, Debug, Default)]
pub struct Variable {
    pub ty: u8,
    pub writes: Vec<Access>,
    pub reads: Vec<Access>,
}

struct Arm {
    /// Block after the construct, and the one for `else` while that has not begun.
    join: At,
    other: Option<At>,
    ty: u8,
    height: usize,
    values: Vec<(At, Id)>,
    /// Whether the code around the construct is reached at all, and the code after it.
    alive: bool,
    goes_on: bool,
}
struct Lift<'a> {
    input: &'a Input<'a>,
    g: Graph,
    vars: Vec<Variable>,
    /// Arguments of the values that an `if` leaves on the stack, by where they come from.
    joins: BTreeMap<Id, Vec<(At, Id)>>,
    first: Vec<Option<At>>,
    stubs: Vec<At>,
    cur: At,
    /// Nothing gets here, for example after a jump.
    dead: bool,
    stack: Vec<Id>,
    order: usize,
    zero: Id,
}

pub fn lift(input: &Input<'_>) -> Res<Graph> {
    let types = input.params.iter().chain(input.locals);
    let mut l = Lift {
        input,
        g: Graph::default(),
        vars: types
            .map(|&ty| Variable {
                ty,
                ..Variable::default()
            })
            .collect(),
        joins: BTreeMap::new(),
        first: vec![None; input.blocks.len()],
        stubs: Vec::new(),
        cur: 0,
        dead: false,
        stack: Vec::new(),
        order: 0,
        zero: 0,
    };
    let entry = l.g.block();
    l.zero = l.g.add(Op::Const, I32, 0, &[]);
    for (k, var) in l.vars.iter_mut().enumerate() {
        let value = if k < input.params.len() {
            l.g.add(Op::Param, var.ty, k as u64, &[])
        } else {
            l.g.add(Op::Const, var.ty, 0, &[])
        };
        var.writes.push(Access {
            block: entry,
            order: 0,
            value,
        });
    }
    for _ in input.stubs {
        let b = l.g.block();
        l.g.blocks[b].exit = true;
        l.stubs.push(b);
    }
    let start = l.block_of(0);
    l.g.blocks[entry].term = Term::Jump(start);
    let mut work = vec![0];
    let mut seen = vec![false; input.blocks.len()];
    while let Some(b) = work.pop() {
        if std::mem::replace(&mut seen[b], true) {
            continue;
        }
        l.builder_block(b, &mut work)?;
    }
    for (k, code) in input.stubs.iter().enumerate() {
        l.begin(l.stubs[k]);
        l.code(code, &[], Some(k))?;
        if !l.dead {
            return Err("a way out comes back".into());
        }
    }
    let Lift {
        mut g, vars, joins, ..
    } = l;
    let order = g.link();
    for (phi, from) in joins {
        let b = g.nodes[phi as usize].imm as usize;
        let of = |p: &At| from.iter().find(|x| x.0 == *p).map(|x| x.1);
        let args: Option<Vec<Id>> = g.blocks[b].preds.iter().map(of).collect();
        // A block that nothing reaches has no ways in.
        g.set_args(phi, &args.ok_or("a way without a value")?);
        g.nodes[phi as usize].imm = 0;
    }
    let shape = Shape::new(&g, order);
    settle(&mut g, &shape, vars);
    Ok(g)
}

/// Finds out what each read of a variable gives, with new values where ways meet.
pub fn settle(g: &mut Graph, shape: &Shape, vars: Vec<Variable>) {
    let frontier = frontiers(g, shape);
    let mut is: Vec<Id> = (0..g.nodes.len() as Id).collect();
    for var in vars {
        if var.reads.is_empty() {
            continue;
        }
        let mut writes: BTreeMap<At, Vec<Access>> = BTreeMap::new();
        for w in var.writes.into_iter().filter(|w| shape.reached(w.block)) {
            writes.entry(w.block).or_default().push(w);
        }
        // Where different writes can meet.
        let mut meets: BTreeMap<At, Id> = BTreeMap::new();
        let mut work: Vec<At> = writes.keys().copied().collect();
        while let Some(b) = work.pop() {
            for &m in frontier.get(&b).into_iter().flatten() {
                if meets.insert(m, NONE).is_none() {
                    work.push(m);
                }
            }
        }
        let last = |b: At, before: usize| {
            let list = writes.get(&b)?;
            let fit = list.iter().filter(|w| w.order < before);
            fit.max_by_key(|w| w.order).map(|w| w.value)
        };
        let mut open: Vec<At> = Vec::new();
        let mut find = |g: &mut Graph, open: &mut Vec<At>, mut b: At, mut before: usize| loop {
            if let Some(v) = last(b, before) {
                return v;
            }
            if let Some(phi) = meets.get_mut(&b) {
                if *phi == NONE {
                    *phi = g.add(Op::Phi, var.ty, 0, &[]);
                    g.blocks[b].phis.push(*phi);
                    open.push(b);
                }
                return *phi;
            }
            b = shape.idom(b);
            before = usize::MAX;
        };
        for r in &var.reads {
            if shape.reached(r.block) {
                is[r.value as usize] = find(g, &mut open, r.block, r.order);
            }
        }
        let mut done = 0;
        while done < open.len() {
            let b = open[done];
            done += 1;
            let preds = g.blocks[b].preds.clone();
            let args: Vec<Id> = preds
                .iter()
                .map(|&p| find(g, &mut open, p, usize::MAX))
                .collect();
            let phi = find(g, &mut open, b, 0);
            g.set_args(phi, &args);
        }
    }
    let of = |mut v: Id| {
        while let Some(&w) = is.get(v as usize)
            && w != v
        {
            v = w;
        }
        v
    };
    for v in 0..g.nodes.len() as Id {
        for a in g.args_mut(v) {
            *a = of(*a);
        }
    }
    for b in &mut g.blocks {
        b.body
            .retain(|&v| is.get(v as usize).is_none_or(|&w| w == v));
        match &mut b.term {
            Term::If(v, ..) | Term::Return(v) => *v = of(*v),
            _ => {}
        }
    }
}
/// For each block, where its writes meet others: the ends of what it dominates.
fn frontiers(g: &Graph, shape: &Shape) -> BTreeMap<At, Vec<At>> {
    let mut out: BTreeMap<At, Vec<At>> = BTreeMap::new();
    for &b in &shape.order {
        if g.blocks[b].preds.len() < 2 {
            continue;
        }
        let top = shape.idom(b);
        for &p in &g.blocks[b].preds {
            let mut at = p;
            while at != top {
                let list = out.entry(at).or_default();
                if list.last() != Some(&b) {
                    list.push(b);
                }
                at = shape.idom(at);
            }
        }
    }
    out
}

/// Reads numbers and opcodes.
struct Bytes<'a> {
    code: &'a [u8],
    at: usize,
}
impl Bytes<'_> {
    fn byte(&mut self) -> Res<u8> {
        self.at += 1;
        let b = self.code.get(self.at - 1).copied();
        b.ok_or_else(|| "code ends in an instruction".into())
    }
    fn uleb(&mut self) -> Res<u64> {
        let (mut v, mut s) = (0, 0);
        loop {
            let b = self.byte()?;
            v |= u64::from(b & 127) << s;
            s += 7;
            if b < 128 {
                return Ok(v);
            }
        }
    }
    fn sleb(&mut self) -> Res<i64> {
        let (mut v, mut s) = (0i64, 0);
        loop {
            let b = self.byte()?;
            v |= i64::from(b & 127) << s;
            s += 7;
            if b < 128 {
                return Ok(if s < 64 && b & 64 != 0 {
                    v | -1 << s
                } else {
                    v
                });
            }
        }
    }
    fn word(&mut self) -> Res<u64> {
        let mut v = 0;
        for k in 0..8 {
            v |= u64::from(self.byte()?) << (8 * k);
        }
        Ok(v)
    }
}

impl Lift<'_> {
    fn block_of(&mut self, b: usize) -> At {
        if let Some(at) = self.first[b] {
            return at;
        }
        let at = self.g.block();
        self.first[b] = Some(at);
        at
    }
    fn begin(&mut self, b: At) {
        self.cur = b;
        self.dead = false;
        self.stack.clear();
    }
    fn end(&mut self, term: Term) {
        if !self.dead {
            self.g.blocks[self.cur].term = term;
        }
        self.dead = true;
    }
    fn builder_block(&mut self, b: usize, work: &mut Vec<usize>) -> Res<()> {
        let start = self.block_of(b);
        self.begin(start);
        let block = &self.input.blocks[b];
        let far: Vec<(usize, u32)> = block.far.iter().map(|f| (f.0, f.1)).collect();
        self.code(&block.code, &far, None)?;
        match &block.term {
            From::Open => return Err(format!("block {b} was left open")),
            From::End => self.end(Term::Stop),
            From::Jump(e) => {
                self.code(&e.moves, &[], None)?;
                let to = self.block_of(e.to);
                self.end(Term::Jump(to));
                work.push(e.to);
            }
            From::If(yes, no) => {
                let c = self.pop(I32)?;
                let (y, n) = (self.g.block(), self.g.block());
                self.end(Term::If(c, y, n));
                for (at, e) in [(y, yes), (n, no)] {
                    self.begin(at);
                    self.code(&e.moves, &[], None)?;
                    let to = self.block_of(e.to);
                    self.end(Term::Jump(to));
                    work.push(e.to);
                }
            }
        }
        if self.stack.is_empty() {
            Ok(())
        } else {
            Err("something is left on the stack".into())
        }
    }
    fn pop(&mut self, ty: u8) -> Res<Id> {
        match self.stack.pop() {
            Some(v) => Ok(v),
            // Behind a jump the stack has whatever the code wants.
            None if self.dead => Ok(self.g.add(Op::Const, ty, 0, &[])),
            None => Err("empty stack".into()),
        }
    }
    fn make(&mut self, op: Op, ty: u8, imm: u64, args: &[Id]) -> Id {
        let v = self.g.add(op, ty, imm, args);
        if !self.dead && op != Op::Const {
            self.g.blocks[self.cur].body.push(v);
        }
        v
    }
    fn push(&mut self, op: Op, ty: u8, imm: u64, args: &[Id]) {
        let v = self.make(op, ty, imm, args);
        self.stack.push(v);
    }
    fn write(&mut self, local: u64, value: Id) -> Res<()> {
        let var = self.vars.get_mut(local as usize).ok_or("no such local")?;
        self.order += 1;
        if !self.dead {
            var.writes.push(Access {
                block: self.cur,
                order: self.order,
                value,
            });
        }
        Ok(())
    }
    /// Reads code. `far` says where the ways out go, except in the code of such a way itself, which
    /// is number `stub`.
    fn code(&mut self, code: &[u8], far: &[(usize, u32)], stub: Option<usize>) -> Res<()> {
        let mut r = Bytes { code, at: 0 };
        let mut arms: Vec<Arm> = Vec::new();
        while r.at < code.len() {
            let op = r.byte()?;
            match op {
                0x00 => self.end(Term::Stop),
                0x04 => {
                    let ty = r.byte()?;
                    let c = self.pop(I32)?;
                    let (yes, no, join) = (self.g.block(), self.g.block(), self.g.block());
                    let alive = !self.dead;
                    self.end(Term::If(c, yes, no));
                    arms.push(Arm {
                        join,
                        other: Some(no),
                        ty,
                        height: self.stack.len(),
                        values: Vec::new(),
                        alive,
                        goes_on: false,
                    });
                    (self.cur, self.dead) = (yes, !alive);
                }
                0x05 | 0x0B => {
                    let mut arm = arms.pop().ok_or("`end` without `if`")?;
                    if arm.ty != VOID {
                        let v = self.pop(arm.ty)?;
                        if !self.dead {
                            arm.values.push((self.cur, v));
                        }
                    }
                    self.stack.truncate(arm.height);
                    arm.goes_on |= !self.dead;
                    self.end(Term::Jump(arm.join));
                    if op == 0x05 {
                        let no = arm.other.take().ok_or("two times `else`")?;
                        (self.cur, self.dead) = (no, !arm.alive);
                        arms.push(arm);
                        continue;
                    }
                    if let Some(no) = arm.other {
                        self.g.blocks[no].term = Term::Jump(arm.join);
                        arm.goes_on = arm.alive;
                    }
                    (self.cur, self.dead) = (arm.join, !arm.goes_on);
                    if arm.ty != VOID {
                        let phi = self.g.add(Op::Phi, arm.ty, arm.join as u64, &[]);
                        if !self.dead {
                            self.g.blocks[arm.join].phis.push(phi);
                            self.joins.insert(phi, arm.values);
                        }
                        self.stack.push(phi);
                    }
                }
                0x0C | 0x0D => {
                    let to = match stub {
                        Some(k) => k + 1 + r.uleb()? as usize,
                        None => {
                            let to = far.iter().find(|f| f.0 == r.at);
                            to.ok_or("a jump to nowhere")?.1 as usize
                        }
                    };
                    let to = *self.stubs.get(to).ok_or("no such way out")?;
                    if op == 0x0C {
                        self.end(Term::Jump(to));
                    } else {
                        let c = self.pop(I32)?;
                        let next = self.g.block();
                        let dead = self.dead;
                        self.end(Term::If(c, to, next));
                        (self.cur, self.dead) = (next, dead);
                    }
                }
                0x0F => {
                    let v = self.pop(I64)?;
                    self.end(Term::Return(v));
                }
                0x10 => {
                    let f = r.uleb()? as u32;
                    self.call(f)?;
                }
                0x1A => {
                    self.pop(I32)?;
                }
                0x1B => {
                    let c = self.pop(I32)?;
                    let (b, a) = (self.pop(I64)?, self.pop(I64)?);
                    self.push(Op::Select, self.g.node(a).ty, 0, &[a, b, c]);
                }
                0x20 => {
                    let local = r.uleb()?;
                    let ty = self.vars.get(local as usize).ok_or("no such local")?.ty;
                    let v = self.make(Op::Get, ty, local, &[]);
                    self.order += 1;
                    if !self.dead {
                        self.vars[local as usize].reads.push(Access {
                            block: self.cur,
                            order: self.order,
                            value: v,
                        });
                    }
                    self.stack.push(v);
                }
                0x21 | 0x22 => {
                    let local = r.uleb()?;
                    let v = self.pop(I32)?;
                    self.write(local, v)?;
                    if op == 0x22 {
                        self.stack.push(v);
                    }
                }
                0x28..=0x35 => {
                    r.byte()?;
                    let offset = r.uleb()?;
                    let a = self.pop(I32)?;
                    let ty = match op {
                        0x28 | 0x2C..=0x2F => I32,
                        0x29 | 0x30..=0x35 => I64,
                        0x2A => F32,
                        0x2B => F64,
                        _ => return Err("unknown load".into()),
                    };
                    self.push(Op::Load(op), ty, offset, &[a]);
                }
                0x36..=0x3E => {
                    r.byte()?;
                    let offset = r.uleb()?;
                    let v = self.pop(I64)?;
                    let a = self.pop(I32)?;
                    self.make(Op::Store(op), 0, offset, &[a, v]);
                }
                0x41 => {
                    let v = r.sleb()? as u32;
                    self.push(Op::Const, I32, v.into(), &[]);
                }
                0x42 => {
                    let v = r.sleb()? as u64;
                    self.push(Op::Const, I64, v, &[]);
                }
                0x44 => {
                    let v = r.word()?;
                    self.push(Op::Const, F64, v, &[]);
                }
                0xFC => {
                    let op = r.byte()?;
                    let ty = match op {
                        0x02 => I32,
                        0x06 => I64,
                        _ => return Err(format!("conversion {op}")),
                    };
                    let v = self.pop(F64)?;
                    self.push(Op::Cut(op), ty, 0, &[v]);
                }
                0xFD => {
                    // Only `alloc` writes vectors: a constant, then where to.
                    if r.byte()? != 0x0C {
                        return Err("a vector instruction".into());
                    }
                    let (low, high) = (r.word()?, r.word()?);
                    if low != high || [r.byte()?, r.byte()?, r.byte()?] != [0xFD, 0x0B, 3] {
                        return Err("a vector instruction".into());
                    }
                    let offset = r.uleb()?;
                    let a = self.pop(I32)?;
                    let v = self.g.add(Op::Const, I64, low, &[]);
                    self.make(Op::Fill, 0, offset, &[a, v]);
                }
                ASSUME => {
                    let v = self.pop(I32)?;
                    self.make(Op::Assume, 0, 0, &[v]);
                }
                KNOWN | RECALL => {
                    let question = r.uleb()?;
                    let about = self.pop(I32)?;
                    if op == KNOWN {
                        self.push(Op::Known, I32, question, &[about]);
                    } else {
                        let array = question as u32 & ABOUT_ARRAY != 0;
                        let ty = if array { I32 } else { I64 };
                        self.push(Op::Recall, ty, question, &[about]);
                    }
                }
                SPOILED => {
                    self.make(Op::Spoiled, 0, 0, &[]);
                }
                NOTE => {
                    let question = r.uleb()?;
                    let answer = self.pop(I64)?;
                    let about = self.pop(I32)?;
                    self.make(Op::Note, 0, question, &[about, answer]);
                }
                op => {
                    let ty = type_of(op).ok_or_else(|| format!("instruction {op:#x}"))?;
                    if is_unary(op) {
                        let v = self.pop(I32)?;
                        self.push(Op::One(op), ty, 0, &[v]);
                    } else {
                        let b = self.pop(ty)?;
                        let a = self.pop(ty)?;
                        self.push(Op::Two(op), ty, 0, &[a, b]);
                    }
                }
            }
        }
        if arms.is_empty() {
            Ok(())
        } else {
            Err("`if` without `end`".into())
        }
    }
    fn call(&mut self, f: u32) -> Res<()> {
        let (count, ty) = match HELPERS.get(f as usize) {
            Some((_, params, results)) => (params.len(), results.first().copied().unwrap_or(0)),
            None => {
                let count = (self.input.inner)(f - HELPERS.len() as u32);
                let at = f.wrapping_sub(self.input.world.call_any);
                let ty = if matches!(at, 1 | 3 | 7 | 9 | 10 | 11 | 12 | 13) {
                    I32
                } else {
                    I64
                };
                (count, ty)
            }
        };
        let mut args = Vec::new();
        for _ in 0..count {
            args.push(self.pop(I32)?);
        }
        args.reverse();
        if ty == 0 {
            self.make(Op::Call(f), 0, 0, &args);
        } else {
            self.push(Op::Call(f), ty, 0, &args);
        }
        Ok(())
    }
}
