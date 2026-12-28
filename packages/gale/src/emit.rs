// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wasm encoding: instruction bytes, helper imports, and structured control flow from a graph of
//! blocks.
use std::collections::BTreeMap;

pub use wind::vm::gale::emit::{F32, F64, HELPERS, I32, I64, VOID, helper, sleb, uleb};

/// A block's code. Branches to code at the end of the function are filled in once the nesting is
/// known.
#[derive(Default, Debug)]
pub struct Block {
    pub code: Vec<u8>,
    /// Position, stub, and how many constructs of the block's own are open there.
    pub far: Vec<(usize, u32, u32)>,
    pub term: Term,
}
#[derive(Default, Debug)]
pub enum Term {
    #[default]
    Open,
    /// The code leaves the function by itself.
    End,
    Jump(Edge),
    /// The code leaves the condition on the stack.
    If(Edge, Edge),
}
#[derive(Debug, Default)]
pub struct Edge {
    pub to: usize,
    pub moves: Vec<u8>,
}
impl Block {
    fn succ(&self) -> Vec<usize> {
        match &self.term {
            Term::Jump(e) => vec![e.to],
            Term::If(a, b) => vec![a.to, b.to],
            _ => vec![],
        }
    }
}

enum Label {
    Loop(usize),
    Before(usize),
    If,
}
struct Stitch<'a> {
    blocks: &'a [Block],
    order: BTreeMap<usize, usize>,
    children: BTreeMap<usize, Vec<usize>>,
    merges: Vec<bool>,
    headers: Vec<bool>,
    labels: Vec<Label>,
    out: Vec<u8>,
}

/// The nearest block on every path to both, by their numbers in reverse postorder.
fn common_dominator(idom: &[Option<usize>], mut a: usize, mut b: usize) -> usize {
    while a != b {
        while a > b {
            a = idom[a].unwrap_or(0);
        }
        while b > a {
            b = idom[b].unwrap_or(0);
        }
    }
    a
}

/// Lays out the graph as nested Wasm blocks (Ramsey, "Beyond Relooper", ICFP 2022). `stubs` follow
/// the main code, innermost first.
pub fn stitch(blocks: &[Block], stubs: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    let n = blocks.len();
    let mut post = Vec::new();
    let mut seen = vec![false; n];
    seen[0] = true;
    let mut stack = vec![(0, blocks[0].succ())];
    while let Some((at, next)) = stack.last_mut() {
        if let Some(s) = next.pop() {
            if !std::mem::replace(&mut seen[s], true) {
                stack.push((s, blocks[s].succ()));
            }
        } else {
            post.push(*at);
            stack.pop();
        }
    }
    post.reverse();
    let rpo = post;
    let order: BTreeMap<usize, usize> = rpo.iter().enumerate().map(|(i, &b)| (b, i)).collect();
    let mut preds: Vec<Vec<usize>> = vec![vec![]; rpo.len()];
    for (i, &b) in rpo.iter().enumerate() {
        for s in blocks[b].succ() {
            preds[order[&s]].push(i);
        }
    }
    let mut idom: Vec<Option<usize>> = vec![None; rpo.len()];
    idom[0] = Some(0);
    let mut changed = true;
    while changed {
        changed = false;
        for i in 1..rpo.len() {
            let mut best: Option<usize> = None;
            for &p in preds[i].iter().filter(|&&p| idom[p].is_some()) {
                best = Some(match best {
                    None => p,
                    Some(a) => common_dominator(&idom, a, p),
                });
            }
            changed |= idom[i] != best;
            idom[i] = best;
        }
    }
    let mut s = Stitch {
        blocks,
        children: BTreeMap::new(),
        merges: vec![false; n],
        headers: vec![false; n],
        labels: Vec::new(),
        out: Vec::new(),
        order: order.clone(),
    };
    for i in 1..rpo.len() {
        s.children
            .entry(rpo[idom[i].unwrap_or(0)])
            .or_default()
            .push(rpo[i]);
    }
    for (i, from) in preds.iter().enumerate() {
        let forward = from.iter().filter(|&&p| p < i).count();
        s.merges[rpo[i]] = forward > 1;
        s.headers[rpo[i]] = forward < from.len();
    }
    for _ in stubs {
        s.out.extend([0x02, VOID]);
    }
    s.tree(0)?;
    s.out.push(0x00);
    let mut out = s.out;
    for stub in stubs {
        out.push(0x0B);
        out.extend_from_slice(stub);
    }
    Ok(out)
}
impl Stitch<'_> {
    fn tree(&mut self, at: usize) -> Result<(), String> {
        let header = self.headers[at];
        if header {
            self.out.extend([0x03, VOID]);
            self.labels.push(Label::Loop(at));
        }
        let mut merges: Vec<usize> = self.children.get(&at).cloned().unwrap_or_default();
        merges.retain(|&c| self.merges[c]);
        merges.sort_by_key(|c| self.order[c]);
        // The block that comes last in order is outermost.
        for &m in merges.iter().rev() {
            self.out.extend([0x02, VOID]);
            self.labels.push(Label::Before(m));
        }
        self.body(at)?;
        for &m in &merges {
            self.labels.pop();
            self.out.push(0x0B);
            self.tree(m)?;
        }
        if header {
            self.labels.pop();
            self.out.push(0x0B);
        }
        Ok(())
    }
    fn body(&mut self, at: usize) -> Result<(), String> {
        let b = &self.blocks[at];
        let mut done = 0;
        for &(pos, stub, nest) in &b.far {
            self.out.extend_from_slice(&b.code[done..pos]);
            uleb(
                &mut self.out,
                u64::from(nest) + self.labels.len() as u64 + u64::from(stub),
            );
            done = pos;
        }
        self.out.extend_from_slice(&b.code[done..]);
        match &b.term {
            Term::Open => return Err(format!("block {at} was left open")),
            Term::End => self.out.push(0x00),
            Term::Jump(e) => self.edge(at, e)?,
            Term::If(yes, no) => {
                self.out.extend([0x04, VOID]);
                self.labels.push(Label::If);
                self.edge(at, yes)?;
                self.out.push(0x05);
                self.edge(at, no)?;
                self.labels.pop();
                self.out.extend([0x0B, 0x00]);
            }
        }
        Ok(())
    }
    fn edge(&mut self, at: usize, e: &Edge) -> Result<(), String> {
        self.out.extend_from_slice(&e.moves);
        let back = self.order[&e.to] <= self.order[&at];
        if !back && !self.merges[e.to] {
            return self.tree(e.to);
        }
        let depth = self.labels.iter().rev().position(|l| match l {
            Label::Loop(h) => back && *h == e.to,
            Label::Before(m) => !back && *m == e.to,
            Label::If => false,
        });
        self.out.push(0x0C);
        uleb(
            &mut self.out,
            depth.ok_or("branch target out of scope")? as u64,
        );
        Ok(())
    }
}

