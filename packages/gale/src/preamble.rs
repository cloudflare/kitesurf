// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wind helper preamble: parses the post-link helper table from `gale.wasm`, emits referenced
//! helpers as module-local preamble functions, and splices small helpers at hot call sites.
use crate::emit::{F32, F64, Func, HELPERS, I32, I64, VOID, initial_pages, section, uleb};

const V128: u8 = 0x7B;
const MAX_TINY_BYTES: usize = 260;
const MAX_TINY_SITES: u16 = 16;
const MAX_MED_SITES: u16 = 4;
const MAX_SPLICE_GROWTH: usize = 4096;

struct ColdImport {
    name: String,
    params: Vec<u8>,
    results: Vec<u8>,
}

struct CallFixup {
    off: u32,
    old_len: u8,
    is_preamble: bool,
    target: u16,
}

struct LocalFixup {
    off: u32,
    old_len: u8,
    local_idx: u16,
}

struct RetFixup {
    off: u32,
    depth: u16,
}

struct Entry {
    name: String,
    uses_sp: bool,
    inlineable: bool,
    params: Vec<u8>,
    results: Vec<u8>,
    local_decls: Vec<(u32, u8)>,
    needs_zero: Vec<u16>,
    calls: Vec<CallFixup>,
    local_refs: Vec<LocalFixup>,
    returns: Vec<RetFixup>,
    code: Vec<u8>,
}

pub struct Preamble {
    colds: Vec<ColdImport>,
    entries: Vec<Entry>,
    by_helper: Vec<Option<u16>>,
}

struct Cursor<'a> {
    buf: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn u8(&mut self) -> Option<u8> {
        let v = *self.buf.get(self.at)?;
        self.at += 1;
        Some(v)
    }
    fn u16(&mut self) -> Option<u16> {
        let s = self.buf.get(self.at..self.at + 2)?;
        self.at += 2;
        Some(u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        let s = self.buf.get(self.at..self.at + 4)?;
        self.at += 4;
        Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let s = self.buf.get(self.at..self.at + len)?;
        self.at += len;
        Some(s)
    }
    fn str(&mut self, len: usize) -> Option<String> {
        std::str::from_utf8(self.bytes(len)?)
            .ok()
            .map(str::to_owned)
    }
}

impl Preamble {
    pub fn parse(buf: &[u8]) -> Option<Self> {
        let mut c = Cursor { buf, at: 0 };
        let cold_count = c.u32()? as usize;
        let mut colds = Vec::with_capacity(cold_count);
        for _ in 0..cold_count {
            let nlen = usize::from(c.u16()?);
            let name = c.str(nlen)?;
            let plen = usize::from(c.u8()?);
            let params = c.bytes(plen)?.to_vec();
            let rlen = usize::from(c.u8()?);
            let results = c.bytes(rlen)?.to_vec();
            colds.push(ColdImport {
                name,
                params,
                results,
            });
        }
        let entry_count = c.u32()? as usize;
        let mut entries = Vec::with_capacity(entry_count);
        let mut by_helper = vec![None; HELPERS.len()];
        for idx in 0..entry_count {
            let entry = parse_entry(&mut c)?;
            if !entry.name.is_empty()
                && let Some(h) = HELPERS.iter().position(|x| x.0 == entry.name)
            {
                by_helper[h] = Some(idx as u16);
            }
            entries.push(entry);
        }
        Some(Self {
            colds,
            entries,
            by_helper,
        })
    }
}

