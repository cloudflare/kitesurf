// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The last step over a finished function. It gives locals that are never needed at the same time
//! the same number: every value has one of its own, and V8's first compiler keeps the state of all
//! of them at every branch, so a function with 11,000 took it 4 GB. It also tells V8 which branches
//! are hardly ever taken, so that their code is not in between the rest.
use std::collections::BTreeMap;

use crate::emit::{Func, HELPERS, uleb};

/// A stretch of code without branches: its first and last instruction and where it is entered from.
#[derive(Default)]
struct Block {
    first: u32,
    last: u32,
    from: Vec<u32>,
    /// It leaves compiled code, or does something that a place needs only once.
    rare: bool,
}
/// A `br_if` or `if`: where it is in the code, the block that it ends and the one after it.
struct Branch {
    from: usize,
    block: u32,
    next: u32,
    is_if: bool,
}
/// An open `block`, `loop` or `if`.
struct Label {
    /// The first block of a `loop`, where branches to it go.
    head: Option<u32>,
    /// The block that ends with the condition of an `if` without `else` so far.
    condition: Option<u32>,
    /// Blocks that branch to its end.
    from: Vec<u32>,
}
/// An instruction that reads or writes a local.
#[derive(Clone, Copy)]
struct Use {
    block: u32,
    at: u32,
    reads: bool,
}
/// Where the number of a local is in the code, and how many bytes it has.
struct Site {
    from: usize,
    len: usize,
    local: u32,
}
struct Reader<'a> {
    code: &'a [u8],
    at: usize,
}
impl Reader<'_> {
    fn byte(&mut self) -> Result<u8, String> {
        let byte = self
            .code
            .get(self.at)
            .copied()
            .ok_or("the code ends early")?;
        self.at += 1;
        Ok(byte)
    }
    fn uleb(&mut self) -> Result<u32, String> {
        let (mut value, mut shift) = (0u64, 0);
        loop {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return u32::try_from(value).map_err(|_| "a number is too large".into());
            }
            shift += 7;
        }
    }
    fn skip_leb(&mut self) -> Result<(), String> {
        while self.byte()? & 0x80 != 0 {}
        Ok(())
    }
    fn skip(&mut self, bytes: usize) {
        self.at += bytes;
    }
    fn skip_lebs(&mut self, n: usize) -> Result<(), String> {
        (0..n).try_for_each(|_| self.skip_leb())
    }
    /// Skips what follows an instruction that is neither a branch nor about locals.
    fn skip_operands(&mut self, op: u8) -> Result<(), String> {
        match op {
            0x01 | 0x1A | 0x1B | 0x45..=0xC4 | 0xD1 => Ok(()),
            // Calls, globals, tables, constants, references and the size of the memory.
            0x10 | 0x12 | 0x23..=0x26 | 0x3F..=0x42 | 0xD0 | 0xD2 => self.skip_leb(),
            0x11 | 0x13 | 0x28..=0x3E => self.skip_lebs(2),
            0x1C => {
                let n = self.uleb()?;
                self.skip_lebs(n as usize)
            }
            0x43 => {
                self.skip(4);
                Ok(())
            }
            0x44 => {
                self.skip(8);
                Ok(())
            }
            0xFB => match self.uleb()? {
                0x00 | 0x01 | 0x06 | 0x07 | 0x0B..=0x0E | 0x10 | 0x14..=0x17 => self.skip_leb(),
                0x02..=0x05 | 0x08..=0x0A | 0x11..=0x13 => self.skip_lebs(2),
                0x0F | 0x1A..=0x1E => Ok(()),
                other => Err(format!("unknown instruction 0xfb {other:#x}")),
            },
            0xFC => match self.uleb()? {
                0..=7 => Ok(()),
                9 | 11 | 13 | 15..=17 => self.skip_leb(),
                8 | 10 | 12 | 14 => self.skip_lebs(2),
                other => Err(format!("unknown instruction 0xfc {other:#x}")),
            },
            0xFD => match self.uleb()? {
                0..=11 | 92 | 93 => self.skip_lebs(2),
                12 | 13 => {
                    self.skip(16);
                    Ok(())
                }
                21..=34 => {
                    self.skip(1);
                    Ok(())
                }
                84..=91 => {
                    self.skip_lebs(2)?;
                    self.skip(1);
                    Ok(())
                }
                _ => Ok(()),
            },
            other => Err(format!("unknown instruction {other:#x}")),
        }
    }
}

