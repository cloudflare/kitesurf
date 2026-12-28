// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Registers in memory, the interpreter's frames for a fallback, and reads and writes of registers.
use super::*;

/// Size of the interpreter's `CallFrame` on wasm32, whose fields `push_frames` writes.
const FRAME_SIZE: i32 = 40;
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<wind::vm::CallFrame>() == FRAME_SIZE as usize);

impl B<'_, '_> {
    // ------------------------------------------------------------ memory registers and frames
    pub(super) fn p(&mut self) -> u32 {
        let l = self.nparams + 1;
        if !self.st.p {
            self.abs32(self.cx.abs.regs_ptr);
            self.get(L_BASE);
            self.e(&[0x41, 3, 0x74, 0x6A]);
            self.set(l);
            self.st.p = true;
        }
        l
    }
    pub(super) fn fp(&mut self) -> u32 {
        let l = self.nparams + 2;
        if !self.st.fp {
            self.abs32(self.cx.abs.frames_ptr);
            self.get(L_DEPTH);
            self.i32c(FRAME_SIZE);
            self.e(&[0x6C, 0x6A]);
            self.set(l);
            self.st.fp = true;
        }
        l
    }
    pub(super) fn win(&self) -> u32 {
        self.frames.last().map_or(0, |f| f.win)
    }
    pub(super) fn spill(&mut self, h: u32, v: V) {
        if self.st.homes.get(&h) == Some(&v) {
            return;
        }
        let v = if matches!(
            self.vals[v as usize].def,
            Def::VirtualArray(..)
                | Def::VirtualSplit { .. }
                | Def::VirtualObj { .. }
                | Def::VirtualRegExp { .. }
                | Def::VirtualClosure { .. }
                | Def::VirtualBoundFn { .. }
        ) {
            self.make_real(v)
        } else {
            v
        };
        self.max_reg_written = self.max_reg_written.max(h + 1);
        let p = self.p();
        self.get(p);
        self.tagged(v);
        self.store64(8 * h);
        self.st.homes.insert(h, v);
        self.overwrote(h);
    }
    /// Another value is in this place now, so nobody can fall back to an earlier instruction that
    /// takes a register from there.
    pub(super) fn overwrote(&mut self, h: u32) {
        let kept = |id: &u32| {
            !self
                .rests_on
                .get(id)
                .is_some_and(|places| places.contains(&h))
        };
        self.st.ckpt = self.st.ckpt.filter(kept);
    }
    /// Values that the collector must see, or that a handler reads, go to memory before anything
    /// that can run other code.
    pub(super) fn flush(&mut self, i: &Ins) {
        self.settle(i);
        let n = self.frames.len();
        let mut list = Vec::new();
        for k in 0..n {
            let f = &self.frames[k];
            let (regs, mut live) = if k + 1 == n {
                (&self.st.regs, self.live_after(i))
            } else {
                (&self.frames[k + 1].saved, self.frames[k + 1].saved_live)
            };
            let mut all = false;
            if k + 1 == n {
                // A conditional jump may leave its registers as they were.
                if i.flow() != Flow::Branch {
                    let (_, defs) = i.operands().unwrap_or_default();
                    defs.into_iter().for_each(|d| live.del(d));
                }
                if f.code.has_handlers
                    && self
                        .cx
                        .fun(f.f)
                        .body
                        .handlers()
                        .iter()
                        .any(|h| (h.try_start..h.try_end).contains(&(i.pc as u32)))
                {
                    live = f.code.live_at(i.pc);
                    all = true;
                }
            }
            if f.construct {
                live.add(0);
            }
            // An inlined callee's registers start inside this frame's; whatever lies there is no
            // longer this frame's.
            let end = self.frames.get(k + 1).map_or(u32::MAX, |g| g.win - f.win) as usize;
            for r in live.iter().filter(|&r| r < regs.len() && r < end) {
                let v = regs[r];
                let rooted = matches!(self.vals[v as usize].def, Def::Str(..) | Def::Const(_));
                if all
                    || (self.ty(v) & T_GC != 0 && !rooted)
                    || matches!(self.vals[v as usize].def, Def::ForIn { .. })
                {
                    list.push((f.win + r as u32, v));
                }
            }
        }
        let mut real: Vec<(V, V)> = Vec::new();
        for (_, v) in &mut list {
            if matches!(
                self.vals[*v as usize].def,
                Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualRegExp { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            ) {
                let known = real.iter().find(|&&(x, _)| x == *v).map(|&(_, w)| w);
                let w = match known {
                    Some(w) => w,
                    None => {
                        let w = self.make_real(*v);
                        real.push((*v, w));
                        w
                    }
                };
                *v = w;
            }
        }
        for (h, v) in list {
            // A loop over names keeps only its object alive. The iterator is made if the
            // interpreter goes on with the loop, and an exception handler does no more than close
            // it, which a value that is no iterator survives.
            let v = if let Def::ForIn { obj, .. } = self.vals[v as usize].def {
                obj
            } else {
                v
            };
            self.spill(h, v);
        }
    }
    /// What the code after an instruction still needs, wherever that instruction goes.
    fn live_after(&self, i: &Ins) -> Regs {
        let code = &self.frames.last().expect("a frame").code;
        if let Some(to) = code.tables.get(&i.pc).filter(|_| i.flow() == Flow::Table) {
            let mut live = Regs::default();
            for &to in to {
                live.join(&code.live_at(to));
            }
            return live;
        }
        let mut live = code.live_at(i.next);
        if i.flow() == Flow::Branch {
            live.join(&code.live_at(i.to));
        }
        live
    }
    pub(super) fn settle(&mut self, i: &Ins) {
        let live = self.live_after(i);
        let is = |b: &Self, v: V| {
            matches!(
                b.vals[v as usize].def,
                Def::TypeOf(_)
                    | Def::Keys(_)
                    | Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualRegExp { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            )
        };
        // Only this frame's registers: an inlined callee's branches share the saved registers of
        // outer frames, so materializing them here would leak one branch's local into another.
        let mut found: Vec<V> = live
            .iter()
            .filter(|&r| r < self.st.regs.len())
            .map(|r| self.st.regs[r])
            .filter(|&v| is(self, v))
            .collect();
        found.sort_unstable();
        found.dedup();
        for v in found {
            self.make_real(v);
        }
    }
    /// Whether something that is still needed is a list of names or an array without one.
    pub(super) fn has_described_names(&self) -> bool {
        let is = |v: V| {
            matches!(
                self.vals[v as usize].def,
                Def::Keys(_)
                    | Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualMatchCap { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualRegExp { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            )
        };
        let last = self.frames.last().expect("a frame");
        let live = last.code.live_at(self.pc);
        let held =
            |live: &Regs, regs: &[V]| live.iter().any(|r| regs.get(r).is_some_and(|&v| is(v)));
        held(&live, &self.st.regs)
            || self.frames[1..]
                .iter()
                .any(|f| held(&f.saved_live, &f.saved))
    }
    /// Computes a value that was only described so far and puts it in this frame's registers.
    pub(super) fn make_real(&mut self, v: V) -> V {
        if let Def::VirtualObj {
            class,
            shape,
            proto,
            props,
            ..
        } = &self.vals[v as usize].def
        {
            let (class, shape, proto, props) =
                (*class, *shape, *proto, props.to_vec().into_boxed_slice());
            let w = self.alloc_virtual_obj(class, shape, proto, &props);
            for r in self.st.regs.iter_mut().filter(|r| **r == v) {
                *r = w;
            }
            return w;
        }
        if self.cx.opt.alloc
            && matches!(&self.vals[v as usize].def, Def::VirtualArray(e, _) if e.is_empty())
        {
            let w = self.alloc_empty_array();
            let m = self.st.maps.get(&v).cloned().unwrap_or_else(|| {
                let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                vec![(5, meta)]
            });
            self.st.maps.insert(w, m);
            for r in self.st.regs.iter_mut().filter(|r| **r == v) {
                *r = w;
            }
            return w;
        }
        if let Def::VirtualMatchCap { .. } = self.vals[v as usize].def {
            self.bail("match needs the interpreter");
            return self.undef;
        }
        if let Def::VirtualSplit { text, sep } = self.vals[v as usize].def {
            self.tagged(text);
            self.tagged(sep);
            self.call("h_str_split");
            let w = self.finish_virtual(v, "split array");
            let m = self.st.maps.get(&v).cloned().unwrap_or_else(|| {
                let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                vec![(ShapeId::DENSE_ARRAY.0, meta)]
            });
            self.st.maps.insert(w, m);
            return w;
        }
        if let Def::VirtualRegExp { pat, flags, .. } = self.vals[v as usize].def {
            let cl = self.vals[v as usize].local;
            self.get(cl);
            self.i32c(i32::from(pat));
            self.i32c(i32::from(flags));
            self.call("h_new_regexp");
            let raw = self.local(I64);
            self.tee(raw);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("regexp literal");
            self.get(raw);
            let w = self.take(Rep::Tagged, T_OBJ);
            self.st.moved();
            self.st.fresh.insert(w);
            for r in self.st.regs.iter_mut().filter(|r| **r == v) {
                *r = w;
            }
            return w;
        }
        if let Def::VirtualClosure {
            child_index,
            parent_cl,
            ups,
            ..
        } = self.vals[v as usize].def.clone()
        {
            return self.real_virtual_closure(v, child_index, parent_cl, &ups);
        }
        if let Def::VirtualBoundFn {
            target,
            this_arg,
            args,
        } = self.vals[v as usize].def.clone()
        {
            return self.real_virtual_bound(v, target, this_arg, &args);
        }
        self.tagged(v);
        let w = self.take(Rep::Tagged, self.vals[v as usize].ty);
        match &self.vals[v as usize].def {
            Def::Keys(_) | Def::ForIn { .. } => {
                self.st.moved();
                if let Some(m) = self.st.maps.get(&v).cloned() {
                    self.st.maps.insert(w, m);
                }
            }
            Def::VirtualArray(..) | Def::VirtualObj { .. } | Def::VirtualRegExp { .. } => {
                self.st.moved();
                self.st.fresh.insert(w);
                let m = self.st.maps.get(&v).cloned().unwrap_or_else(|| {
                    let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                    vec![(5, meta)]
                });
                self.st.maps.insert(w, m);
            }
            _ => {}
        }
        for r in self.st.regs.iter_mut().filter(|r| **r == v) {
            *r = w;
        }
        w
    }
    /// Allocates a closure described by `ups`, and replaces `v` with it everywhere.
    fn real_virtual_closure(
        &mut self,
        v: V,
        child_index: u16,
        parent_cl: u32,
        ups: &[Option<V>],
    ) -> V {
        let cell = self.vals[v as usize].local;
        for (k, uv) in ups.iter().enumerate() {
            let Some(uv) = *uv else { continue };
            self.i32c((cell + 8 * k as u32) as i32);
            self.tagged(uv);
            self.store64(0);
        }
        self.get(parent_cl);
        self.i32c(i32::from(child_index));
        self.i32c(cell as i32);
        self.i32c(ups.len() as i32);
        self.call("h_new_closure_vals");
        self.finish_virtual(v, "closure literal")
    }
    /// Allocates a bound function from the values it holds, and replaces `v` with it.
    fn real_virtual_bound(&mut self, v: V, target: V, this_arg: V, args: &[V]) -> V {
        let cell = self.vals[v as usize].local;
        let mut mapping = Vec::new();
        let target = self.real_with(target, &mut mapping);
        let this_arg = self.real_with(this_arg, &mut mapping);
        let args: Vec<V> = args
            .iter()
            .map(|&a| self.real_with(a, &mut mapping))
            .collect();
        for (k, &a) in args.iter().enumerate() {
            self.i32c((cell + 8 * k as u32) as i32);
            self.tagged(a);
            self.store64(0);
        }
        self.tagged(target);
        self.tagged(this_arg);
        self.i32c(cell as i32);
        self.i32c(args.len() as i32);
        self.call("h_bind_fn");
        self.finish_virtual(v, "bind literal")
    }
    /// Takes an allocated object from the stack and replaces `v` with it.
    fn finish_virtual(&mut self, v: V, why: &'static str) -> V {
        let raw = self.local(I64);
        self.tee(raw);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard(why);
        self.get(raw);
        let w = self.take(Rep::Tagged, T_OBJ);
        self.st.moved();
        self.st.fresh.insert(w);
        for r in self.st.regs.iter_mut().filter(|r| **r == v) {
            *r = w;
        }
        w
    }
    /// Materializes `v` when it is virtual, sharing the result through `mapping`.
    pub(super) fn real_with(&mut self, v: V, mapping: &mut Vec<(V, V)>) -> V {
        if let Some(&(_, w)) = mapping.iter().find(|&&(x, _)| x == v) {
            return w;
        }
        if matches!(
            self.vals[v as usize].def,
            Def::VirtualArray(..)
                | Def::VirtualSplit { .. }
                | Def::VirtualObj { .. }
                | Def::VirtualRegExp { .. }
                | Def::VirtualClosure { .. }
                | Def::VirtualBoundFn { .. }
        ) {
            let w = self.make_real(v);
            mapping.push((v, w));
            return w;
        }
        v
    }
    /// Puts the frames of this function and everything inlined here where the engine looks for
    /// them.
    pub(super) fn push_frames(&mut self, resume: usize) {
        let n = self.frames.len();
        let fp = self.fp();
        for k in self.st.pushed..n {
            let (f, win, ret, construct, given) = {
                let x = &self.frames[k];
                (x.f, x.win, x.ret, x.construct, x.given)
            };
            let m = self.cx.meta_of(f);
            let (env, single, params, strict) = {
                let x = &self.cx.meta.fns[m];
                (x.env, x.single, x.params, x.strict)
            };
            let max_regs = self.cx.meta.fns[m].max_regs;
            let at = FRAME_SIZE as u32 * k as u32;
            // Word 0 (`base_ret_flags`): reg_base (+0), ret_dst (+4), flags (+6).
            self.get(fp);
            self.get(L_BASE);
            if win != 0 {
                self.i32c(win as i32);
                self.e(&[0x6A]);
            }
            self.store32(at);
            let flags = u32::from(
                if k == 0 { wind::vm::FRAME_IS_INVOKE } else { 0 }
                    | if strict { wind::vm::FRAME_IS_STRICT } else { 0 },
            );
            // A frame that is only here for the stack trace never returns through the interpreter.
            let _ = construct;
            // NO_RET equals Wind's NO_RESULT, so such a frame writes no result register.
            self.get(fp);
            self.i32c((u32::from(ret) | (flags << 16)) as i32);
            self.store32(at + 4);
            // Word 1 (`ptrs`): upvals and body pointers stay zero until `complete_frame`.
            self.get(fp);
            self.i64c(0);
            self.store64(at + 8);
            // Word 2 (`pc_upvals`): pc (+16) is written below; upvals_len (+20) starts at zero.
            self.get(fp);
            self.i32c(0);
            self.store32(at + 20);
            // Word 3 (`chunk_closure`): chunk (+24) and closure (+28).
            self.get(fp);
            self.i32c(0);
            self.load64(env);
            self.store64(at + 24);
            if !single {
                let cl = self.local(I32);
                self.closure_of(k);
                self.set(cl);
                self.get(fp);
                self.get(cl);
                self.store32(at + 28);
                // Virtual closures may skip check_callee, leaving env[0] unresolved (u32::MAX),
                // even after `make_real` replaces the virtual def with a materialized closure.
                let ch = self.local(I32);
                self.abs32(self.cx.abs.cells_ptr);
                self.get(cl);
                self.e(&[0x41, 4, 0x74, 0x6A]);
                self.load32(20);
                self.tee(ch);
                self.if_(VOID);
                self.get(fp);
                self.get(ch);
                self.store32(at + 24);
                self.end();
            }
            // Word 4 (`end_argc_cold`): reg_end (+32), argc (+36), cold_idx (+38 = 0xFFFF).
            self.get(fp);
            self.get(L_BASE);
            self.i32c(win as i32 + i32::from(max_regs));
            self.e(&[0x6A]);
            self.store32(at + 32);
            self.get(fp);
            let argc = match given {
                Some(v) => self.cint(v).unwrap_or(0) as u16,
                None => params,
            };
            self.i32c((u32::from(argc) | (0xFFFF << 16)) as i32);
            if let Some(v) = given.filter(|&v| self.cint(v).is_none()) {
                self.push(v, Rep::Int);
                self.e(&[0x72]);
            }
            self.store32(at + 36);
        }
        self.st.pushed = n;
        self.st.pcs.resize(n, None);
        for k in 0..n {
            let pc = if k + 1 == n {
                resume as u32
            } else {
                self.frames[k + 1].resume
            };
            if self.st.pcs[k] != Some(pc) {
                self.get(fp);
                self.i32c(pc as i32);
                self.store32(FRAME_SIZE as u32 * k as u32 + 16);
                self.st.pcs[k] = Some(pc);
            }
        }
        if self.st.flen != Some(n) {
            self.i32c(0);
            self.get(L_DEPTH);
            self.i32c(n as i32);
            self.e(&[0x6A]);
            self.store32(self.cx.abs.frames_len);
            self.st.flen = Some(n);
        }
        if !self.cx.opt.facts {
            self.st.pushed = 0;
            self.st.pcs.clear();
            self.st.flen = None;
        }
    }
    /// Other code ran: nothing about the heap is known any more. Registers in memory from `above`
    /// up were reused.
    pub(super) fn ran_code(&mut self, above: Option<u32>) {
        for f in &self.frames {
            for (&h, l) in &f.code.loops {
                if !l.effects
                    && (f.code.rank[&h]..=l.last).contains(&f.rank)
                    && self.cx.impure.insert((f.f, h))
                {
                    self.retry = true;
                }
            }
        }
        let s = &mut self.st;
        s.ckpt = None;
        s.maps.clear();
        s.loads.clear();
        s.moved();
        s.fresh.clear();
        s.arrays.clear();
        s.typed.clear();
        s.canon.retain(|k, v| k == v);
        s.p = false;
        s.fp = false;
        s.oks.clear();
        let above = above.unwrap_or(u32::MAX).min(self.end_of_registers());
        self.st.homes.retain(|&h, _| h < above);
    }
    /// The value of the register that has this place in memory.
    pub(super) fn register_at(&self, h: u32) -> Option<V> {
        let k = self.frames.iter().rposition(|f| f.win <= h)?;
        let regs = self.frames.get(k + 1).map_or(&self.st.regs, |g| &g.saved);
        let r = h - self.frames[k].win;
        regs.get(r as usize).copied()
    }
    /// The first register in memory behind those of the innermost frame. An inlined function that
    /// has returned can have left values there, but the engine starts its calls at this register
    /// and a collection clears everything from it up.
    pub(super) fn end_of_registers(&self) -> u32 {
        let f = self.frames.last().expect("a frame");
        f.win + u32::from(f.code.registers(&self.cx.fun(f.f).body))
    }

    // ------------------------------------------------------------ registers
    pub(super) fn reg(&mut self, r: usize) -> V {
        let f = self.frames.last().expect("a frame");
        if f.code.captured.has(r) {
            let h = f.win + r as u32;
            let p = self.p();
            self.get(p);
            self.load64(8 * h);
            return self.take(Rep::Tagged, T_ANY);
        }
        self.st.regs.get(r).copied().unwrap_or(self.undef)
    }
    pub(super) fn set_reg(&mut self, r: usize, v: V) {
        let f = self.frames.last().expect("a frame");
        if f.code.captured.has(r) {
            let h = f.win + r as u32;
            self.effect();
            self.st.homes.remove(&h);
            let v = if matches!(
                self.vals[v as usize].def,
                Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualRegExp { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            ) {
                self.make_real(v)
            } else {
                v
            };
            self.max_reg_written = self.max_reg_written.max(h + 1);
            let p = self.p();
            self.get(p);
            self.tagged(v);
            self.store64(8 * h);
            return;
        }
        if r < self.st.regs.len() {
            self.st.regs[r] = v;
        }
    }
}
