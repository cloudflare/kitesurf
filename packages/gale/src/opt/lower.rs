// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Writes the graph as Wasm. Values that several places need get a local, the others are computed
//! where they are used.
use std::collections::HashMap;

use super::Res;
use super::ir::*;
use super::plan::Plan;
use crate::emit::{Block, Edge, F32, F64, I32, I64, Term as To, VOID, sleb, stitch, uleb};

struct Lower<'a> {
    g: &'a Graph,
    shape: &'a Shape,
    plan: &'a Plan,
    /// Locals after the parameters.
    types: Vec<u8>,
    params: u32,
    locals: Vec<Option<u32>>,
    /// Which kept values the code computed so far.
    done: Vec<bool>,
    /// The number of each way out.
    ways: HashMap<At, u32>,
    code: Vec<u8>,
    far: Vec<(usize, u32, u32)>,
    /// The cold block being written, whose values are its own.
    cold: Option<At>,
    /// The value that the last instruction put into a local.
    last: Option<(Id, usize)>,
}

pub fn lower(g: &Graph, shape: &Shape, plan: &Plan, params: usize) -> Res<(Vec<u8>, Vec<u8>)> {
    let mut l = Lower {
        g,
        shape,
        plan,
        types: Vec::new(),
        params: params as u32,
        locals: vec![None; g.nodes.len()],
        done: vec![false; g.nodes.len()],
        ways: HashMap::new(),
        code: Vec::new(),
        far: Vec::new(),
        cold: None,
        last: None,
    };
    let exits: Vec<At> = shape
        .order
        .iter()
        .copied()
        .filter(|&b| g.blocks[b].exit)
        .collect();
    for (k, &b) in exits.iter().enumerate() {
        l.ways.insert(b, k as u32);
    }
    // Blocks that continue the only block before them become one with it.
    let joined = |b: At| {
        let block = &g.blocks[b];
        block.preds.len() == 1 && !block.exit && {
            let p = block.preds[0];
            match g.blocks[p].term {
                Term::Jump(_) => true,
                Term::If(_, x, y) => g.blocks[if x == b { y } else { x }].exit,
                _ => false,
            }
        }
    };
    let mut blocks: Vec<Block> = Vec::new();
    let mut number: HashMap<At, usize> = HashMap::new();
    let mains: Vec<At> = shape
        .order
        .iter()
        .copied()
        .filter(|&b| !g.blocks[b].exit && !joined(b))
        .collect();
    for (k, &b) in mains.iter().enumerate() {
        number.insert(b, k);
    }
    for &start in &mains {
        let mut b = start;
        let term = loop {
            match l.block(b)? {
                Next::Same(next) => b = next,
                Next::End(term) => break term,
            }
        };
        let to = |at: At| number.get(&at).copied().ok_or("a jump into a block");
        let term = match term {
            After::End => To::End,
            After::Jump(at, moves) => To::Jump(Edge { to: to(at)?, moves }),
            After::If((a, x), (b, y)) => To::If(
                Edge {
                    to: to(a)?,
                    moves: x,
                },
                Edge {
                    to: to(b)?,
                    moves: y,
                },
            ),
        };
        blocks.push(Block {
            code: std::mem::take(&mut l.code),
            far: std::mem::take(&mut l.far),
            term,
        });
        l.last = None;
    }
    let mut stubs = Vec::new();
    for (k, &b) in exits.iter().enumerate() {
        l.cold = Some(b);
        l.body(b)?;
        match g.blocks[b].term {
            Term::Return(v) => {
                if !l.emit_tail(b)? {
                    l.value(v)?;
                    l.code.push(0x0F);
                }
            }
            Term::Jump(to) => {
                l.moves(b, to)?;
                let way = *l.ways.get(&to).ok_or("a way out comes back")? as usize;
                l.code.push(0x0C);
                uleb(&mut l.code, (way - k - 1) as u64);
            }
            Term::Stop => l.code.push(0x00),
            _ => return Err("a way out with a branch".into()),
        }
        l.last = None;
        stubs.push(std::mem::take(&mut l.code));
    }
    Ok((stitch(&blocks, &stubs)?, l.types))
}

enum After {
    End,
    Jump(At, Vec<u8>),
    If((At, Vec<u8>), (At, Vec<u8>)),
}
enum Next {
    /// The code goes on with this block.
    Same(At),
    End(After),
}