/// The blocks of a function and what they do with its locals.
struct Flow {
    blocks: Vec<Block>,
    /// For each local that is no parameter, in the order of the code.
    uses: Vec<Vec<Use>>,
    sites: Vec<Site>,
    branches: Vec<Branch>,
    /// The code has a `loop`.
    has_loop: bool,
}
struct Builder {
    flow: Flow,
    labels: Vec<Label>,
    now: u32,
}
impl Builder {
    /// Ends the current block with the instruction at `at`.
    fn start(&mut self, at: u32, from: Vec<u32>) {
        let blocks = &mut self.flow.blocks;
        blocks[self.now as usize].last = at;
        self.now = blocks.len() as u32;
        blocks.push(Block {
            first: at + 1,
            from,
            ..Block::default()
        });
    }
    /// The current block, unless nothing leads to it.
    fn here(&self) -> Option<u32> {
        let empty = self.flow.blocks[self.now as usize].from.is_empty();
        (self.now == 0 || !empty).then_some(self.now)
    }
    fn branch(&mut self, depth: u32) {
        let Some(here) = self.here() else { return };
        // A branch out of all labels returns.
        let Some(to) = self.labels.len().checked_sub(1 + depth as usize) else {
            return;
        };
        match self.labels[to].head {
            Some(head) => self.flow.blocks[head as usize].from.push(here),
            None => self.labels[to].from.push(here),
        }
    }
    fn open(&mut self, head: Option<u32>, condition: Option<u32>) {
        self.labels.push(Label {
            head,
            condition,
            from: Vec::new(),
        });
    }
}
fn flow(code: &[u8], params: u32, locals: usize, stub: bool) -> Result<Flow, String> {
    let mut r = Reader { code, at: 0 };
    let mut b = Builder {
        flow: Flow {
            blocks: vec![Block::default()],
            uses: vec![Vec::new(); locals],
            sites: Vec::new(),
            branches: Vec::new(),
            has_loop: false,
        },
        labels: Vec::new(),
        now: 0,
    };
    let mut at = 0;
    while r.at < code.len() {
        let (from, block) = (r.at, b.now);
        let op = r.byte()?;
        match op {
            0x10 | 0x12 => {
                let rare = HELPERS
                    .get(r.uleb()? as usize)
                    .is_some_and(|h| is_rare(h.0, stub));
                b.flow.blocks[block as usize].rare |= rare;
                if op == 0x12 {
                    b.start(at, Vec::new());
                }
            }
            0x13 => {
                r.skip_lebs(2)?;
                b.start(at, Vec::new());
            }
            0x20..=0x22 => {
                let from = r.at;
                let local = r.uleb()?;
                if let Some(local) = local.checked_sub(params) {
                    b.flow.sites.push(Site {
                        from,
                        len: r.at - from,
                        local,
                    });
                    let uses = b.flow.uses.get_mut(local as usize);
                    uses.ok_or("no such local")?.push(Use {
                        block: b.now,
                        at,
                        reads: op == 0x20,
                    });
                }
            }
            0x02 => {
                r.skip_leb()?;
                b.open(None, None);
            }
            0x03 => {
                r.skip_leb()?;
                let from = b.here().into_iter().collect();
                b.start(at, from);
                b.open(Some(b.now), None);
                b.flow.has_loop = true;
            }
            0x04 => {
                r.skip_leb()?;
                let condition = b.here();
                b.start(at, condition.into_iter().collect());
                b.open(None, condition);
                b.flow.branches.push(Branch {
                    from,
                    block,
                    next: b.now,
                    is_if: true,
                });
            }
            0x05 => {
                let here = b.here();
                let label = b.labels.last_mut().ok_or("else without if")?;
                label.from.extend(here);
                let condition = label.condition.take();
                b.start(at, condition.into_iter().collect());
            }
            0x0B => {
                let here = b.here();
                let label = b.labels.pop().ok_or("an end too many")?;
                if label.head.is_none() {
                    let mut from = label.from;
                    from.extend(here);
                    from.extend(label.condition);
                    b.start(at, from);
                }
            }
            0x0C => {
                let to = r.uleb()?;
                b.branch(to);
                b.start(at, Vec::new());
            }
            0x0D | 0xD5 | 0xD6 => {
                let to = r.uleb()?;
                b.branch(to);
                let here = b.here().into_iter().collect();
                b.start(at, here);
                if op == 0x0D {
                    b.flow.branches.push(Branch {
                        from,
                        block,
                        next: b.now,
                        is_if: false,
                    });
                }
            }
            0x0E => {
                for _ in 0..=r.uleb()? {
                    let to = r.uleb()?;
                    b.branch(to);
                }
                b.start(at, Vec::new());
            }
            0x00 | 0x0F => {
                b.flow.blocks[block as usize].rare |= op == 0x00;
                b.start(at, Vec::new());
            }
            _ => r.skip_operands(op)?,
        }
        at += 1;
    }
    if !b.labels.is_empty() || r.at != code.len() {
        return Err("the code ends early".into());
    }
    b.flow.blocks[b.now as usize].last = at;
    Ok(b.flow)
}