fn parse_entry(c: &mut Cursor<'_>) -> Option<Entry> {
    let nlen = usize::from(c.u16()?);
    let name = c.str(nlen)?;
    let flags = c.u8()?;
    let plen = usize::from(c.u8()?);
    let params = c.bytes(plen)?.to_vec();
    let rlen = usize::from(c.u8()?);
    let results = c.bytes(rlen)?.to_vec();

    let decl_n = usize::from(c.u16()?);
    let mut local_decls = Vec::with_capacity(decl_n);
    for _ in 0..decl_n {
        local_decls.push((c.u32()?, c.u8()?));
    }
    let zero_n = usize::from(c.u16()?);
    let mut needs_zero = Vec::with_capacity(zero_n);
    for _ in 0..zero_n {
        needs_zero.push(c.u16()?);
    }
    let call_n = usize::from(c.u16()?);
    let mut calls = Vec::with_capacity(call_n);
    for _ in 0..call_n {
        calls.push(CallFixup {
            off: c.u32()?,
            old_len: c.u8()?,
            is_preamble: c.u8()? != 0,
            target: c.u16()?,
        });
    }
    let lref_n = usize::from(c.u16()?);
    let mut local_refs = Vec::with_capacity(lref_n);
    for _ in 0..lref_n {
        local_refs.push(LocalFixup {
            off: c.u32()?,
            old_len: c.u8()?,
            local_idx: c.u16()?,
        });
    }
    let ret_n = usize::from(c.u16()?);
    let mut returns = Vec::with_capacity(ret_n);
    for _ in 0..ret_n {
        returns.push(RetFixup {
            off: c.u32()?,
            depth: c.u16()?,
        });
    }
    let code_len = c.u32()? as usize;
    let code = c.bytes(code_len)?.to_vec();
    Some(Entry {
        name,
        uses_sp: flags & 1 != 0,
        inlineable: flags & 2 != 0,
        params,
        results,
        local_decls,
        needs_zero,
        calls,
        local_refs,
        returns,
        code,
    })
}

struct CallSite {
    op_pos: usize,
    imm_pos: usize,
    imm_len: usize,
    target: u32,
    is_tail: bool,
    splice: bool,
}

struct CodeReader<'a> {
    code: &'a [u8],
    at: usize,
}

impl CodeReader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let b = *self.code.get(self.at)?;
        self.at += 1;
        Some(b)
    }
    fn uleb(&mut self) -> Option<u32> {
        let (mut v, mut shift) = (0u64, 0u32);
        loop {
            let b = self.byte()?;
            v |= u64::from(b & 0x7F) << shift;
            if b & 0x80 == 0 {
                return u32::try_from(v).ok();
            }
            shift += 7;
        }
    }
    fn skip_leb(&mut self) -> Option<()> {
        while self.byte()? & 0x80 != 0 {}
        Some(())
    }
    fn skip_lebs(&mut self, n: usize) -> Option<()> {
        for _ in 0..n {
            self.skip_leb()?;
        }
        Some(())
    }
    fn skip_rest(&mut self, op: u8) -> Option<()> {
        match op {
            0x00 | 0x01 | 0x05 | 0x0B | 0x0F | 0x1A | 0x1B | 0x45..=0xC4 | 0xD1 => Some(()),
            0x02..=0x04 | 0x0C | 0x0D | 0x20..=0x26 | 0x3F..=0x42 | 0xD0 | 0xD2 => self.skip_leb(),
            0x0E => {
                let n = self.uleb()? as usize;
                self.skip_lebs(n + 1)
            }
            0x11 | 0x13 | 0x28..=0x3E => self.skip_lebs(2),
            0x1C => {
                let n = self.uleb()? as usize;
                self.skip_lebs(n)
            }
            0x43 => {
                self.at += 4;
                Some(())
            }
            0x44 => {
                self.at += 8;
                Some(())
            }
            0xFB => self.skip_gc(),
            0xFC => self.skip_fc(),
            0xFD => self.skip_simd(),
            _ => None,
        }
    }
    fn skip_gc(&mut self) -> Option<()> {
        match self.uleb()? {
            0x00 | 0x01 | 0x06 | 0x07 | 0x0B..=0x0E | 0x10 | 0x14..=0x17 => self.skip_leb(),
            0x02..=0x05 | 0x08..=0x0A | 0x11..=0x13 => self.skip_lebs(2),
            0x0F | 0x1A..=0x1E => Some(()),
            _ => None,
        }
    }
    fn skip_fc(&mut self) -> Option<()> {
        match self.uleb()? {
            0..=7 => Some(()),
            9 | 11 | 13 | 15..=17 => self.skip_leb(),
            8 | 10 | 12 | 14 => self.skip_lebs(2),
            _ => None,
        }
    }
    fn skip_simd(&mut self) -> Option<()> {
        match self.uleb()? {
            0..=11 | 92 | 93 => self.skip_lebs(2),
            12 | 13 => {
                self.at += 16;
                Some(())
            }
            21..=34 => {
                self.at += 1;
                Some(())
            }
            84..=91 => {
                self.skip_lebs(2)?;
                self.at += 1;
                Some(())
            }
            _ => Some(()),
        }
    }
}

