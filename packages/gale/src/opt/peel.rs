// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Copies inner loops, so that the copy that runs most needs few checks. The first round is
//! separate: it checks and loads what does not change, and an exit there still has the right state.
//! Cold ways that change what is known never come back into the loop. They finish their round in a
//! third copy, and then start over with a first round.
use std::collections::{BTreeMap, HashMap};

use super::ir::*;
use super::lift::{Access, Variable, settle};
use super::memory::{Effect, Kind, effects};
use super::plan::cold_blocks;
use wind::vm::gale::rt::CLEAN;

/// Loops with more values than this stay as they are.
const LARGEST: usize = 4000;
/// Loops up to this size divert every cold call out of the hot copy.
const TIGHT: usize = 1500;

/// A copy of the blocks of a loop, and of its values.
struct Version {
    blocks: HashMap<At, At>,
    values: HashMap<Id, Id>,
}
impl Version {
    fn of(&self, v: Id) -> Id {
        self.values.get(&v).copied().unwrap_or(v)
    }
}
/// What each phi gets, by the block that it comes from.
type Joins = HashMap<Id, Vec<(At, Id)>>;

pub fn peel(g: &mut Graph, shape: &Shape) -> usize {
    let cold = cold_blocks(g, &shape.order);
    let mut has_inner = vec![false; g.blocks.len()];
    for (h, _) in &shape.loops {
        if cold[*h] {
            continue;
        }
        let mut around = shape.around[*h];
        while let Some(p) = around {
            has_inner[p] = true;
            around = shape.around[p];
        }
    }
    let mut joins = Joins::new();
    for &b in &shape.order {
        for &phi in &g.blocks[b].phis {
            let from = g.blocks[b].preds.iter().copied();
            joins.insert(phi, from.zip(g.args(phi).iter().copied()).collect());
        }
    }
    // For each value of a copied loop: the loop, and the block and value in each version.
    let mut copied: BTreeMap<Id, Vec<(At, Id)>> = BTreeMap::new();
    let mut count = 0;
    for (h, body) in &shape.loops {
        if has_inner[*h] || cold[*h] {
            continue;
        }
        let mut blocks = body.clone();
        let inside: std::collections::HashSet<At> = body.iter().copied().collect();
        let mut all = inside.clone();
        for &b in &shape.order[shape.rank[*h]..] {
            let block = &g.blocks[b];
            if block.exit && block.preds.iter().all(|p| all.contains(p)) {
                all.insert(b);
                blocks.push(b);
            }
        }
        let size: usize = blocks.iter().map(|&b| g.blocks[b].body.len()).sum();
        let hot = |b: &&At| !cold[**b];
        if size > LARGEST || body.iter().filter(hot).any(|&b| spoils(g, b, true)) {
            continue;
        }
        count += 1;
        // The ways that leave the loop for the slow copy, and those that leave the first round too.
        let back = tainted(g, shape, body, &cold, |b| {
            spoils(g, b, false) || (size <= TIGHT && calls(g, b))
        });
        let early = tainted(g, shape, body, &cold, |b| lacks(g, b));
        let first = version(g, &blocks, &mut joins);
        let needs_rest = back.iter().chain(&early).any(|&(_, to)| to != *h);
        let rest = needs_rest.then(|| version(g, &blocks, &mut joins));
        // Into the loop from outside, and back to its start after the slow rest of a round.
        let start = first.blocks[h];
        let outside: Vec<At> = g.blocks[*h]
            .preds
            .iter()
            .copied()
            .filter(|p| !inside.contains(p))
            .collect();
        for p in outside {
            turn(g, p, *h, start);
        }
        for (&b, &twin) in &first.blocks {
            if g.succ(b).any(|s| s == *h) {
                turn(g, twin, start, *h);
            }
        }
        if let Some(rest) = &rest {
            for (&b, &twin) in &rest.blocks {
                if g.succ(b).any(|s| s == *h) {
                    turn(g, twin, rest.blocks[h], start);
                }
            }
        }
        for &(from, to) in &back {
            if to == *h {
                turn(g, from, to, start);
            } else {
                let rest = rest.as_ref().expect("a rest copy for a way in the loop");
                turn(g, from, to, rest.blocks[&to]);
            }
        }
        for &(from, to) in &early {
            if to == *h {
                turn(g, first.blocks[&from], *h, start);
            } else {
                let rest = rest.as_ref().expect("a rest copy for a way in the loop");
                turn(g, first.blocks[&from], first.blocks[&to], rest.blocks[&to]);
            }
        }
        // Where values come from now, for every way that may exist.
        let versions: Vec<&Version> = std::iter::once(&first).chain(&rest).collect();
        for &phi in &g.blocks[*h].phis.clone() {
            let old = joins[&phi].clone();
            let ways = |v: &Version| -> Vec<(At, Id)> {
                let inner = old.iter().filter(|x| inside.contains(&x.0));
                inner.map(|x| (v.blocks[&x.0], v.of(x.1))).collect()
            };
            let entry = old.iter().filter(|x| !inside.contains(&x.0)).copied();
            let mut begin: Vec<(At, Id)> = entry.collect();
            begin.extend(rest.iter().flat_map(ways));
            joins.insert(first.of(phi), begin);
            let more = ways(&first);
            joins.entry(phi).or_default().extend(more);
        }
        // Cold ways pass their values to the copy they now jump to.
        for &(from, to) in &back {
            let early = early.contains(&(from, to));
            for &phi in &g.blocks[to].phis.clone() {
                let arg = joins[&phi].iter().find(|x| x.0 == from).map(|x| x.1);
                let way = arg.map(|v| (from, v));
                let early_arg = arg.filter(|_| early);
                let copied = early_arg.map(|v| (first.blocks[&from], first.of(v)));
                let target = if to == *h {
                    first.of(phi)
                } else {
                    let rest = rest.as_ref().expect("a rest copy for a way in the loop");
                    rest.of(phi)
                };
                let list = joins.entry(target).or_default();
                list.extend(way);
                list.extend(copied);
            }
        }
        // Blocks after the loop are entered from each version.
        let mut after: Vec<At> = blocks.iter().flat_map(|&b| g.succ(b)).collect();
        after.retain(|b| !all.contains(b) && !versions.iter().any(|v| is_copy(v, *b)));
        after.sort_unstable();
        after.dedup();
        for b in after {
            let old = g.blocks[b].preds.clone();
            for v in &versions {
                let twins = old.iter().filter_map(|p| v.blocks.get(p));
                g.blocks[b].preds.extend(twins);
            }
            for &phi in &g.blocks[b].phis.clone() {
                let old = joins[&phi].clone();
                let list = joins.entry(phi).or_default();
                for v in &versions {
                    let inner = old.iter().filter(|x| v.blocks.contains_key(&x.0));
                    list.extend(inner.map(|x| (v.blocks[&x.0], v.of(x.1))));
                }
            }
        }
        for &b in &blocks {
            for &v in g.blocks[b].phis.iter().chain(&g.blocks[b].body) {
                let twins = versions.iter().map(|x| (x.blocks[&b], x.of(v)));
                copied.insert(v, std::iter::once((b, v)).chain(twins).collect());
            }
        }
    }
    if count > 0 {
        repair(g, joins, &copied);
    }
    count
}
fn is_copy(v: &Version, b: At) -> bool {
    v.blocks.values().any(|&x| x == b)
}
/// Whether a block calls anything at all.
fn calls(g: &Graph, b: At) -> bool {
    let is = |v: &Id| matches!(g.node(*v).op, Op::Call(_));
    g.blocks[b].body.iter().any(is)
}
/// Whether a block calls something that changes what a loop could keep.
fn spoils(g: &Graph, b: At, everything: bool) -> bool {
    let harmless = |e: &Effect| {
        matches!(
            e,
            Effect::Counters
                | Effect::Flags(CLEAN)
                | Effect::All(Kind::Bits | Kind::Regs | Kind::Frames)
        )
    };
    g.blocks[b].body.iter().any(|&v| match g.node(v).op {
        Op::Call(f) if everything => effects(f).contains(&Effect::Everything),
        Op::Call(f) => !effects(f).iter().all(harmless),
        Op::Spoiled => !everything,
        _ => false,
    })
}
/// Whether a block says that its way lacks what others know.
fn lacks(g: &Graph, b: At) -> bool {
    let is = |v: &Id| g.node(*v).op == Op::Spoiled;
    g.blocks[b].body.iter().any(is)
}
/// The ways on which cold code after a bad block comes back to the others.
fn tainted(
    g: &Graph,
    shape: &Shape,
    body: &[At],
    cold: &[bool],
    is_bad: impl Fn(At) -> bool,
) -> Vec<(At, At)> {
    let mut bad: std::collections::HashSet<At> = std::collections::HashSet::new();
    let mut out = Vec::new();
    for &b in body {
        let before = || g.blocks[b].preds.iter().any(|p| bad.contains(p));
        if cold[b] && (is_bad(b) || before()) {
            bad.insert(b);
            let to = g.succ(b).filter(|&s| !cold[s] && shape.reached(s));
            out.extend(to.map(|s| (b, s)));
        }
    }
    out
}
fn turn(g: &mut Graph, from: At, old: At, new: At) {
    let to = |b: At| if b == old { new } else { b };
    g.blocks[from].term = match g.blocks[from].term {
        Term::Jump(b) => Term::Jump(to(b)),
        Term::If(c, x, y) => Term::If(c, to(x), to(y)),
        t => t,
    };
}
/// Copies these blocks. Ways between them stay between the copies.
fn version(g: &mut Graph, blocks: &[At], joins: &mut Joins) -> Version {
    let first = g.blocks.len();
    let mut v = Version {
        blocks: (0..)
            .map(|k| first + k)
            .zip(blocks)
            .map(|(b, &a)| (a, b))
            .collect(),
        values: HashMap::new(),
    };
    for &b in blocks {
        for &x in g.blocks[b]
            .phis
            .clone()
            .iter()
            .chain(&g.blocks[b].body.clone())
        {
            let n = *g.node(x);
            let args = g.args(x).to_vec();
            v.values.insert(x, g.add(n.op, n.ty, n.imm, &args));
        }
    }
    for &b in blocks {
        let old = g.blocks[b].clone();
        let list = |ids: &[Id]| ids.iter().map(|&x| v.of(x)).collect::<Vec<_>>();
        let (phis, body) = (list(&old.phis), list(&old.body));
        for &w in &body {
            for a in g.args_mut(w) {
                *a = v.of(*a);
            }
        }
        for (&phi, &w) in old.phis.iter().zip(&phis) {
            let inner = joins[&phi].iter().filter(|x| v.blocks.contains_key(&x.0));
            let ways = inner.map(|x| (v.blocks[&x.0], v.of(x.1))).collect();
            joins.insert(w, ways);
        }
        let to = |b: At| v.blocks.get(&b).copied().unwrap_or(b);
        g.blocks.push(Blk {
            phis,
            body,
            exit: old.exit,
            term: match old.term {
                Term::Jump(t) => Term::Jump(to(t)),
                Term::If(c, x, y) => Term::If(v.of(c), to(x), to(y)),
                Term::Return(x) => Term::Return(v.of(x)),
                t => t,
            },
            preds: Vec::new(),
        });
    }
    v
}