/// Helpers that a place needs once, or when something is wrong.
fn is_rare(helper: &str, stub: bool) -> bool {
    const RARE: [&str; 7] = [
        "h_deopt",
        "h_failed",
        "h_unwind",
        "h_gc",
        "h_global",
        "h_cell_written",
        "h_toint32",
    ];
    const STUB: [&str; 13] = [
        "h_has_own",
        "h_get_elem",
        "h_set_named",
        "h_get_keyed",
        "h_get_named",
        "h_get_any",
        "h_call",
        "h_in",
        "h_get_private",
        "h_regexp_test",
        "h_str_affix",
        "h_str_index_of",
        "h_array_index_of",
    ];
    RARE.contains(&helper)
        || (stub && STUB.contains(&helper))
        || helper.starts_with("h_fill_")
        || helper.starts_with("h_wrote")
}
/// The branches that go one way hardly ever, by their place in the code, and whether that is the
/// way on (true) or the branch.
fn hints(flow: &Flow) -> Vec<(usize, bool)> {
    let blocks = &flow.blocks;
    let mut to: Vec<Vec<u32>> = vec![Vec::new(); blocks.len()];
    for (block, b) in blocks.iter().enumerate() {
        b.from
            .iter()
            .for_each(|&from| to[from as usize].push(block as u32));
    }
    // What only leads to rare code is rare too.
    let mut rare: Vec<bool> = blocks.iter().map(|b| b.rare).collect();
    let mut changed = true;
    while changed {
        changed = false;
        for block in (0..blocks.len()).rev() {
            if !rare[block] && !to[block].is_empty() && to[block].iter().all(|&t| rare[t as usize])
            {
                rare[block] = true;
                changed = true;
            }
        }
    }
    let mut hints = Vec::new();
    for branch in &flow.branches {
        // A branch that returns has no other block.
        let other = to[branch.block as usize]
            .iter()
            .find(|&&t| t != branch.next);
        let next = rare[branch.next as usize];
        if next != other.is_some_and(|&t| rare[t as usize]) {
            // An `if` goes on into its first arm when its condition holds.
            hints.push((branch.from, next != branch.is_if));
        }
    }
    hints
}

/// Marks blocks without clearing the marks for each local.
struct Marks(Vec<u32>, u32);
impl Marks {
    fn new(blocks: usize) -> Self {
        Self(vec![0; blocks], 0)
    }
    /// True for the first time.
    fn set(&mut self, block: u32) -> bool {
        std::mem::replace(&mut self.0[block as usize], self.1) != self.1
    }
    fn has(&self, block: u32) -> bool {
        self.0[block as usize] == self.1
    }
}
/// Where a local holds a value that something still reads, as first and last instructions.
fn live(
    blocks: &[Block],
    uses: &[Use],
    enters: &mut Marks,
    leaves: &mut Marks,
    writes: &mut Marks,
) -> Vec<(u32, u32)> {
    for marks in [&mut *enters, &mut *leaves, &mut *writes] {
        marks.1 += 1;
    }
    let mut list = Vec::new();
    let mut last = None;
    for u in uses {
        // The first use in a block decides whether the value comes from outside.
        if last.replace(u.block) != Some(u.block) && u.reads {
            enters.set(u.block);
            list.push(u.block);
        }
        if !u.reads {
            writes.set(u.block);
        }
    }
    let mut next = 0;
    while let Some(&block) = list.get(next) {
        next += 1;
        for &from in &blocks[block as usize].from {
            leaves.set(from);
            if !writes.has(from) && enters.set(from) {
                list.push(from);
            }
        }
    }
    // Blocks that only pass the value on, then those that use it.
    let mut spans: Vec<(u32, u32)> = list
        .iter()
        .filter(|&&b| leaves.has(b) && uses.binary_search_by_key(&b, |u| u.block).is_err())
        .map(|&b| (blocks[b as usize].first, blocks[b as usize].last))
        .collect();
    for group in uses.chunk_by(|a, b| a.block == b.block) {
        let block = &blocks[group[0].block as usize];
        let mut end = leaves.has(group[0].block).then_some(block.last);
        for u in group.iter().rev() {
            if u.reads {
                end = end.or(Some(u.at));
            } else {
                spans.push((u.at, end.take().unwrap_or(u.at)));
            }
        }
        if let Some(end) = end {
            spans.push((block.first, end));
        }
    }
    spans.sort_unstable();
    spans.dedup_by(|b, a| {
        let touch = b.0 <= a.1 + 1;
        if touch {
            a.1 = a.1.max(b.1);
        }
        touch
    });
    spans
}