fn scan_calls(code: &[u8]) -> Option<Vec<CallSite>> {
    let mut r = CodeReader { code, at: 0 };
    let mut sites = Vec::new();
    while r.at < code.len() {
        let op_pos = r.at;
        let op = r.byte()?;
        if op == 0x10 || op == 0x12 {
            let imm_pos = r.at;
            let target = r.uleb()?;
            sites.push(CallSite {
                op_pos,
                imm_pos,
                imm_len: r.at - imm_pos,
                target,
                is_tail: op == 0x12,
                splice: false,
            });
        } else {
            r.skip_rest(op)?;
        }
    }
    Some(sites)
}

fn valtype_slot(ty: u8) -> Option<usize> {
    match ty {
        I32 => Some(0),
        I64 => Some(1),
        F32 => Some(2),
        F64 => Some(3),
        V128 => Some(4),
        _ => None,
    }
}

const SLOT_TYPES: [u8; 5] = [I32, I64, F32, F64, V128];

fn entry_type_counts(e: &Entry) -> [usize; 5] {
    let mut counts = [0usize; 5];
    for &t in &e.params {
        if let Some(s) = valtype_slot(t) {
            counts[s] += 1;
        }
    }
    for &(n, t) in &e.local_decls {
        if let Some(s) = valtype_slot(t) {
            counts[s] += n as usize;
        }
    }
    counts
}

fn entry_local_types(e: &Entry) -> Vec<u8> {
    let mut out = e.params.clone();
    for &(n, t) in &e.local_decls {
        for _ in 0..n {
            out.push(t);
        }
    }
    out
}

fn emit_zero(out: &mut Vec<u8>, ty: u8) {
    match ty {
        I32 => out.extend_from_slice(&[0x41, 0x00]),
        I64 => out.extend_from_slice(&[0x42, 0x00]),
        F32 => out.extend_from_slice(&[0x43, 0, 0, 0, 0]),
        F64 => out.extend_from_slice(&[0x44, 0, 0, 0, 0, 0, 0, 0, 0]),
        V128 => {
            out.extend_from_slice(&[0xFD, 0x0C]);
            out.extend_from_slice(&[0u8; 16]);
        }
        _ => {}
    }
}

struct Layout {
    imp_helpers: Vec<u32>,
    imp_helper_idx: Vec<Option<u32>>,
    active_colds: Vec<u16>,
    cold_idx: Vec<Option<u32>>,
    active_defs: Vec<u16>,
    def_idx: Vec<Option<u32>>,
    js_base: u32,
    needs_sp: bool,
}

impl Layout {
    fn map_old_func(&self, preamble: &Preamble, old: u32) -> u32 {
        let h = HELPERS.len() as u32;
        if old >= h {
            return self.js_base + (old - h);
        }
        if let Some(eid) = preamble.by_helper[old as usize]
            && let Some(idx) = self.def_idx[usize::from(eid)]
        {
            return idx;
        }
        self.imp_helper_idx[old as usize].expect("helper mapped")
    }
    fn map_fixup_call(&self, fix: &CallFixup) -> u32 {
        if fix.is_preamble {
            self.def_idx[usize::from(fix.target)].expect("preamble def mapped")
        } else {
            self.cold_idx[usize::from(fix.target)].expect("cold import mapped")
        }
    }
}

