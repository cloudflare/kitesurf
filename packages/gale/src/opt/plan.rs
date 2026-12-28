// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Decides where each floating value is computed: as late as all its hot uses allow, but not in a
//! loop that it does not depend on. What only cold code needs is computed there.
use super::ir::*;
use crate::emit::HELPERS;

pub struct Plan {
    /// Whether something needs the value.
    pub live: Vec<bool>,
    /// The block of each value. None for constants, parameters, and values that only cold code
    /// uses, which each cold block computes for itself.
    pub place: Vec<Option<At>>,
    /// Whether the value is kept in a local. Else its only hot use computes it.
    pub kept: Vec<bool>,
    /// Uses of any kind.
    pub uses: Vec<u32>,
    /// Whether the value is needed once, also when floating values are computed several times.
    pub once: Vec<bool>,
    /// Floating values of each block, arguments first.
    pub floats: Vec<Vec<Id>>,
    pub cold: Vec<bool>,
}

/// Helpers for what happens once or rarely: filling a cache, collecting, telling the collector.
const RARE: &[&str] = &[
    "h_deopt",
    "h_unwind",
    "h_gc",
    "h_failed",
    "h_wrote",
    "h_wrote_element",
    "h_wrote_upvalue",
    "h_fill_get",
    "h_fill_add",
    "h_fill_ctor",
    "h_fill_getter",
    "h_fill_setter",
    "h_fill_in",
    "h_fill_str",
    "h_fill_num",
    "h_global",
    "h_dict_get",
    "h_get_keyed",
    "h_cell_written",
    "h_close",
    "h_alloc",
    "h_push",
    "h_pop",
    "h_no_element",
    "h_no_argument",
    "h_forin_make",
    "h_forin_next",
    "h_iter_open_arr",
    "h_iter_skip_close",
    "h_close_scope",
];

pub fn cold_blocks(g: &Graph, order: &[At]) -> Vec<bool> {
    let rare = |v: &Id| match g.node(*v).op {
        Op::Spoiled => true,
        Op::Call(f) => {
            HELPERS.get(f as usize).is_some_and(|h| RARE.contains(&h.0))
                || super::memory::is_rare_stub(f)
        }
        _ => false,
    };
    let mut cold: Vec<bool> = g
        .blocks
        .iter()
        .map(|b| b.exit || b.body.iter().any(rare))
        .collect();
    for _ in 0..3 {
        for &b in order.iter().chain(order.iter().rev()) {
            let preds = &g.blocks[b].preds;
            let after = !preds.is_empty() && preds.iter().all(|&p| cold[p]);
            let mut next = g.succ(b).peekable();
            let before = next.peek().is_some() && next.all(|s| cold[s]);
            cold[b] |= after || before;
        }
    }
    cold[0] = false;
    cold
}

/// What has its place in a block. Before the pass that lets them float, all values are listed.
fn placed(g: &Graph, b: At) -> impl Iterator<Item = &Id> {
    let fixed = |v: &&Id| !g.node(**v).op.floats();
    g.blocks[b].body.iter().filter(fixed)
}