/// Renumbers the locals of a finished function. Says how many there were and are.
pub fn share(f: &mut Func) -> Result<(usize, usize), String> {
    share_inner(f, false).map(|(was, is, _)| (was, is))
}
/// Renumbers a compiled JS function, and says whether its code has a loop.
pub fn share_js(f: &mut Func) -> Result<(usize, usize, bool), String> {
    share_inner(f, false)
}
/// Renumbers a fast-path stub, whose helper calls are rare.
pub fn share_stub(f: &mut Func) -> Result<(usize, usize), String> {
    share_inner(f, true).map(|(was, is, _)| (was, is))
}
fn share_inner(f: &mut Func, stub: bool) -> Result<(usize, usize, bool), String> {
    let params = f.params.len() as u32;
    let flow = flow(&f.code, params, f.locals.len(), stub)?;
    let has_loop = flow.has_loop;
    let n = flow.blocks.len();
    let mut marks = [(); 3].map(|()| Marks::new(n));
    let [enters, leaves, writes] = &mut marks;
    let mut order: Vec<usize> = (0..f.locals.len())
        .filter(|&l| !flow.uses[l].is_empty())
        .collect();
    // The most used ones get the lowest numbers, which take one byte.
    order.sort_by_key(|&l| std::cmp::Reverse(flow.uses[l].len()));
    let mut shared: Vec<(u8, BTreeMap<u32, u32>)> = Vec::new();
    let mut new = vec![u32::MAX; f.locals.len()];
    for l in order {
        let ty = f.locals[l];
        let spans = live(&flow.blocks, &flow.uses[l], enters, leaves, writes);
        let free = |taken: &BTreeMap<u32, u32>| {
            spans.iter().all(|&(first, last)| {
                taken
                    .range(..=last)
                    .next_back()
                    .is_none_or(|(_, &end)| end < first)
            })
        };
        let at = shared.iter().position(|(t, taken)| *t == ty && free(taken));
        let at = at.unwrap_or_else(|| {
            shared.push((ty, BTreeMap::new()));
            shared.len() - 1
        });
        shared[at].1.extend(spans);
        new[l] = at as u32;
    }
    let mut code = Vec::with_capacity(f.code.len());
    let mut done = 0;
    let mut hints = hints(&flow).into_iter().peekable();
    f.hints.clear();
    // The code before a branch gets shorter or longer with the numbers of its locals.
    let mut moved = |until: usize, old: usize, new: usize| {
        while let Some((from, likely)) = hints.next_if(|h| h.0 < until) {
            f.hints.push(((from + new - old) as u32, likely));
        }
    };
    for site in &flow.sites {
        moved(site.from, done, code.len());
        code.extend_from_slice(&f.code[done..site.from]);
        uleb(&mut code, u64::from(params + new[site.local as usize]));
        done = site.from + site.len;
    }
    moved(usize::MAX, done, code.len());
    code.extend_from_slice(&f.code[done..]);
    let before = f.locals.len();
    f.locals = shared.into_iter().map(|(t, _)| t).collect();
    f.code = code;
    Ok((before, f.locals.len(), has_loop))
}