fn plan_layout(preamble: &Preamble, func_sites: &mut [Vec<CallSite>], js_count: usize) -> Layout {
    let mut needed_imp = vec![false; HELPERS.len()];
    let mut needed_defs = vec![false; preamble.entries.len()];
    let mut needed_colds = vec![false; preamble.colds.len()];
    let mut queue: Vec<u16> = Vec::new();
    let mut needs_sp = false;

    for (k, sites) in func_sites.iter_mut().enumerate() {
        let allow_preamble = k < js_count;
        let mut per_entry = vec![0u16; preamble.entries.len()];
        let mut growth = 0usize;
        for site in sites.iter_mut() {
            if site.target >= HELPERS.len() as u32 {
                continue;
            }
            let h = site.target as usize;
            let Some(eid) = allow_preamble.then(|| preamble.by_helper[h]).flatten() else {
                needed_imp[h] = true;
                continue;
            };
            let entry = &preamble.entries[usize::from(eid)];
            let max_sites = if entry.code.len() <= MAX_TINY_BYTES {
                MAX_TINY_SITES
            } else {
                MAX_MED_SITES
            };
            if !site.is_tail
                && entry.inlineable
                && per_entry[usize::from(eid)] < max_sites
                && growth + entry.code.len() <= MAX_SPLICE_GROWTH
            {
                site.splice = true;
                per_entry[usize::from(eid)] += 1;
                growth += entry.code.len();
                needs_sp |= entry.uses_sp;
                mark_entry_deps(entry, &mut needed_defs, &mut needed_colds, &mut queue);
            } else if !needed_defs[usize::from(eid)] {
                needed_defs[usize::from(eid)] = true;
                queue.push(eid);
            }
        }
    }

    while let Some(eid) = queue.pop() {
        let entry = &preamble.entries[usize::from(eid)];
        needs_sp |= entry.uses_sp;
        mark_entry_deps(entry, &mut needed_defs, &mut needed_colds, &mut queue);
    }

    let mut imp_helpers = Vec::new();
    let mut imp_helper_idx = vec![None; HELPERS.len()];
    for (h, &need) in needed_imp.iter().enumerate() {
        if need {
            imp_helper_idx[h] = Some(imp_helpers.len() as u32);
            imp_helpers.push(h as u32);
        }
    }
    let mut active_colds = Vec::new();
    let mut cold_idx = vec![None; preamble.colds.len()];
    let cold_base = imp_helpers.len() as u32;
    for (c, &need) in needed_colds.iter().enumerate() {
        if need {
            cold_idx[c] = Some(cold_base + active_colds.len() as u32);
            active_colds.push(c as u16);
        }
    }
    let n_imports = cold_base + active_colds.len() as u32;
    let mut active_defs = Vec::new();
    let mut def_idx = vec![None; preamble.entries.len()];
    for (e, &need) in needed_defs.iter().enumerate() {
        if need {
            def_idx[e] = Some(n_imports + active_defs.len() as u32);
            active_defs.push(e as u16);
        }
    }
    let js_base = n_imports + active_defs.len() as u32;
    Layout {
        imp_helpers,
        imp_helper_idx,
        active_colds,
        cold_idx,
        active_defs,
        def_idx,
        js_base,
        needs_sp,
    }
}

fn mark_entry_deps(
    entry: &Entry,
    needed_defs: &mut [bool],
    needed_colds: &mut [bool],
    queue: &mut Vec<u16>,
) {
    for c in &entry.calls {
        if c.is_preamble {
            let t = usize::from(c.target);
            if !needed_defs[t] {
                needed_defs[t] = true;
                queue.push(c.target);
            }
        } else {
            needed_colds[usize::from(c.target)] = true;
        }
    }
}