impl Lower<'_> {
    fn local(&mut self, v: Id) -> u32 {
        if let Some(l) = self.locals[v as usize] {
            return l;
        }
        let l = self.params + self.types.len() as u32;
        self.types.push(self.g.node(v).ty);
        self.locals[v as usize] = Some(l);
        l
    }
    fn get(&mut self, v: Id) {
        let l = self.local(v);
        self.code.push(0x20);
        uleb(&mut self.code, l.into());
    }
    fn set(&mut self, v: Id) {
        let (l, at) = (self.local(v), self.code.len());
        self.code.push(0x21);
        uleb(&mut self.code, l.into());
        self.last = Some((v, at));
    }
    /// Pushes a value.
    fn value(&mut self, v: Id) -> Res<()> {
        let n = *self.g.node(v);
        let k = v as usize;
        match n.op {
            Op::Const => {
                match n.ty {
                    I32 => {
                        self.code.push(0x41);
                        sleb(&mut self.code, i64::from(n.imm as u32 as i32));
                    }
                    I64 => {
                        self.code.push(0x42);
                        sleb(&mut self.code, n.imm as i64);
                    }
                    F32 => {
                        self.code.push(0x43);
                        self.code.extend((n.imm as u32).to_le_bytes());
                    }
                    F64 => {
                        self.code.push(0x44);
                        self.code.extend(n.imm.to_le_bytes());
                    }
                    _ => return Err("a constant of no type".into()),
                }
                return Ok(());
            }
            Op::Param => {
                self.code.push(0x20);
                uleb(&mut self.code, n.imm);
                return Ok(());
            }
            _ => {}
        }
        if !n.op.floats() {
            // A value that is stored for later uses also stays on the stack.
            if let Some((w, at)) = self.last
                && w == v
                && self.follows(at)
            {
                if self.plan.once[k] {
                    self.code.truncate(at);
                    self.last = None;
                    return Ok(());
                }
                if self.code[at] == 0x21 {
                    self.code[at] = 0x22;
                    self.last = None;
                    return Ok(());
                }
            }
            self.get(v);
            return Ok(());
        }
        // A cold block takes a value from hot code that is always there, and computes the others.
        let mut kept = self.plan.kept[k];
        if let Some(c) = self.cold {
            let there = |p: At| p != c && self.shape.dominates(p, c);
            if kept && self.plan.place[k].is_some_and(there) {
                self.get(v);
                return Ok(());
            }
            kept = false;
        }
        if kept && self.done[k] {
            self.get(v);
            return Ok(());
        }
        self.compute(v)?;
        if kept {
            let l = self.local(v);
            self.code.push(0x22);
            uleb(&mut self.code, l.into());
            self.done[k] = true;
        }
        Ok(())
    }
    /// Whether nothing came after the instruction at this position, which stores a local.
    fn follows(&self, at: usize) -> bool {
        let mut end = at + 1;
        while self.code.get(end).is_some_and(|b| b & 128 != 0) {
            end += 1;
        }
        end + 1 == self.code.len()
    }
    fn compute(&mut self, v: Id) -> Res<()> {
        let n = *self.g.node(v);
        let args = self.g.args(v);
        if let (Op::One(0x45), &[a]) = (n.op, args)
            && let Op::Two(op) = self.g.node(a).op
            && let Some(op) = opposite(op)
            && !self.plan.kept[a as usize]
        {
            for &x in self.g.args(a) {
                self.value(x)?;
            }
            self.code.push(op);
            return Ok(());
        }
        // `eq(x, 0)` is `eqz(x)`, which drops the constant and is one byte shorter.
        if let Op::Two(op @ (0x46 | 0x51)) = n.op
            && let &[a, b] = args
        {
            let eqz = if op == 0x46 { 0x45 } else { 0x50 };
            if self.g.constant(b) == Some(0) {
                self.value(a)?;
                self.code.push(eqz);
                return Ok(());
            }
            if self.g.constant(a) == Some(0) {
                self.value(b)?;
                self.code.push(eqz);
                return Ok(());
            }
        }
        for &a in args {
            self.value(a)?;
        }
        match n.op {
            Op::One(op) | Op::Two(op) => self.code.push(op),
            Op::Cut(op) => self.code.extend([0xFC, op]),
            Op::Select => self.code.push(0x1B),
            op => return Err(format!("{op:?} has a place")),
        }
        Ok(())
    }
    /// Whether a block's return is a call whose result it returns directly.
    fn tail_call(&self, b: At) -> Option<(Id, u32)> {
        let block = &self.g.blocks[b];
        let Term::Return(v) = block.term else {
            return None;
        };
        if block.body.last() != Some(&v)
            || !self.plan.live[v as usize]
            || self.plan.uses[v as usize] != 1
            || self.locals[v as usize].is_some()
        {
            return None;
        }
        let n = *self.g.node(v);
        if n.ty != I64 {
            return None;
        }
        let Op::Call(f) = n.op else {
            return None;
        };
        Some((v, f))
    }
    /// Emits a tail call for `b`'s return, or says that there is none.
    fn emit_tail(&mut self, b: At) -> Res<bool> {
        let Some((v, f)) = self.tail_call(b) else {
            return Ok(false);
        };
        for &a in self.g.args(v) {
            self.value(a)?;
        }
        self.code.push(0x12);
        uleb(&mut self.code, f.into());
        Ok(true)
    }
    /// Writes everything of a block but its end.
    fn body(&mut self, b: At) -> Res<()> {
        let g = self.g;
        let tail = self.tail_call(b).map(|(v, _)| v);
        for &v in &g.blocks[b].body {
            let n = *g.node(v);
            if !self.plan.live[v as usize]
                || matches!(n.op, Op::Assume | Op::Spoiled)
                || tail == Some(v)
            {
                continue;
            }
            // Before the pass that sorts them out, floating values are still in the list.
            if n.op.floats() {
                continue;
            }
            for &a in g.args(v) {
                self.value(a)?;
            }
            let mem = |code: &mut Vec<u8>, op: u8, align: u8| {
                code.extend([op, align]);
                uleb(code, n.imm);
            };
            match n.op {
                Op::Load(op) | Op::Store(op) => {
                    let align = match n.op.width() {
                        8 => 3,
                        4 => 2,
                        2 => 1,
                        _ => 0,
                    };
                    mem(&mut self.code, op, align);
                }
                Op::Fill => {
                    // The value is a constant, whose bytes the instruction holds twice.
                    let word = g
                        .constant(g.args(v)[1])
                        .ok_or("a fill without a constant")?;
                    self.fill(word, n.imm)?;
                }
                Op::Call(f) => {
                    self.code.push(0x10);
                    uleb(&mut self.code, f.into());
                }
                Op::Two(op) => self.code.push(op),
                op => return Err(format!("{op:?} in a block")),
            }
            if n.ty != 0 {
                if self.plan.uses[v as usize] == 0 {
                    self.code.push(0x1A);
                } else {
                    self.set(v);
                }
            }
        }
        Ok(())
    }
    /// Replaces the two arguments on the stack.
    fn fill(&mut self, word: u64, offset: u64) -> Res<()> {
        let mut constant = vec![0x42];
        sleb(&mut constant, word as i64);
        let at = self.code.len() - constant.len();
        if self.code[at..] != constant[..] {
            return Err("a fill without its constant".into());
        }
        self.code.truncate(at);
        self.code.extend([0xFD, 0x0C]);
        self.code.extend(word.to_le_bytes());
        self.code.extend(word.to_le_bytes());
        self.code.extend([0xFD, 0x0B, 3]);
        uleb(&mut self.code, offset);
        Ok(())
    }
    /// Gives the values at the start of `to` what they get on the way from `from`.
    fn moves(&mut self, from: At, to: At) -> Res<()> {
        let block = &self.g.blocks[to];
        let live: Vec<Id> = block
            .phis
            .iter()
            .copied()
            .filter(|&v| self.plan.live[v as usize])
            .collect();
        if live.is_empty() {
            return Ok(());
        }
        let way = block.preds.iter().position(|&p| p == from);
        let way = way.ok_or("a way that is not known")?;
        let mut set = Vec::new();
        for phi in live {
            let a = self.g.args(phi)[way];
            if a != phi {
                self.value(a)?;
                set.push(phi);
            }
        }
        for phi in set.into_iter().rev() {
            self.set(phi);
        }
        self.last = None;
        Ok(())
    }
    fn way(&mut self, from: At, to: At) -> Res<Vec<u8>> {
        let code = std::mem::take(&mut self.code);
        self.last = None;
        self.moves(from, to)?;
        Ok(std::mem::replace(&mut self.code, code))
    }
    fn block(&mut self, b: At) -> Res<Next> {
        let g = self.g;
        self.cold = self.plan.cold[b].then_some(b);
        self.body(b)?;
        for &v in &self.plan.floats[b] {
            if self.plan.kept[v as usize] && !self.done[v as usize] {
                self.compute(v)?;
                self.set(v);
                self.done[v as usize] = true;
            }
        }
        let alone = |to: At| g.blocks[to].preds.len() == 1;
        Ok(match g.blocks[b].term {
            Term::None => return Err("a block without an end".into()),
            Term::Stop => Next::End(After::End),
            Term::Return(v) => {
                if !self.emit_tail(b)? {
                    self.value(v)?;
                    self.code.push(0x0F);
                }
                Next::End(After::End)
            }
            Term::Jump(to) if g.blocks[to].exit => {
                self.moves(b, to)?;
                self.leave(0x0C, to, 0)?;
                Next::End(After::End)
            }
            Term::Jump(to) if alone(to) => {
                self.moves(b, to)?;
                Next::Same(to)
            }
            Term::Jump(to) => {
                let moves = self.way(b, to)?;
                Next::End(After::Jump(to, moves))
            }
            Term::If(c, x, y) => {
                let (left, right) = (g.blocks[x].exit, g.blocks[y].exit);
                if left || right {
                    let (out, on) = if left { (x, y) } else { (y, x) };
                    self.condition(c, !left)?;
                    self.leave_with(b, out)?;
                    if g.blocks[on].exit {
                        self.moves(b, on)?;
                        self.leave(0x0C, on, 0)?;
                        return Ok(Next::End(After::End));
                    }
                    if alone(on) {
                        self.moves(b, on)?;
                        return Ok(Next::Same(on));
                    }
                    let moves = self.way(b, on)?;
                    return Ok(Next::End(After::Jump(on, moves)));
                }
                let mut flipped = false;
                let mut cond = c;
                // Each `eqz` swaps the targets; peel all of them to test the value itself.
                while self.g.node(cond).op == Op::One(0x45) && !self.plan.kept[cond as usize] {
                    cond = self.g.args(cond)[0];
                    flipped = !flipped;
                }
                // A branch on `x != 0` already tests `x`, so the `ne` and its zero go.
                if !self.plan.kept[cond as usize]
                    && self.g.node(cond).op == Op::Two(0x47)
                    && let &[p, q] = self.g.args(cond)
                {
                    if self.g.constant(q) == Some(0) {
                        cond = p;
                    } else if self.g.constant(p) == Some(0) {
                        cond = q;
                    }
                }
                self.value(cond)?;
                let (a, b) = (self.way(b, x)?, self.way(b, y)?);
                // A negated condition swaps the targets instead of keeping its `eqz`.
                if flipped {
                    Next::End(After::If((y, b), (x, a)))
                } else {
                    Next::End(After::If((x, a), (y, b)))
                }
            }
        })
    }
    /// Pushes a condition, or its opposite.
    fn condition(&mut self, mut c: Id, mut not: bool) -> Res<()> {
        loop {
            if self.g.node(c).op == Op::One(0x45) && !self.plan.kept[c as usize] {
                let a = self.g.args(c)[0];
                if not {
                    c = a;
                    not = false;
                    continue;
                }
                if self.g.node(a).op == Op::One(0x45) && !self.plan.kept[a as usize] {
                    c = self.g.args(a)[0];
                    continue;
                }
            }
            break;
        }
        if !not {
            return self.value(c);
        }
        let n = self.g.node(c);
        let kept = self.plan.kept[c as usize];
        match n.op {
            Op::One(0x45) if !kept => {
                let a = self.g.args(c)[0];
                self.value(a)
            }
            Op::Two(op) if !kept && opposite(op).is_some() => {
                for &a in self.g.args(c) {
                    self.value(a)?;
                }
                self.code.extend(opposite(op));
                Ok(())
            }
            _ => {
                self.value(c)?;
                self.code.push(0x45);
                Ok(())
            }
        }
    }
    /// Leaves for `to` when the condition on the stack holds.
    fn leave_with(&mut self, from: At, to: At) -> Res<()> {
        let moves = self.way(from, to)?;
        if moves.is_empty() {
            return self.leave(0x0D, to, 0);
        }
        self.code.extend([0x04, VOID]);
        self.code.extend(moves);
        self.leave(0x0C, to, 1)?;
        self.code.push(0x0B);
        Ok(())
    }
    fn leave(&mut self, op: u8, to: At, nest: u32) -> Res<()> {
        let way = *self.ways.get(&to).ok_or("no such way out")?;
        self.code.push(op);
        self.far.push((self.code.len(), way, nest));
        self.last = None;
        Ok(())
    }
}
/// The comparison that is true when `op` is false.
pub fn opposite(op: u8) -> Option<u8> {
    Some(match op {
        0x46 | 0x51 | 0x61 => op + 1,
        0x47 | 0x52 | 0x62 => op - 1,
        0x48 | 0x49 | 0x53 | 0x54 => op + 6,
        0x4E | 0x4F | 0x59 | 0x5A => op - 6,
        0x4A | 0x4B | 0x55 | 0x56 => op + 2,
        0x4C | 0x4D | 0x57 | 0x58 => op - 2,
        _ => return None,
    })
}