pub fn section(module: &mut Vec<u8>, id: u8, body: &[u8]) {
    module.push(id);
    uleb(module, body.len() as u64);
    module.extend_from_slice(body);
}
#[derive(Default)]
pub struct Func {
    /// Branches that nearly always go one way: place in the code, and whether they are taken.
    pub hints: Vec<(u32, bool)>,
    pub params: Vec<u8>,
    pub result: u8,
    pub locals: Vec<u8>,
    pub code: Vec<u8>,
}
/// Capacity for the post-link Wind helper preamble blob embedded in `gale.wasm`.
pub const PREAMBLE_CAP: usize = 48 * 1024;

#[cfg(target_family = "wasm")]
#[unsafe(no_mangle)]
static mut GALE_PREAMBLE: [u8; PREAMBLE_CAP] = [0; PREAMBLE_CAP];

/// Linear-memory address of `GALE_PREAMBLE` for the post-link data segment patcher.
pub fn preamble_addr() -> usize {
    #[cfg(target_family = "wasm")]
    {
        (&raw const GALE_PREAMBLE) as usize
    }
    #[cfg(not(target_family = "wasm"))]
    0
}

/// Reads the post-link Wind helper preamble blob if populated in this engine build.
pub fn preamble_bytes() -> Option<Vec<u8>> {
    #[cfg(target_family = "wasm")]
    {
        let ptr = core::hint::black_box((&raw const GALE_PREAMBLE) as *const u8);
        // SAFETY: `GALE_PREAMBLE` is a valid static buffer of `PREAMBLE_CAP` bytes.
        unsafe {
            let mut hdr = [0u8; 8];
            for (i, b) in hdr.iter_mut().enumerate() {
                *b = core::ptr::read_volatile(ptr.add(i));
            }
            if &hdr[0..4] != b"GPL1" {
                return None;
            }
            let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
            if len == 0 || 8 + len > PREAMBLE_CAP {
                return None;
            }
            let mut out = vec![0u8; len];
            for (i, b) in out.iter_mut().enumerate() {
                *b = core::ptr::read_volatile(ptr.add(8 + i));
            }
            Some(out)
        }
    }
    #[cfg(not(target_family = "wasm"))]
    None
}

/// Pages of memory that every instance of this engine starts with. V8 leaves out the bounds check
/// of an access to a constant address below the minimum that a module declares, and compiled code
/// reads the engine's own state that way.
pub(crate) fn initial_pages() -> u64 {
    #[cfg(target_family = "wasm")]
    {
        unsafe extern "C" {
            // Set by the linker.
            static __heap_end: u8;
        }
        (&raw const __heap_end) as usize as u64 / 65_536
    }
    #[cfg(not(target_family = "wasm"))]
    1
}