fn emit_spliced(out: &mut Vec<u8>, entry: &Entry, pool: &[Vec<u32>; 5], layout: &Layout) {
    let ltypes = entry_local_types(entry);
    let mut used = [0usize; 5];
    let mut lmap = Vec::with_capacity(ltypes.len());
    for &t in &ltypes {
        let s = valtype_slot(t).expect("valid local type");
        lmap.push(pool[s][used[s]]);
        used[s] += 1;
    }
    for i in (0..entry.params.len()).rev() {
        out.push(0x21);
        uleb(out, u64::from(lmap[i]));
    }
    for &z in &entry.needs_zero {
        let zi = usize::from(z);
        emit_zero(out, ltypes[zi]);
        out.push(0x21);
        uleb(out, u64::from(lmap[zi]));
    }
    let wrap = !entry.returns.is_empty();
    if wrap {
        out.push(0x02);
        out.push(entry.results.first().copied().unwrap_or(VOID));
    }
    emit_patched_body(out, entry, Some(&lmap), layout);
    if wrap {
        out.push(0x0B);
    }
}

fn emit_patched_body(out: &mut Vec<u8>, entry: &Entry, lmap: Option<&[u32]>, layout: &Layout) {
    let (mut ci, mut li, mut ri) = (0usize, 0usize, 0usize);
    let mut cur = 0usize;
    let calls = &entry.calls;
    let lrefs = if lmap.is_some() {
        entry.local_refs.as_slice()
    } else {
        &[]
    };
    let rets = if lmap.is_some() {
        entry.returns.as_slice()
    } else {
        &[]
    };
    loop {
        let c_off = calls.get(ci).map_or(usize::MAX, |x| x.off as usize);
        let l_off = lrefs.get(li).map_or(usize::MAX, |x| x.off as usize);
        let r_off = rets.get(ri).map_or(usize::MAX, |x| x.off as usize);
        let next = c_off.min(l_off).min(r_off);
        if next == usize::MAX {
            break;
        }
        out.extend_from_slice(&entry.code[cur..next]);
        if next == c_off {
            let fix = &calls[ci];
            uleb(out, u64::from(layout.map_fixup_call(fix)));
            cur = next + usize::from(fix.old_len);
            ci += 1;
        } else if next == l_off {
            let fix = &lrefs[li];
            let mapped = lmap.expect("lmap")[usize::from(fix.local_idx)];
            uleb(out, u64::from(mapped));
            cur = next + usize::from(fix.old_len);
            li += 1;
        } else {
            let fix = &rets[ri];
            out.push(0x0C);
            uleb(out, u64::from(fix.depth));
            cur = next + 1;
            ri += 1;
        }
    }
    out.extend_from_slice(&entry.code[cur..]);
}

fn rewrite_func(
    f: &Func,
    sites: &[CallSite],
    preamble: &Preamble,
    layout: &Layout,
) -> (Vec<u8>, Vec<u8>, Vec<(u32, bool)>) {
    let mut max_pool = [0usize; 5];
    for s in sites.iter().filter(|s| s.splice) {
        let eid = preamble.by_helper[s.target as usize].expect("splice entry");
        let counts = entry_type_counts(&preamble.entries[usize::from(eid)]);
        for i in 0..5 {
            max_pool[i] = max_pool[i].max(counts[i]);
        }
    }
    let mut locals = f.locals.clone();
    let mut pool: [Vec<u32>; 5] = Default::default();
    let mut next_local = (f.params.len() + locals.len()) as u32;
    for (slot, &count) in max_pool.iter().enumerate() {
        for _ in 0..count {
            locals.push(SLOT_TYPES[slot]);
            pool[slot].push(next_local);
            next_local += 1;
        }
    }

    let mut out = Vec::with_capacity(f.code.len() + 64);
    let mut new_hints = Vec::with_capacity(f.hints.len());
    let mut hi = 0usize;
    let mut prev = 0usize;

    for site in sites {
        let span_end = if site.splice {
            site.op_pos
        } else {
            site.imm_pos
        };
        copy_with_hints(
            &mut out,
            &f.code,
            prev,
            span_end,
            &f.hints,
            &mut hi,
            &mut new_hints,
        );
        if site.splice {
            let eid = preamble.by_helper[site.target as usize].expect("splice entry");
            emit_spliced(&mut out, &preamble.entries[usize::from(eid)], &pool, layout);
        } else {
            uleb(
                &mut out,
                u64::from(layout.map_old_func(preamble, site.target)),
            );
        }
        prev = site.imm_pos + site.imm_len;
    }
    copy_with_hints(
        &mut out,
        &f.code,
        prev,
        f.code.len(),
        &f.hints,
        &mut hi,
        &mut new_hints,
    );
    (locals, out, new_hints)
}