/// Links the blocks again. A value that is used where it does not come from one version for sure
/// gets a new one where the ways meet.
fn repair(g: &mut Graph, joins: Joins, copied: &BTreeMap<Id, Vec<(At, Id)>>) {
    let order = g.link();
    for &b in &order {
        for phi in g.blocks[b].phis.clone() {
            let list = &joins[&phi];
            let of = |p: &At| list.iter().rev().find(|x| x.0 == *p).map(|x| x.1);
            let args: Vec<Id> = g.blocks[b]
                .preds
                .iter()
                .map(|p| of(p).expect("a value for each way"))
                .collect();
            g.set_args(phi, &args);
        }
    }
    let shape = Shape::new(g, order);
    let mut origin: HashMap<Id, (Id, At)> = HashMap::new();
    for (&v, list) in copied {
        for &(b, w) in list {
            origin.insert(w, (v, b));
        }
    }
    let mut vars: BTreeMap<Id, Variable> = BTreeMap::new();
    // A use needs no repair when the version of the value that it names always comes first.
    let mut read = |g: &mut Graph, v: Id, block: At| -> Id {
        let Some(&(v0, home)) = origin.get(&v) else {
            return v;
        };
        if shape.reached(home) && shape.dominates(home, block) {
            return v;
        }
        let ty = g.node(v).ty;
        let hole = g.add(Op::Get, ty, 0, &[]);
        let var = vars.entry(v0).or_insert_with(|| Variable {
            ty,
            ..Variable::default()
        });
        var.reads.push(Access {
            block,
            order: usize::MAX,
            value: hole,
        });
        hole
    };
    for &b in &shape.order {
        let block = g.blocks[b].clone();
        for phi in block.phis {
            for (k, &p) in block.preds.iter().enumerate() {
                let v = read(g, g.args(phi)[k], p);
                g.args_mut(phi)[k] = v;
            }
        }
        for v in block.body {
            for k in 0..g.args(v).len() {
                let a = read(g, g.args(v)[k], b);
                g.args_mut(v)[k] = a;
            }
        }
        if let Term::If(v, ..) | Term::Return(v) = block.term {
            let new = read(g, v, b);
            if let Term::If(v, ..) | Term::Return(v) = &mut g.blocks[b].term {
                *v = new;
            }
        }
    }
    for (v, var) in &mut vars {
        let nothing = g.add(Op::Const, var.ty, 0, &[]);
        let begin = (0, nothing);
        for &(block, value) in copied[v].iter().chain([&begin]) {
            var.writes.push(Access {
                block,
                order: 0,
                value,
            });
        }
    }
    settle(g, &shape, vars.into_values().collect());
}