/// Functions of the module after the helpers. The first `entries` of `thunks` go into the engine's
/// table at `env.base`.
pub fn module(funcs: &[Func], thunks: &[u32]) -> Vec<u8> {
    let mut types: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut type_of = |p: &[u8], r: &[u8]| {
        let t = (p.to_vec(), r.to_vec());
        types.iter().position(|x| *x == t).unwrap_or_else(|| {
            types.push(t);
            types.len() - 1
        })
    };
    let mut imports = Vec::new();
    uleb(&mut imports, HELPERS.len() as u64 + 3);
    let name = |out: &mut Vec<u8>, s: &str| {
        uleb(out, s.len() as u64);
        out.extend_from_slice(s.as_bytes());
    };
    name(&mut imports, "env");
    name(&mut imports, "memory");
    imports.extend([2, 0]);
    uleb(&mut imports, initial_pages());
    name(&mut imports, "env");
    name(&mut imports, "table");
    imports.extend([1, 0x70, 0, 1]);
    name(&mut imports, "env");
    name(&mut imports, "base");
    imports.extend([3, I32, 0]);
    for (n, p, r) in HELPERS {
        name(&mut imports, "env");
        name(&mut imports, n);
        imports.push(0);
        uleb(&mut imports, type_of(p, r) as u64);
    }
    let mut decls = Vec::new();
    uleb(&mut decls, funcs.len() as u64);
    let mut code = Vec::new();
    uleb(&mut code, funcs.len() as u64);
    let mut hints = Vec::new();
    name(&mut hints, "metadata.code.branch_hint");
    uleb(
        &mut hints,
        funcs.iter().filter(|f| !f.hints.is_empty()).count() as u64,
    );
    for (k, f) in funcs.iter().enumerate() {
        uleb(&mut decls, type_of(&f.params, &[f.result]) as u64);
        let mut body = Vec::new();
        let mut runs: Vec<(u64, u8)> = Vec::new();
        for &t in &f.locals {
            match runs.last_mut() {
                Some((n, u)) if *u == t => *n += 1,
                _ => runs.push((1, t)),
            }
        }
        uleb(&mut body, runs.len() as u64);
        for (n, t) in runs {
            uleb(&mut body, n);
            body.push(t);
        }
        if !f.hints.is_empty() {
            uleb(&mut hints, (HELPERS.len() + k) as u64);
            uleb(&mut hints, f.hints.len() as u64);
            for &(at, taken) in &f.hints {
                // Counted from the list of locals on.
                uleb(&mut hints, body.len() as u64 + u64::from(at));
                hints.extend([1, u8::from(taken)]);
            }
        }
        body.extend_from_slice(&f.code);
        body.push(0x0B);
        uleb(&mut code, body.len() as u64);
        code.extend_from_slice(&body);
    }
    let mut type_section = Vec::new();
    uleb(&mut type_section, types.len() as u64);
    for (p, r) in &types {
        type_section.push(0x60);
        uleb(&mut type_section, p.len() as u64);
        type_section.extend_from_slice(p);
        uleb(&mut type_section, r.len() as u64);
        type_section.extend_from_slice(r);
    }
    let mut elems = vec![1, 0, 0x23, 0, 0x0B];
    uleb(&mut elems, thunks.len() as u64);
    for &t in thunks {
        uleb(&mut elems, u64::from(t));
    }
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    section(&mut out, 1, &type_section);
    section(&mut out, 2, &imports);
    section(&mut out, 3, &decls);
    section(&mut out, 9, &elems);
    section(&mut out, 0, &hints);
    section(&mut out, 10, &code);
    out
}
/// Emits the module using the embedded Wind helper preamble when available.
pub fn module_with_names(
    funcs: &[Func],
    thunks: &mut [u32],
    names: &mut Vec<(u32, String)>,
) -> Vec<u8> {
    if let Some(blob) = preamble_bytes()
        && let Some(parsed) = crate::preamble::Preamble::parse(&blob)
        && let Some(wasm) = crate::preamble::emit_module(funcs, thunks, names, &parsed)
    {
        return wasm;
    }
    module(funcs, thunks)
}

pub fn name_section(funcs: &[(u32, String)]) -> Vec<u8> {
    let mut names = Vec::new();
    uleb(&mut names, funcs.len() as u64);
    for (i, n) in funcs {
        uleb(&mut names, u64::from(*i));
        uleb(&mut names, n.len() as u64);
        names.extend_from_slice(n.as_bytes());
    }
    let mut body = vec![4];
    body.extend_from_slice(b"name");
    section(&mut body, 1, &names);
    let mut out = Vec::new();
    section(&mut out, 0, &body);
    out
}