fn copy_with_hints(
    out: &mut Vec<u8>,
    code: &[u8],
    start: usize,
    end: usize,
    hints: &[(u32, bool)],
    hi: &mut usize,
    new_hints: &mut Vec<(u32, bool)>,
) {
    let base = out.len();
    while *hi < hints.len() && (hints[*hi].0 as usize) < end {
        let at = hints[*hi].0 as usize;
        let rel = at.saturating_sub(start);
        new_hints.push(((base + rel) as u32, hints[*hi].1));
        *hi += 1;
    }
    out.extend_from_slice(&code[start..end]);
}

fn push_name(out: &mut Vec<u8>, s: &str) {
    uleb(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

fn encode_locals(body: &mut Vec<u8>, locals: &[u8]) {
    let mut runs: Vec<(u64, u8)> = Vec::new();
    for &t in locals {
        match runs.last_mut() {
            Some((n, u)) if *u == t => *n += 1,
            _ => runs.push((1, t)),
        }
    }
    uleb(body, runs.len() as u64);
    for (n, t) in runs {
        uleb(body, n);
        body.push(t);
    }
}

/// Emits a Gale Wasm module with referenced Wind helpers inlined or placed in the module preamble.
pub fn emit_module(
    funcs: &[Func],
    thunks: &mut [u32],
    names: &mut Vec<(u32, String)>,
    preamble: &Preamble,
) -> Option<Vec<u8>> {
    let mut func_sites = Vec::with_capacity(funcs.len());
    for f in funcs {
        func_sites.push(scan_calls(&f.code)?);
    }
    let layout = plan_layout(preamble, &mut func_sites, thunks.len());

    let mut types: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    let mut type_of = |p: &[u8], r: &[u8]| {
        let t = (p.to_vec(), r.to_vec());
        types.iter().position(|x| *x == t).unwrap_or_else(|| {
            types.push(t);
            types.len() - 1
        })
    };
    // Preserve `type_of_helper` indices used by `return_call_indirect` in stubs.
    for (_, p, r) in HELPERS {
        type_of(p, r);
    }

    let mut imports = Vec::new();
    let total_imports =
        3 + usize::from(layout.needs_sp) + layout.imp_helpers.len() + layout.active_colds.len();
    uleb(&mut imports, total_imports as u64);
    push_name(&mut imports, "env");
    push_name(&mut imports, "memory");
    imports.extend([2, 0]);
    uleb(&mut imports, initial_pages());
    push_name(&mut imports, "env");
    push_name(&mut imports, "table");
    imports.extend([1, 0x70, 0, 1]);
    push_name(&mut imports, "env");
    push_name(&mut imports, "base");
    imports.extend([3, I32, 0]);
    if layout.needs_sp {
        push_name(&mut imports, "env");
        push_name(&mut imports, "__stack_pointer");
        imports.extend([3, I32, 1]);
    }
    for &h in &layout.imp_helpers {
        let (n, p, r) = HELPERS[h as usize];
        push_name(&mut imports, "env");
        push_name(&mut imports, n);
        imports.push(0);
        uleb(&mut imports, type_of(p, r) as u64);
    }
    for &cid in &layout.active_colds {
        let cold = &preamble.colds[usize::from(cid)];
        push_name(&mut imports, "env");
        push_name(&mut imports, &cold.name);
        imports.push(0);
        uleb(&mut imports, type_of(&cold.params, &cold.results) as u64);
    }

    let defined_count = layout.active_defs.len() + funcs.len();
    let mut decls = Vec::new();
    uleb(&mut decls, defined_count as u64);
    let mut code = Vec::new();
    uleb(&mut code, defined_count as u64);

    let mut preamble_names = Vec::with_capacity(layout.active_defs.len());
    for &eid in &layout.active_defs {
        let entry = &preamble.entries[usize::from(eid)];
        let fidx = layout.def_idx[usize::from(eid)].expect("def idx");
        let label = if entry.name.is_empty() {
            format!("preamble:{eid}")
        } else {
            entry.name.clone()
        };
        preamble_names.push((fidx, label));
        uleb(&mut decls, type_of(&entry.params, &entry.results) as u64);
        let mut body = Vec::with_capacity(entry.code.len() + 32);
        uleb(&mut body, entry.local_decls.len() as u64);
        for &(n, t) in &entry.local_decls {
            uleb(&mut body, u64::from(n));
            body.push(t);
        }
        emit_patched_body(&mut body, entry, None, &layout);
        body.push(0x0B);
        uleb(&mut code, body.len() as u64);
        code.extend_from_slice(&body);
    }

    let mut rewritten = Vec::with_capacity(funcs.len());
    for (f, sites) in funcs.iter().zip(func_sites.iter()) {
        rewritten.push(rewrite_func(f, sites, preamble, &layout));
    }

    let mut hints = Vec::new();
    push_name(&mut hints, "metadata.code.branch_hint");
    uleb(
        &mut hints,
        rewritten.iter().filter(|x| !x.2.is_empty()).count() as u64,
    );
    for (k, (f, (locals, fcode, fhints))) in funcs.iter().zip(rewritten.iter()).enumerate() {
        uleb(&mut decls, type_of(&f.params, &[f.result]) as u64);
        let mut body = Vec::with_capacity(fcode.len() + 32);
        encode_locals(&mut body, locals);
        if !fhints.is_empty() {
            uleb(&mut hints, u64::from(layout.js_base) + k as u64);
            uleb(&mut hints, fhints.len() as u64);
            for &(at, taken) in fhints {
                uleb(&mut hints, body.len() as u64 + u64::from(at));
                hints.extend([1, u8::from(taken)]);
            }
        }
        body.extend_from_slice(fcode);
        body.push(0x0B);
        uleb(&mut code, body.len() as u64);
        code.extend_from_slice(&body);
    }

    for t in thunks.iter_mut() {
        *t = layout.map_old_func(preamble, *t);
    }
    let mut final_names = Vec::with_capacity(
        layout.imp_helpers.len()
            + layout.active_colds.len()
            + layout.active_defs.len()
            + names.len(),
    );
    for (i, &h) in layout.imp_helpers.iter().enumerate() {
        final_names.push((i as u32, HELPERS[h as usize].0.to_owned()));
    }
    let cold_base = layout.imp_helpers.len() as u32;
    for (i, &cid) in layout.active_colds.iter().enumerate() {
        final_names.push((
            cold_base + i as u32,
            preamble.colds[usize::from(cid)].name.clone(),
        ));
    }
    final_names.extend(preamble_names);
    let h_len = HELPERS.len() as u32;
    for (idx, label) in names.drain(..) {
        if idx >= h_len {
            final_names.push((layout.js_base + (idx - h_len), label));
        }
    }
    *names = final_names;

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
    for &t in thunks.iter() {
        uleb(&mut elems, u64::from(t));
    }
    let mut out = b"\0asm\x01\0\0\0".to_vec();
    section(&mut out, 1, &type_section);
    section(&mut out, 2, &imports);
    section(&mut out, 3, &decls);
    section(&mut out, 9, &elems);
    section(&mut out, 0, &hints);
    section(&mut out, 10, &code);
    Some(out)
}