pub fn plan(g: &Graph, shape: &Shape) -> Plan {
    let n = g.nodes.len();
    let mut p = Plan {
        live: vec![false; n],
        place: vec![None; n],
        kept: vec![false; n],
        uses: vec![0; n],
        once: vec![false; n],
        floats: vec![Vec::new(); g.blocks.len()],
        cold: cold_blocks(g, &shape.order),
    };
    let mut work: Vec<Id> = Vec::new();
    for &b in &shape.order {
        let block = &g.blocks[b];
        for &v in block.phis.iter().chain(placed(g, b)) {
            p.place[v as usize] = Some(b);
        }
        work.extend(block.body.iter().filter(|&&v| g.node(v).op.acts()));
        match block.term {
            Term::If(v, ..) | Term::Return(v) => {
                p.uses[v as usize] += 1;
                work.push(v);
            }
            _ => {}
        }
    }
    let mut floats = Vec::new();
    let mut user: Vec<Id> = vec![NONE; n];
    while let Some(v) = work.pop() {
        if std::mem::replace(&mut p.live[v as usize], true) {
            continue;
        }
        if g.node(v).op.floats() {
            floats.push(v);
        }
        for &a in g.args(v) {
            p.uses[a as usize] += 1;
            user[a as usize] = v;
            work.push(a);
        }
    }
    let floats = arguments_first(g, floats);
    let single = |p: &Plan, v: Id| {
        let by = user[v as usize];
        p.uses[v as usize] == 1 && (by == NONE || !g.node(by).op.floats() || p.once[by as usize])
    };
    for &v in floats.iter().rev() {
        p.once[v as usize] = single(&p, v);
    }
    for v in 0..n as Id {
        if !g.node(v).op.floats() {
            p.once[v as usize] = single(&p, v);
        }
    }
    let early = earliest(g, shape, &p, &floats);
    let mut hot = Hot {
        shape,
        late: vec![None; n],
        count: vec![0; n],
        first: vec![None; n],
    };
    for &b in &shape.order {
        let block = &g.blocks[b];
        for &phi in block.phis.iter().filter(|&&v| p.live[v as usize]) {
            for (&a, &from) in g.args(phi).iter().zip(&block.preds) {
                hot.used(a, from, &p.cold);
            }
        }
        for &v in placed(g, b).filter(|&&v| p.live[v as usize]) {
            g.args(v).iter().for_each(|&a| hot.used(a, b, &p.cold));
        }
        if let Term::If(v, ..) | Term::Return(v) = block.term {
            hot.used(v, b, &p.cold);
        }
    }
    let mut home: Vec<Option<At>> = vec![None; n];
    // From the last to the first, so all uses of a value are known when its turn comes.
    for &v in floats.iter().rev() {
        let k = v as usize;
        if matches!(g.node(v).op, Op::Const | Op::Param) {
            continue;
        }
        let Some(late) = hot.late[k] else { continue };
        let (mut best, mut depth, mut b) = (late, shape.depth(late), late);
        while b != early[k] {
            b = shape.idom(b);
            if shape.depth(b) < depth && !p.cold[b] {
                (best, depth) = (b, shape.depth(b));
            }
        }
        home[k] = Some(best);
        p.kept[k] = hot.count[k] > 1 || hot.first[k] != Some(best);
        g.args(v).iter().for_each(|&a| hot.used(a, best, &p.cold));
    }
    for v in floats {
        let k = v as usize;
        p.place[k] = home[k];
        if let Some(b) = home[k] {
            p.floats[b].push(v);
        }
    }
    for &b in &shape.order {
        for &v in g.blocks[b].phis.iter().chain(placed(g, b)) {
            p.kept[v as usize] = p.live[v as usize] && g.node(v).ty != 0;
        }
    }
    p
}

/// The hot uses of each value: the nearest block that dominates them, how many there are, and the
/// block of the first that was found.
struct Hot<'a> {
    shape: &'a Shape,
    late: Vec<Option<At>>,
    count: Vec<u32>,
    first: Vec<Option<At>>,
}
impl Hot<'_> {
    fn used(&mut self, v: Id, b: At, cold: &[bool]) {
        if cold[b] {
            return;
        }
        let k = v as usize;
        self.count[k] += 1;
        self.first[k] = self.first[k].or(Some(b));
        self.late[k] = Some(self.late[k].map_or(b, |a| self.shape.common(a, b)));
    }
}
/// Orders values so that each comes after those it is made of.
fn arguments_first(g: &Graph, list: Vec<Id>) -> Vec<Id> {
    // 0 is untouched, 1 has its arguments on the way, 2 is done.
    let mut state = vec![0u8; g.nodes.len()];
    let mut out = Vec::with_capacity(list.len());
    let mut stack = Vec::new();
    for v in list {
        stack.push(v);
        while let Some(&v) = stack.last() {
            match state[v as usize] {
                0 => {
                    state[v as usize] = 1;
                    let open = |a: &&Id| g.node(**a).op.floats() && state[**a as usize] == 0;
                    let args: Vec<Id> = g.args(v).iter().filter(open).copied().collect();
                    stack.extend(args);
                }
                1 => {
                    state[v as usize] = 2;
                    out.push(v);
                    stack.pop();
                }
                _ => {
                    stack.pop();
                }
            }
        }
    }
    out
}
/// The first block where each floating value could be computed.
fn earliest(g: &Graph, shape: &Shape, p: &Plan, floats: &[Id]) -> Vec<At> {
    let mut early = vec![0; g.nodes.len()];
    for (v, place) in p.place.iter().enumerate() {
        early[v] = place.unwrap_or(0);
    }
    for &v in floats {
        let mut at = 0;
        for &a in g.args(v) {
            let b = early[a as usize];
            // The blocks of all arguments lie on one path from the entry.
            if shape.rank[b] > shape.rank[at] {
                at = b;
            }
        }
        early[v as usize] = at;
    }
    early
}
