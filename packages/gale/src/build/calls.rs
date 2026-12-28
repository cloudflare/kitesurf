// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Calls and constructors.
use super::*;

/// Locals that read a dense array's first arguments into saved values.
struct DenseApply {
    tag: u32,
    ptr: u32,
    len: u32,
    loaded: Vec<u32>,
}

impl B<'_, '_> {
    // ------------------------------------------------------------ calls
    /// The only thing a call site ever called, when compiled code can do something with that.
    pub(super) fn callee(&self, t: &[Target]) -> Option<(Callee, Expect)> {
        let [t] = t else { return None };
        match *t {
            Target::Native(n) => self
                .cx
                .intrinsics
                .get(&n)
                .filter(|_| self.cx.opt.alloc)
                .map(|&k| (Callee::Native(k), Expect::Native(n))),
            t => self
                .cx
                .target_fn(t)
                .filter(|_| self.cx.opt.direct)
                .map(|g| (Callee::Fn(g), Expect::Any)),
        }
    }
    /// Checks that `v` is the expected function. False when this site cannot check it.
    pub(super) fn check_callee(&mut self, v: V, callee: &Callee, expect: Expect) -> bool {
        let want = match callee {
            Callee::Fn(g) => Expect::Fn(self.cx.meta_of(*g) as u32),
            Callee::Native(_) => expect,
        };
        if let Def::Up(f, index) = self.vals[v as usize].def
            && let Some(ok) = self.cx.up_expect(f, index, want)
        {
            if !self.st.oks.contains(&ok) {
                self.abs32(ok);
                self.e(&[0x45]);
                self.guard("callee changed");
                if self.cx.opt.facts {
                    self.st.oks.push(ok);
                }
            }
            return true;
        }
        match callee {
            Callee::Fn(g) if self.cx.fun(*g).profile.multi => {
                if self.st.instances.get(&v) == Some(g) {
                    return true;
                }
                self.object(v);
                if self.dead {
                    return true;
                }
                let m = self.cx.meta_of(*g);
                let env = self.cx.meta.fns[m].env;
                let a = self.addr(v);
                self.get(a);
                self.load8(26);
                self.i32c(3);
                self.e(&[0x47]);
                // A closure names its code next to the number of its data.
                self.get(a);
                self.load32(20);
                self.abs32(env);
                self.e(&[0x47, 0x72]);
                self.guard("closure of another function");
                if self.cx.opt.facts {
                    self.st.instances.insert(v, *g);
                }
                true
            }
            Callee::Fn(g) => {
                let m = self.cx.meta_of(*g);
                let env = self.cx.meta.fns[m].env;
                self.tagged(v);
                self.i32c(0);
                self.mem(0x35, 2, env + 4);
                self.i64c(TAG_OBJECT);
                self.e(&[0x84, 0x52]);
                self.guard("another callee");
                true
            }
            Callee::Native(_) => {
                let Expect::Native(n) = expect else {
                    return false;
                };
                self.object(v);
                if self.dead {
                    return true;
                }
                let a = self.addr(v);
                self.get(a);
                self.load32(28);
                self.i32c(n as i32);
                self.e(&[0x47]);
                self.get(a);
                self.load8(26);
                self.i32c(4);
                self.e(&[0x47, 0x72]);
                self.guard("another native callee");
                true
            }
        }
    }
    pub(super) fn args(&mut self, from: usize, n: usize) -> Vec<V> {
        (from..from + n).map(|r| self.reg(r)).collect()
    }
    /// Emits `upval_of_many` for an explicit closure `v`, caching it under the same key.
    pub(super) fn preload_upval(&mut self, g: usize, closure: V, index: usize) -> V {
        if !self.cx.fun(g).profile.multi {
            return self.upval(g, index);
        }
        let who = closure + 1;
        let key = (CELL, 0x8000_0000 | who << 10 | index as u32);
        if let Some(&v) = self.st.loads.get(&key) {
            return v;
        }
        let abs = self.cx.abs;
        let obj = self.local(I32);
        self.push(closure, Rep::Obj);
        self.set(obj);
        let ups = self.closure_ups_of_raw(obj);
        let cell = self.local(I32);
        self.abs32(abs.upvalues);
        self.get(ups);
        self.load32(4 * index as u32);
        self.i32c(abs.upvalue_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.set(cell);
        let v = self.cell_read(cell, T_ANY);
        if self.cx.opt.facts {
            self.st.loads.insert(key, v);
        }
        v
    }
    /// Whether the engine can answer calls of the built-in that this site called, see `h_answer`.
    fn asks_first(&self, i: &Ins, site: &Site) -> bool {
        if i.b > 2 || !self.cx.opt.alloc {
            return false;
        }
        let [Target::Native(n)] = site.targets[..] else {
            return false;
        };
        let (kind, result) = self.quiet(n);
        if kind == engine::Quiet::ObjValues && result == T_ANY {
            let f = self.frames.last().expect("a frame");
            let in_try = f.code.has_handlers
                && self
                    .cx
                    .fun(f.f)
                    .body
                    .handlers()
                    .iter()
                    .any(|h| (h.try_start..h.try_end).contains(&(i.pc as u32)));
            if in_try {
                return false;
            }
        }
        kind != engine::Quiet::No || engine::has_answer(self.cx.vm, n)
    }
    /// The quiet kind and result type of a built-in's answer.
    fn quiet(&self, native: u32) -> (wind::vm::gale::engine::Quiet, u16) {
        self.cx
            .quiet
            .get(native as usize)
            .copied()
            .unwrap_or((engine::Quiet::No, T_ANY))
    }
    /// Asks a built-in for its answer, and only calls it when there is none.
    fn ask_first(&mut self, i: &Ins, site: &Site, callee: V) {
        let [Target::Native(n)] = site.targets[..] else {
            return;
        };
        let this = if i.has_receiver() {
            self.reg(i.a + 1)
        } else {
            self.undef
        };
        let args = self.args(i.a + 2, i.b);
        self.ask_first_with(i, site, n, callee, this, &args, false);
    }
    /// Asks the built-in `n` for its answer, and only calls it when there is none. `callee` is
    /// checked at run time, and `args` has at most two entries.
    #[allow(clippy::too_many_arguments)]
    fn ask_first_with(
        &mut self,
        i: &Ins,
        site: &Site,
        n: u32,
        callee: V,
        this: V,
        args: &[V],
        via_call: bool,
    ) {
        let (quiet, result) = self.quiet(n);
        let count = args.len();
        self.other_code_in_loop();
        self.tagged(callee);
        self.tagged(this);
        for k in 0..2 {
            let v = args.get(k).copied().unwrap_or(self.undef);
            self.tagged(v);
        }
        if quiet == engine::Quiet::No {
            self.i32c(count as i32);
            self.call("h_answer");
            let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
            self.tagged(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("built-in needs the interpreter");
            // It can have changed the elements of an array.
            self.effect();
            self.st.arrays.clear();
            self.st.typed.clear();
            self.set_reg(i.a, v);
            return;
        }
        // A first argument that cannot be an object keeps replace and split on their text paths.
        let text_arg = args
            .first()
            .is_none_or(|&a| self.ty(a) & (T_OBJ | T_EMPTY) == 0)
            || (!via_call && site.b == T_STR);
        let (helper, why) = match quiet {
            engine::Quiet::Text
            | engine::Quiet::Convert
            | engine::Quiet::ObjToString
            | engine::Quiet::ObjProto
            | engine::Quiet::Pure
            | engine::Quiet::ArrayRead => ("h_quiet_pure", "built-in needs the interpreter"),
            engine::Quiet::ObjValues
            | engine::Quiet::ObjCtor
            | engine::Quiet::ArrayJoin
            | engine::Quiet::ArrayCtor => ("h_quiet_alloc", "built-in needs the interpreter"),
            engine::Quiet::Split if text_arg => ("h_quiet_alloc", "built-in needs the interpreter"),
            engine::Quiet::Split => ("h_quiet_rx", "built-in with effects needs the interpreter"),
            engine::Quiet::RxStr if text_arg => ("h_quiet_pure", "built-in needs the interpreter"),
            engine::Quiet::RxStr => ("h_quiet_rx", "built-in with effects needs the interpreter"),
            engine::Quiet::Test | engine::Quiet::Exec | engine::Quiet::RxMatch => {
                ("h_quiet_rx", "built-in with effects needs the interpreter")
            }
            engine::Quiet::No => unreachable!(),
        };
        self.i32c((n << 6 | (quiet as u32) << 2 | count as u32) as i32);
        self.call(helper);
        let v = self.take(Rep::Tagged, result & !T_EMPTY);
        self.tagged(v);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard(why);
        match quiet {
            engine::Quiet::Text
            | engine::Quiet::Convert
            | engine::Quiet::ObjToString
            | engine::Quiet::ObjProto
            | engine::Quiet::Pure
            | engine::Quiet::ArrayRead => {}
            engine::Quiet::ObjValues
            | engine::Quiet::ObjCtor
            | engine::Quiet::ArrayJoin
            | engine::Quiet::ArrayCtor => {
                self.st.moved();
            }
            engine::Quiet::Split => {
                if text_arg {
                    self.st.moved();
                } else {
                    self.effect();
                    self.wrote(&[0]);
                    self.st.moved();
                    self.st.arrays.clear();
                }
            }
            engine::Quiet::RxStr => {
                if !text_arg {
                    self.effect();
                    self.wrote(&[0]);
                    self.st.moved();
                    self.st.arrays.clear();
                }
            }
            engine::Quiet::Test => {
                self.effect();
                self.wrote(&[0]);
            }
            engine::Quiet::Exec | engine::Quiet::RxMatch => {
                self.effect();
                self.wrote(&[0]);
                self.st.moved();
                self.st.arrays.clear();
            }
            engine::Quiet::No => unreachable!(),
        }
        self.set_reg(i.a, v);
    }
    pub(super) fn call_op(&mut self, i: &Ins, site: &Site) -> Res<()> {
        let mut v = self.reg(i.a);
        if self.cx.opt.alloc && !self.dead && self.call_virtual(i, site, &mut v)? {
            return Ok(());
        }
        if self.cx.opt.alloc && !self.dead && self.call_bound(i, site, v)? {
            return Ok(());
        }
        if let Some((callee, expect)) = self.callee(&site.targets) {
            let this = if i.has_receiver() {
                self.reg(i.a + 1)
            } else {
                self.undef
            };
            let args = self.args(i.a + 2, i.b);
            let skip = matches!(
                &callee,
                Callee::Native(k) if !matches!(*k, Intrinsic::Call | Intrinsic::Apply)
                    && !self.will_intrinsic(*k, this, &args)
            );
            if !skip && self.check_callee(v, &callee, expect) {
                if self.dead {
                    return Ok(());
                }
                if let (Callee::Native(k), true) = (&callee, i.has_receiver())
                    && matches!(*k, Intrinsic::Call | Intrinsic::Apply)
                {
                    let settled = if matches!(*k, Intrinsic::Apply) {
                        self.apply_receiver(i, site, this, &args, None)?
                    } else {
                        self.call_receiver(i, site, this, &args, None)?
                    };
                    if settled || self.dead {
                        return Ok(());
                    }
                    if matches!(*k, Intrinsic::Call) && i.b > 0 {
                        self.call_through(i);
                        return Ok(());
                    }
                    if matches!(*k, Intrinsic::Apply) && self.apply_fast_helper(i, args.len()) {
                        return Ok(());
                    }
                } else if self.enter(i, &callee, v, this, &args)? {
                    return Ok(());
                }
            }
        }
        if !self.dead && self.asks_first(i, site) {
            self.ask_first(i, site, v);
        } else if !self.dead && !self.call_one_of(i, site, v)? {
            self.any_call(i, None);
        }
        Ok(())
    }
    /// Calls a virtual closure or bound function without making it first; false when it stays real.
    fn call_virtual(&mut self, i: &Ins, site: &Site, v: &mut V) -> Res<bool> {
        match self.vals[*v as usize].def.clone() {
            Def::VirtualClosure { chunk, ups, .. } => {
                let this = if i.has_receiver() {
                    self.reg(i.a + 1)
                } else {
                    self.undef
                };
                let args = self.args(i.a + 2, i.b);
                if site.r & R_GENERAL == 0
                    && let Some(g) = self
                        .cx
                        .compiled_chunk(chunk)
                        .filter(|&g| self.takes(g, args.len()))
                {
                    let Some(this) = self.call_this(g, this) else {
                        *v = self.make_real(*v);
                        return Ok(false);
                    };
                    if self.dead {
                        return Ok(true);
                    }
                    if self.cx.fun(g).body.consts.iter().any(|c| c.is_gc_managed()) {
                        let m = self.cx.meta_of(g);
                        let env = self.cx.meta.fns[m].env;
                        self.abs32(env);
                        self.i32c(-1);
                        self.e(&[0x46]);
                        self.guard("closure of another function");
                        if self.dead {
                            return Ok(true);
                        }
                    }
                    let win = self.win() + i.a as u32 + 1;
                    if self.call_known_to_virtual(
                        i,
                        g,
                        *v,
                        this,
                        &args,
                        win,
                        false,
                        Some(i.a),
                        Some(ups),
                    )? {
                        return Ok(true);
                    }
                    if self.dead {
                        return Ok(true);
                    }
                }
                *v = self.make_real(*v);
                Ok(false)
            }
            Def::VirtualBoundFn {
                target,
                this_arg,
                args: bound,
            } => {
                let call_args = self.args(i.a + 2, i.b);
                let mut combined = Vec::with_capacity(bound.len() + call_args.len());
                combined.extend_from_slice(&bound);
                combined.extend_from_slice(&call_args);
                let win = self.win() + i.a as u32 + 1;
                match self.vals[target as usize].def.clone() {
                    Def::VirtualClosure { chunk, ups, .. } => {
                        let Some(g) = self
                            .cx
                            .compiled_chunk(chunk)
                            .filter(|&g| self.takes(g, combined.len()))
                        else {
                            *v = self.make_real(*v);
                            return Ok(false);
                        };
                        let Some(this_arg) = self.call_this(g, this_arg) else {
                            *v = self.make_real(*v);
                            return Ok(false);
                        };
                        if self.dead {
                            return Ok(true);
                        }
                        if self.cx.fun(g).body.consts.iter().any(|c| c.is_gc_managed()) {
                            let m = self.cx.meta_of(g);
                            let env = self.cx.meta.fns[m].env;
                            self.abs32(env);
                            self.i32c(-1);
                            self.e(&[0x46]);
                            self.guard("closure of another function");
                            if self.dead {
                                return Ok(true);
                            }
                        }
                        if self.call_known_to_virtual(
                            i,
                            g,
                            target,
                            this_arg,
                            &combined,
                            win,
                            false,
                            Some(i.a),
                            Some(ups),
                        )? {
                            return Ok(true);
                        }
                        if self.dead {
                            return Ok(true);
                        }
                        *v = self.make_real(*v);
                        Ok(false)
                    }
                    _ => {
                        let inner = match site.inner[..] {
                            [Target::Fn(_)] => self.cx.target_fn(site.inner[0]),
                            _ => None,
                        };
                        let Some(g) = inner.filter(|_| self.cx.opt.direct) else {
                            *v = self.make_real(*v);
                            return Ok(false);
                        };
                        if !self.check_callee(target, &Callee::Fn(g), Expect::Any) {
                            *v = self.make_real(*v);
                            return Ok(false);
                        }
                        if self.dead {
                            return Ok(true);
                        }
                        if self.enter(i, &Callee::Fn(g), target, this_arg, &combined)? {
                            Ok(true)
                        } else {
                            *v = self.make_real(*v);
                            Ok(false)
                        }
                    }
                }
            }
            _ => Ok(false),
        }
    }
    /// Reads the value of bound upvalue cell `index` at `ups` in `upvals`.
    fn bound_cell(&mut self, ups: u32, upvals: u32, index: usize, ty: u16) -> V {
        let abs = self.cx.abs;
        self.get(upvals);
        self.get(ups);
        self.load32(4 * index as u32);
        self.i32c(abs.upvalue_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.load64(0);
        self.i64c(TAG_DEAD);
        self.e(&[0x85]);
        self.take(Rep::Tagged, ty)
    }
    /// Calls a real bound function the profile saw, without the engine's call path.
    fn call_bound(&mut self, i: &Ins, site: &Site, v: V) -> Res<bool> {
        if !matches!(site.targets[..], [Target::Other])
            || !matches!(site.inner[..], [Target::Fn(_)])
            || !(1..=5).contains(&site.first)
        {
            return Ok(false);
        }
        let k = (site.first - 1) as usize;
        if BOUND_CELLS + k > 5 {
            return Ok(false);
        }
        let Some(g) = self
            .cx
            .target_fn(site.inner[0])
            .filter(|_| self.cx.opt.direct)
        else {
            return Ok(false);
        };
        if !self.takes(g, k + i.b) {
            return Ok(false);
        }
        let call_args = self.args(i.a + 2, i.b);
        self.object(v);
        if self.dead {
            return Ok(true);
        }
        let a = self.addr(v);
        self.get(a);
        self.load8(26);
        self.i32c(ObjectKind::Closure.as_u8() as i32);
        self.e(&[0x47]);
        self.guard("callee is no closure");
        self.get(a);
        self.load32(24);
        self.i32c(BOUND_FLAG);
        self.e(&[0x71, 0x45]);
        self.guard("another callee");
        let abs = self.cx.abs;
        let data = self.local(I32);
        self.abs32(abs.closures);
        self.get(a);
        self.load32(16);
        self.i32c(abs.closure_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.set(data);
        let raw = self.local(I32);
        self.get(data);
        self.load32(abs.closure_ups);
        self.tee(raw);
        self.i32c(7);
        self.e(&[0x71]);
        self.i32c((BOUND_CELLS + k) as i32);
        self.e(&[0x47]);
        self.guard("another callee");
        let ups = self.upval_list_small(raw);
        let upvals = self.local(I32);
        self.abs32(abs.upvalues);
        self.set(upvals);
        self.get(data);
        self.load32(abs.closure_env);
        let target = self.take(Rep::Obj, T_OBJ);
        self.push(target, Rep::Obj);
        self.e(&[0x45]);
        self.guard("another callee");
        let home = self.local(I32);
        self.get(data);
        self.load32(abs.closure_home);
        self.tee(home);
        self.e(&[0x45]);
        self.if_(I64);
        self.get(upvals);
        self.get(ups);
        self.load32(4);
        self.i32c(abs.upvalue_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.load64(0);
        self.i64c(TAG_DEAD);
        self.e(&[0x85]);
        self.else_();
        self.get(home);
        self.e(&[0xAD]);
        self.i64c(TAG_OBJECT);
        self.e(&[0x84]);
        self.end();
        let this_bound = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        let mut combined = Vec::with_capacity(k + call_args.len());
        for j in 0..k {
            combined.push(self.bound_cell(ups, upvals, BOUND_CELLS + j, T_ANY & !T_EMPTY));
        }
        combined.extend(call_args);
        if !self.check_callee(target, &Callee::Fn(g), Expect::Any) {
            return Ok(false);
        }
        if self.dead {
            return Ok(true);
        }
        let ta = self.addr(target);
        self.get(ta);
        self.load32(24);
        self.i32c(i32::from(wind::heap::FLAG_CTOR));
        self.e(&[0x71]);
        self.guard("another callee");
        self.enter(i, &Callee::Fn(g), target, this_bound, &combined)
    }
    /// The method `ic` of a string, from a cache that any change to the prototypes invalidates.
    pub(super) fn string_method(&mut self, recv: V, ic: usize) -> Option<V> {
        if !self.is_string(recv) {
            return None;
        }
        let name = self.name_id(ic)?;
        let at = self.cx.places(1);
        let out = self.local(I64);
        self.abs32(at + 8);
        self.if_(VOID);
        self.i32c(at as i32);
        self.i32c(name);
        self.call("h_fill_str");
        self.tee(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("read needs the interpreter");
        self.else_();
        self.i32c(0);
        self.load64(at + 16);
        self.set(out);
        self.end();
        self.get(out);
        Some(self.take(Rep::Tagged, T_ANY))
    }
    /// The method `ic` of a number, from a cache that any change to the prototypes invalidates.
    pub(super) fn number_method(&mut self, recv: V, ic: usize) -> Option<V> {
        if !self.is_num(recv) {
            return None;
        }
        let name = self.name_id(ic)?;
        let at = self.cx.places(1);
        let out = self.local(I64);
        self.abs32(at + 8);
        self.if_(VOID);
        self.i32c(at as i32);
        self.i32c(name);
        self.call("h_fill_num");
        self.tee(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("read needs the interpreter");
        self.else_();
        self.i32c(0);
        self.load64(at + 16);
        self.set(out);
        self.end();
        self.get(out);
        Some(self.take(Rep::Tagged, T_ANY))
    }
    /// Whether `v` is a number, guarding and falling back otherwise.
    fn is_num(&mut self, v: V) -> bool {
        let t = self.ty(v);
        if t & T_NUM == 0 {
            self.bail("not a number");
            return false;
        }
        if t & !T_NUM != 0 {
            self.tagged(v);
            self.i64c(0x0001_0000_0000_0000);
            self.e(&[0x7C]);
            self.i64c(0xFFFA_0000_0000_0000);
            self.e(&[0x5A]);
            self.guard("not a number");
            self.st.ty.insert(v, t & T_NUM);
        }
        true
    }
    /// Calls the method that was found for a site which calls several, or a builtin.
    fn call_found(&mut self, i: &Ins, site: &Site, method: Option<V>) -> Res<()> {
        if self.dead {
            return Ok(());
        }
        if let Some(v) = method
            && self.call_one_of(i, site, v)?
        {
            return Ok(());
        }
        match method {
            Some(v) if self.asks_first(i, site) => self.ask_first(i, site, v),
            Some(v) => {
                self.set_reg(i.a, v);
                self.any_call(i, None);
            }
            None => self.any_call(i, Some(i.c)),
        }
        Ok(())
    }
    /// Which code a closure has, for functions with several closures.
    fn closure_code(&mut self, v: V) -> V {
        let code = self.local(I32);
        self.i32c(0);
        self.set(code);
        self.is_object(v);
        self.if_(VOID);
        let at = self.local(I32);
        self.abs32(self.cx.abs.cells_ptr);
        self.push(v, Rep::Obj);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.tee(at);
        self.load8(26);
        self.i32c(3);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(at);
        self.load32(20);
        self.set(code);
        self.end();
        self.end();
        code
    }
    /// Whether `v` is the function of `g`, by its closure code when `multi`, else its environment.
    fn is_fn(&mut self, v: V, g: usize, code: Option<V>) {
        let m = self.cx.meta_of(g);
        let env = self.cx.meta.fns[m].env;
        if let Some(code) = code {
            self.get(code);
            self.abs32(env);
            self.e(&[0x46]);
        } else {
            self.tagged(v);
            self.i32c(0);
            self.mem(0x35, 2, env + 4);
            self.i64c(TAG_OBJECT);
            self.e(&[0x84, 0x51]);
        }
    }
    /// Pushes whether `v` is the built-in function with index `n`.
    fn is_native(&mut self, v: V, n: u32) {
        let bits = self.local(I64);
        self.tagged(v);
        self.set(bits);
        self.get(bits);
        self.e(&[0x42, 47, 0x88, 0xA7]);
        self.i32c(OBJECT_BITS);
        self.e(&[0x46]);
        self.if_(I32);
        let a = self.local(I32);
        self.abs32(self.cx.abs.cells_ptr);
        self.get(bits);
        self.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
        self.tee(a);
        self.load8(26);
        self.i32c(ObjectKind::NativeFn.as_u8() as i32);
        self.e(&[0x46]);
        self.get(a);
        self.load32(28);
        self.i32c(n as i32);
        self.e(&[0x46, 0x71]);
        self.else_();
        self.i32c(0);
        self.end();
    }
    /// A site that called a few functions: compares the function it has now with each of them, and
    /// calls the one that it is without the engine. False when nothing was emitted.
    fn call_one_of(&mut self, i: &Ins, site: &Site, v: V) -> Res<bool> {
        // The list of targets ends at five, so there can be more.
        if !(2..=4).contains(&site.targets.len())
            || self.nest != 0
            || !self.cx.opt.direct
            || !self.cx.opt.facts
        {
            return Ok(false);
        }
        let known: Vec<usize> = site
            .targets
            .iter()
            .filter_map(|&t| self.cx.target_fn(t))
            .filter(|&g| self.cx.fun(g).index.is_some())
            .collect();
        let intrinsics: Vec<(u32, Intrinsic)> = site
            .targets
            .iter()
            .filter_map(|&t| match t {
                Target::Native(n) => self.cx.intrinsics.get(&n).copied().map(|k| (n, k)),
                _ => None,
            })
            .filter(|&(_, k)| {
                !matches!(k, Intrinsic::Call | Intrinsic::Apply)
                    && (i.op == Opcode::CallMethodIc || !matches!(k, Intrinsic::Each(_)))
            })
            .collect();
        if known.is_empty() && intrinsics.is_empty() {
            return Ok(false);
        }
        let this = if i.has_receiver() {
            self.reg(i.a + 1)
        } else {
            self.undef
        };
        let args = self.args(i.a + 2, i.b);
        let natives: Vec<(u32, Intrinsic)> = intrinsics
            .into_iter()
            .filter(|&(_, k)| self.will_intrinsic(k, this, &args))
            .collect();
        if known.is_empty() && natives.is_empty() {
            return Ok(false);
        }
        // Which code a closure has, for functions with several closures.
        let mut code = None;
        if known.iter().any(|&g| self.cx.fun(g).profile.multi) {
            code = Some(self.closure_code(v));
        }
        let mut ends = Vec::new();
        for g in known {
            let multi = self.cx.fun(g).profile.multi;
            self.is_fn(v, g, if multi { code } else { None });
            let (yes, no) = (self.new_block(), self.new_block());
            let to = |to| Edge { to, moves: vec![] };
            self.blocks[self.cur].term = Term::If(to(yes), to(no));
            let before = self.st.clone();
            self.cur = yes;
            self.st.ty.insert(v, T_OBJ);
            if multi {
                self.st.instances.insert(v, g);
            }
            let called = self.enter(i, &Callee::Fn(g), v, this, &args)?;
            if !called && !self.dead {
                self.set_reg(i.a, v);
                self.any_call(i, None);
            }
            if !self.dead {
                ends.push((self.st.clone(), self.cur, 0));
                self.blocks[self.cur].term = Term::Jump(Edge::default());
            }
            self.cur = no;
            self.st = before;
            self.dead = false;
        }
        for (n, k) in natives {
            self.is_native(v, n);
            let (yes, no) = (self.new_block(), self.new_block());
            let to = |to| Edge { to, moves: vec![] };
            self.blocks[self.cur].term = Term::If(to(yes), to(no));
            let before = self.st.clone();
            self.cur = yes;
            self.st.ty.insert(v, T_OBJ);
            let called = self.enter(i, &Callee::Native(k), v, this, &args)?;
            if !called && !self.dead {
                self.set_reg(i.a, v);
                self.any_call(i, None);
            }
            if !self.dead {
                ends.push((self.st.clone(), self.cur, 0));
                self.blocks[self.cur].term = Term::Jump(Edge::default());
            }
            self.cur = no;
            self.st = before;
            self.dead = false;
        }
        self.set_reg(i.a, v);
        self.any_call(i, None);
        if self.improve {
            self.spoiled();
        }
        ends.push((self.st.clone(), self.cur, 0));
        self.blocks[self.cur].term = Term::Jump(Edge::default());
        let f = self.frames.last().expect("a frame");
        let mut live = f.code.live_at(i.next);
        if f.construct {
            live.add(0);
        }
        self.merge(ends, &live);
        Ok(true)
    }
    /// A method that several classes have, each its own: decides by shape and prototype, with
    /// places for each of the functions, so that the function itself needs no comparison. False
    /// when nothing was emitted.
    fn call_by_class(&mut self, i: &Ins, site: &Site, recv: V) -> Res<bool> {
        let known: Vec<usize> = site
            .targets
            .iter()
            .filter_map(|&t| self.cx.target_fn(t))
            .filter(|&g| self.cx.fun(g).index.is_some())
            .collect();
        let few = (2..=4).contains(&site.targets.len()) && known.len() == site.targets.len();
        if !self.improve
            || !few
            || site.many
            || site.a != T_OBJ
            || site.r & (R_ENGINE | R_FAILED) != 0
            || self.nest != 0
            || !self.cx.opt.direct
            || !self.cx.opt.alloc
        {
            return Ok(false);
        }
        let Some(maps) = self.maps_for(recv, site) else {
            return Ok(false);
        };
        let Some(name) = self.name_at(i.c) else {
            return Ok(false);
        };
        let plain = |m: &M| m.0 != 1 && !(2..5).contains(&m.0) && meta_kind(*m) == 1;
        if !maps.iter().all(plain) || maps.iter().any(|&m| self.cx.slot(m, &name).is_some()) {
            return Ok(false);
        }
        let Some(name_id) = self.name_id(i.c) else {
            return Ok(false);
        };
        let mut shapes = Vec::new();
        let left = self.check_most(recv, &maps, Some(&mut shapes));
        if self.dead {
            return Ok(true);
        }
        if shapes.is_empty() {
            shapes = left.iter().map(|m| m.0).collect();
            shapes.sort_unstable();
            shapes.dedup();
        }
        let args = self.args(i.a + 2, i.b);
        // A function that classes with several shapes share needs more places.
        let more = (shapes.len() + 1).saturating_sub(known.len());
        let ways = more.clamp(1, 3) as u32;
        let (word, a) = (self.local(I64), self.addr(recv));
        self.get(a);
        self.load64(0);
        self.set(word);
        let edge = |to| Edge { to, moves: vec![] };
        let mut arms = Vec::new();
        for &g in &known {
            let ways = if self.cx.fun(g).profile.multi {
                1
            } else {
                ways
            };
            let at = self.cx.places(ways);
            for k in 0..ways {
                self.get(word);
                self.i32c(0);
                self.load64(at + 8 + 16 * k);
                self.e(&[0x51]);
                if k > 0 {
                    self.e(&[0x72]);
                }
            }
            let (yes, no) = (self.new_block(), self.new_block());
            self.blocks[self.cur].term = Term::If(edge(yes), edge(no));
            arms.push((g, at, ways, vec![(self.st.clone(), yes, 0)]));
            self.cur = no;
        }
        // Nobody asked for this class here before.
        for (k, &shape) in shapes.iter().enumerate() {
            self.get(word);
            self.e(&[0xA7]);
            self.i32c(shape as i32);
            self.e(&[0x47]);
            if k > 0 {
                self.e(&[0x71]);
            }
        }
        self.guard("other map");
        for (g, at, ways, ways_in) in &mut arms {
            let want = self.cx.meta_of(*g) as i32 + 1;
            self.i32c(*at as i32);
            self.i32c(*ways as i32 | ONLY_LASTING as i32);
            self.push(recv, Rep::Obj);
            self.i32c(name_id);
            self.i32c(want);
            self.call("h_fill_get");
            self.i64c(SENTINEL);
            self.e(&[0x52]);
            let (yes, no) = (self.new_block(), self.new_block());
            self.blocks[self.cur].term = Term::If(edge(yes), edge(no));
            ways_in.push((self.st.clone(), yes, 0));
            self.cur = no;
        }
        // The engine finds it, whatever it is.
        let rest = (self.st.clone(), self.cur);
        let f = self.frames.last().expect("a frame");
        let mut live = f.code.live_at(i.pc);
        if f.construct {
            live.add(0);
        }
        let mut ends = Vec::new();
        for (g, at, _, ways_in) in arms {
            for (_, blk, _) in &ways_in {
                self.blocks[*blk].term = Term::Jump(Edge::default());
            }
            self.merge(ways_in, &live);
            for (k, &shape) in shapes.iter().enumerate() {
                self.get(word);
                self.e(&[0xA7]);
                self.i32c(shape as i32);
                self.e(&[0x46]);
                if k > 0 {
                    self.e(&[0x72]);
                }
            }
            self.assume();
            let multi = self.cx.fun(g).profile.multi;
            let fv = if multi {
                self.i32c(0);
                self.load64(at + 16);
                self.take(Rep::Tagged, T_OBJ)
            } else {
                let m = self.cx.meta_of(g);
                self.abs32(self.cx.meta.fns[m].env + 4);
                self.take(Rep::Obj, T_OBJ)
            };
            if multi {
                self.st.instances.insert(fv, g);
            }
            if !self.enter(i, &Callee::Fn(g), fv, recv, &args)? && !self.dead {
                self.set_reg(i.a, fv);
                self.any_call(i, None);
            }
            if !self.dead {
                ends.push((self.st.clone(), self.cur, 0));
                self.blocks[self.cur].term = Term::Jump(Edge::default());
            }
        }
        (self.st, self.cur) = rest;
        self.dead = false;
        self.any_call(i, Some(i.c));
        self.spoiled();
        ends.push((self.st.clone(), self.cur, 0));
        self.blocks[self.cur].term = Term::Jump(Edge::default());
        let f = self.frames.last().expect("a frame");
        let live = f.live_at(i.next);
        self.merge(ends, &live);
        Ok(true)
    }
    /// The value that the well-known prototype `proto` has under `name` for a method call.
    /// Shaped prototypes read their own slot; dictionaries use the invalidated prototype cache.
    fn proto_method(&mut self, proto: ObjectId, name: &str, ic: usize, want: u32) -> V {
        let h = self.cx.vm.heap.header(proto);
        let atom = self.cx.vm.atoms.intern(name);
        if h.shape.is_dynamic()
            && let Some(slot) = self.cx.vm.heap.shapes.lookup(h.shape, atom)
            && !slot.flags.is_accessor()
        {
            let meta = u32::from(h.flags)
                | u32::from(h.kind.as_u8()) << 16
                | u32::from(h.inline_cap) << 24;
            let (cap, off) = (u32::from(h.inline_cap), u32::from(slot.offset));
            self.i32c(proto.raw() as i32);
            let pv = self.take(Rep::Obj, T_OBJ);
            self.check_maps(pv, &[(h.shape.0, meta)]);
            let place = if off < cap {
                Place::Inline(off)
            } else {
                Place::Over(off - cap)
            };
            return self.load_place(pv, place);
        }
        self.i32c(proto.raw() as i32);
        let pv = self.take(Rep::Obj, T_OBJ);
        let dict = self.cx.vm.heap.shape_of(proto) == ShapeId::DICT;
        self.inherited_by(pv, dict, ic, want, 1, &[])
    }
    pub(super) fn method_op(&mut self, i: &Ins, site: &Site) -> Res<()> {
        let Some(name) = self.name_at(i.c) else {
            self.any_call(i, Some(i.c));
            return Ok(());
        };
        let recv = self.reg(i.a + 1);
        if self.cx.opt.alloc
            && matches!(self.vals[recv as usize].def, Def::VirtualRegExp { .. })
            && let Some((Callee::Native(k), expect)) = self.callee(&site.targets)
            && ((&*name == "test" && k == Intrinsic::RegExpTest)
                || (&*name == "exec" && k == Intrinsic::RegExpExec))
            && let Some(proto) = self.cx.vm.intrinsics.regexp_proto
        {
            let args = self.args(i.a + 2, i.b);
            if self.will_intrinsic(k, recv, &args) {
                let callee = Callee::Native(k);
                let want = match expect {
                    Expect::Native(n) => n | 1 << 31,
                    _ => 0,
                };
                let fv = self.proto_method(proto, &name, i.c, want);
                if self.dead {
                    return Ok(());
                }
                if self.check_callee(fv, &callee, expect) {
                    if self.dead {
                        return Ok(());
                    }
                    if self.enter(i, &callee, fv, recv, &args)? {
                        return Ok(());
                    }
                }
            }
        }
        if self.cx.opt.alloc
            && matches!(
                self.vals[recv as usize].def,
                Def::Keys(_) | Def::VirtualSplit { .. }
            )
            && let Some((Callee::Native(k @ Intrinsic::Each(_)), expect)) =
                self.callee(&site.targets)
            && let Some(proto) = self.cx.vm.intrinsics.array_proto
        {
            let args = self.args(i.a + 2, i.b);
            if self.will_intrinsic(k, recv, &args) {
                let callee = Callee::Native(k);
                let want = match expect {
                    Expect::Native(n) => n | 1 << 31,
                    _ => 0,
                };
                let fv = self.proto_method(proto, &name, i.c, want);
                if self.dead {
                    return Ok(());
                }
                if self.check_callee(fv, &callee, expect) {
                    if self.dead {
                        return Ok(());
                    }
                    if self.enter(i, &callee, fv, recv, &args)? {
                        return Ok(());
                    }
                }
            }
            self.make_real(recv);
        }
        if self.dead {
            return Ok(());
        }
        let recv = self.reg(i.a + 1);
        if self.call_by_class(i, site, recv)? {
            return Ok(());
        }
        if site.a == T_STR && self.cx.opt.alloc {
            let Some(fv) = self.string_method(recv, i.c) else {
                return Ok(());
            };
            if let Some((callee, expect)) = self.callee(&site.targets) {
                let args = self.args(i.a + 2, i.b);
                let skip = matches!(
                    &callee,
                    Callee::Native(k) if !matches!(*k, Intrinsic::Call | Intrinsic::Apply)
                        && !self.will_intrinsic(*k, recv, &args)
                );
                if !skip
                    && self.check_callee(fv, &callee, expect)
                    && !self.dead
                    && self.enter(i, &callee, fv, recv, &args)?
                {
                    return Ok(());
                }
            }
            return self.call_found(i, site, Some(fv));
        }
        if site.a != 0 && site.a & !T_NUM == 0 && self.cx.opt.alloc {
            let Some(fv) = self.number_method(recv, i.c) else {
                return Ok(());
            };
            if let Some((callee, expect)) = self.callee(&site.targets) {
                let args = self.args(i.a + 2, i.b);
                let skip = matches!(
                    &callee,
                    Callee::Native(k) if !matches!(*k, Intrinsic::Call | Intrinsic::Apply)
                        && !self.will_intrinsic(*k, recv, &args)
                );
                if !skip
                    && self.check_callee(fv, &callee, expect)
                    && !self.dead
                    && self.enter(i, &callee, fv, recv, &args)?
                {
                    return Ok(());
                }
            }
            return self.call_found(i, site, Some(fv));
        }
        // An array iterator's shape has hidden fields that no profile can name, and map and set
        // iterators are dictionaries, so maps cannot tell us `next`. The any cache resolves it
        // and the callee check rejects a changed prototype method.
        let mut tried = false;
        if let Some((callee, expect)) = self.callee(&site.targets)
            && site.a == T_OBJ
            && site.r & R_ENGINE == 0
            && self.cx.opt.alloc
            && (site.many
                || site.maps.len() > 1 && site.maps.iter().any(|m| m.0 == 1)
                || matches!(
                    &callee,
                    Callee::Native(Intrinsic::ArrayIterNext | Intrinsic::CollIterNext(_))
                ))
            && !self.st.maps.contains_key(&recv)
        {
            let Some(fv) = self.get_any(recv, i.c) else {
                return Ok(());
            };
            tried = true;
            let args = self.args(i.a + 2, i.b);
            let skip = matches!(
                &callee,
                Callee::Native(k) if !matches!(*k, Intrinsic::Call | Intrinsic::Apply)
                    && !self.will_intrinsic(*k, recv, &args)
            );
            if !skip && self.check_callee(fv, &callee, expect) {
                if self.dead {
                    return Ok(());
                }
                if self.enter(i, &callee, fv, recv, &args)? {
                    return Ok(());
                }
            }
        } else if let Some((callee, expect)) = self.callee(&site.targets)
            && site.a == T_OBJ
            && site.r & R_ENGINE == 0
            && let Some(maps) = self.maps_for(recv, site)
            && maps.iter().all(|m| {
                !(2..5).contains(&m.0)
                    && m.0 != 1
                    && meta_kind(*m) == 19
                    && self.cx.slot(*m, &name).is_none()
            })
        {
            // TypedArrays and DataViews look up named methods on their prototype; the receiver
            // itself is exotic, so the lookup runs on the prototype to stay cacheable.
            tried = true;
            let args = self.args(i.a + 2, i.b);
            let skip = matches!(
                &callee,
                Callee::Native(k) if !matches!(*k, Intrinsic::Call | Intrinsic::Apply)
                    && !self.will_intrinsic(*k, recv, &args)
            );
            if !skip {
                self.check_maps(recv, &maps);
                if self.dead {
                    return Ok(());
                }
                let a = self.addr(recv);
                self.get(a);
                self.load32(4);
                let proto = self.take(Rep::Obj, T_OBJ);
                let want = match (&callee, expect) {
                    (Callee::Fn(g), _) => self.cx.meta_of(*g) as u32 + 1,
                    (_, Expect::Native(n)) => n | 1 << 31,
                    _ => 0,
                };
                let fv = self.inherited_by(proto, true, i.c, want, 1, &[]);
                if self.dead {
                    return Ok(());
                }
                if self.check_callee(fv, &callee, expect) {
                    if self.dead {
                        return Ok(());
                    }
                    if self.enter(i, &callee, fv, recv, &args)? {
                        return Ok(());
                    }
                }
            }
        } else if let Some((callee, expect)) = self.callee(&site.targets)
            && site.a == T_OBJ
            && let Some(maps) = self.maps_for(recv, site)
            && maps
                .iter()
                .all(|m| !(2..5).contains(&m.0) && !matches!(meta_kind(*m), 6 | 7 | 19))
        {
            let places: Vec<Option<Place>> = maps
                .iter()
                .map(|m| {
                    if m.0 == 1 {
                        None
                    } else {
                        self.cx.slot(*m, &name)
                    }
                })
                .collect();
            let dict = maps.iter().all(|m| m.0 == 1);
            if dict && !matches!(&callee, Callee::Native(Intrinsic::Call | Intrinsic::Apply)) {
                let Some(fv) = self.dict_get(recv, i.c, false) else {
                    return Ok(());
                };
                let args = self.args(i.a + 2, i.b);
                let skip = matches!(
                    &callee,
                    Callee::Native(k) if !matches!(*k, Intrinsic::Call | Intrinsic::Apply)
                        && !self.will_intrinsic(*k, recv, &args)
                );
                if !skip && self.check_callee(fv, &callee, expect) {
                    if self.dead {
                        return Ok(());
                    }
                    if self.enter(i, &callee, fv, recv, &args)? {
                        return Ok(());
                    }
                }
                if !self.dead {
                    self.any_call(i, Some(i.c));
                }
                return Ok(());
            }
            if places.iter().all(|p| *p == places[0]) && (dict || maps.iter().all(|m| m.0 != 1)) {
                // The comparison for an inherited method covers the shape.
                let mut shapes = Vec::new();
                if dict {
                    self.object(recv);
                } else {
                    let later = places[0].is_none().then_some(&mut shapes);
                    self.check_most(recv, &maps, later);
                }
                if self.dead {
                    return Ok(());
                }
                let (ok, fv) = if let Some(p) = places[0] {
                    let v = self.load_place(recv, p);
                    (self.check_callee(v, &callee, expect), v)
                } else {
                    let want = match (&callee, expect) {
                        (Callee::Fn(g), _) => self.cx.meta_of(*g) as u32 + 1,
                        (_, Expect::Native(n)) => n | 1 << 31,
                        _ => 0,
                    };
                    // Several shapes may call one inherited function on different prototypes.
                    let count = shapes_in(&maps);
                    let ways = count.max(if count > 1 { 4 } else { 1 });
                    (
                        true,
                        self.inherited_by(recv, dict, i.c, want, ways, &shapes),
                    )
                };
                if self.dead {
                    return Ok(());
                }
                tried = true;
                let args = self.args(i.a + 2, i.b);
                // `f.call(this, ...)` is a call of `f`.
                if let (true, Callee::Native(k)) = (ok, &callee)
                    && matches!(*k, Intrinsic::Call | Intrinsic::Apply)
                {
                    let settled = if matches!(*k, Intrinsic::Apply) {
                        self.apply_receiver(i, site, recv, &args, Some(i.c))?
                    } else {
                        self.call_receiver(i, site, recv, &args, Some(i.c))?
                    };
                    if settled || self.dead {
                        return Ok(());
                    }
                    if matches!(*k, Intrinsic::Call) && i.b > 0 {
                        self.call_through(i);
                        return Ok(());
                    }
                    if matches!(*k, Intrinsic::Apply) && self.apply_fast_helper(i, args.len()) {
                        return Ok(());
                    }
                } else if ok && self.enter(i, &callee, fv, recv, &args)? {
                    return Ok(());
                }
            }
        }
        if !self.dead
            && site.r & R_ENGINE != 0
            && site.r & R_INHERITED == 0
            && !site.many
            && site.a == T_OBJ
            && !site.maps.is_empty()
            && self.cx.opt.direct
            && self.cx.opt.alloc
            && let [Target::Fn(_)] = site.inner[..]
            && let Some(g) = self.cx.target_fn(site.inner[0])
        {
            let dict = site.maps.iter().all(|m| m.0 == 1);
            let gf = if dict {
                self.object(recv);
                if self.dead {
                    return Ok(());
                }
                self.dict_get(recv, i.c, true)
            } else if let Some(maps) = self.maps_for(recv, site)
                && maps
                    .iter()
                    .all(|&m| self.cx.accessor_slot(m, &name).is_some())
            {
                self.object(recv);
                if self.dead {
                    return Ok(());
                }
                let left = self.check_maps(recv, &maps);
                if self.dead {
                    return Ok(());
                }
                let groups = Self::by(&left, |m| {
                    self.cx
                        .accessor_slot(m, &name)
                        .expect("checked accessor slot")
                });
                Some(self.read_accessor_getter(recv, &left, &groups))
            } else {
                None
            };
            if let Some(gf) = gf {
                if self.dead {
                    return Ok(());
                }
                if self.check_callee(gf, &Callee::Fn(g), Expect::Any) {
                    if self.dead {
                        return Ok(());
                    }
                    let args = self.args(i.a + 2, i.b);
                    let f = self.frames.last().expect("a frame").f;
                    let window = self.win() + u32::from(self.cx.fun(f).body.max_regs);
                    if self.call_known(i, g, gf, recv, &[], window, false)? {
                        self.finish_known_call(i, g, recv, &args)?;
                        return Ok(());
                    }
                }
            }
        }
        let known = self.callee(&site.targets);
        let found = if self.dead {
            None
        } else if (known.is_none() || !tried || self.asks_first(i, site))
            && site.a == T_OBJ
            && self.cx.opt.alloc
        {
            self.get_prop(recv, site, i.c)
        } else {
            None
        };
        if let Some(v) = found
            && !self.dead
            && let Some((callee, expect)) = self.callee(&site.targets)
            && !self.asks_first(i, site)
        {
            let recv = self.reg(i.a + 1);
            let args = self.args(i.a + 2, i.b);
            let skip = matches!(
                &callee,
                Callee::Native(k) if !matches!(*k, Intrinsic::Call | Intrinsic::Apply)
                    && !self.will_intrinsic(*k, recv, &args)
            );
            if !skip
                && self.check_callee(v, &callee, expect)
                && !self.dead
                && self.enter(i, &callee, v, recv, &args)?
            {
                return Ok(());
            }
        }
        self.call_found(i, site, found)
    }
    /// Finishes a direct call after `call_known` may have inlined it.
    fn finish_known_call(&mut self, i: &Ins, g: usize, recv: V, args: &[V]) -> Res<()> {
        if self.dead {
            return Ok(());
        }
        let fv = self.reg(i.a);
        let known = self.st.ckpt.and_then(|_| {
            let gf_sites = &self.cx.fun(g).profile.sites;
            let mut found = None;
            for (&pc, s) in gf_sites {
                let op = self
                    .cx
                    .fun(g)
                    .body
                    .code
                    .get(pc as usize)
                    .map(|&w| wind::compiler::bytecode::decode_op(w));
                if op != Some(Opcode::Return) {
                    continue;
                }
                if found.is_some() || s.a != T_OBJ {
                    return None;
                }
                found = self.callee(&s.targets);
                found.as_ref()?;
            }
            found
        });
        if let Some((callee @ Callee::Fn(_), expect)) = known
            && self.check_callee(fv, &callee, expect)
            && !self.dead
            && self.enter(i, &callee, fv, recv, args)?
        {
            return Ok(());
        }
        if !self.dead {
            self.set_reg(i.a + 1, recv);
            for (k, &v) in args.iter().enumerate() {
                self.set_reg(i.a + 2 + k, v);
            }
            self.any_call(i, None);
        }
        Ok(())
    }
    /// `f.call(this, ...)` with the `f` that visit 1 saw. True when that settled the call.
    fn call_receiver(
        &mut self,
        i: &Ins,
        site: &Site,
        recv: V,
        args: &[V],
        ic: Option<usize>,
    ) -> Res<bool> {
        if let Some((inner, expect)) = self.callee(&site.inner) {
            if !self.check_callee(recv, &inner, expect) {
                return Ok(false);
            }
            if self.dead {
                return Ok(true);
            }
            let this = args.first().copied().unwrap_or(self.undef);
            return self.enter(i, &inner, recv, this, args.get(1..).unwrap_or(&[]));
        }
        if self.call_receiver_one_of(i, site, recv, args, ic)? {
            return Ok(true);
        }
        if self.cx.opt.alloc
            && args.len() <= 3
            && let [Target::Native(n)] = site.inner[..]
            && (self.quiet(n).0 != engine::Quiet::No || engine::has_answer(self.cx.vm, n))
        {
            let this = args.first().copied().unwrap_or(self.undef);
            let rest = args.get(1..).unwrap_or(&[]);
            self.ask_first_with(i, site, n, recv, this, rest, true);
            return Ok(true);
        }
        Ok(false)
    }
    /// `f.call(this, ...)` where `f` is one of a few functions: compares the function it has now
    /// with each of them, and calls the one that it is without the engine. False when nothing was
    /// emitted.
    fn call_receiver_one_of(
        &mut self,
        i: &Ins,
        site: &Site,
        recv: V,
        args: &[V],
        ic: Option<usize>,
    ) -> Res<bool> {
        let known: Vec<usize> = site
            .inner
            .iter()
            .filter_map(|&t| self.cx.target_fn(t))
            .filter(|&g| self.cx.fun(g).index.is_some())
            .collect();
        // The list of targets ends at five, so there can be more.
        if !(2..=4).contains(&site.inner.len())
            || known.is_empty()
            || self.nest != 0
            || !self.cx.opt.direct
            || !self.cx.opt.facts
        {
            return Ok(false);
        }
        let this = args.first().copied().unwrap_or(self.undef);
        let rest = args.get(1..).unwrap_or(&[]);
        let mut code = None;
        if known.iter().any(|&g| self.cx.fun(g).profile.multi) {
            code = Some(self.closure_code(recv));
        }
        let mut ends = Vec::new();
        for g in known {
            let multi = self.cx.fun(g).profile.multi;
            self.is_fn(recv, g, if multi { code } else { None });
            let (yes, no) = (self.new_block(), self.new_block());
            let to = |to| Edge { to, moves: vec![] };
            self.blocks[self.cur].term = Term::If(to(yes), to(no));
            let before = self.st.clone();
            self.cur = yes;
            self.st.ty.insert(recv, T_OBJ);
            if multi {
                self.st.instances.insert(recv, g);
            }
            let called = self.enter(i, &Callee::Fn(g), recv, this, rest)?;
            if !called && !self.dead {
                self.call_receiver_fallback(i, ic);
            }
            if !self.dead {
                ends.push((self.st.clone(), self.cur, 0));
                self.blocks[self.cur].term = Term::Jump(Edge::default());
            }
            self.cur = no;
            self.st = before;
            self.dead = false;
        }
        self.call_receiver_fallback(i, ic);
        if self.improve {
            self.spoiled();
        }
        ends.push((self.st.clone(), self.cur, 0));
        self.blocks[self.cur].term = Term::Jump(Edge::default());
        let f = self.frames.last().expect("a frame");
        let mut live = f.code.live_at(i.next);
        if f.construct {
            live.add(0);
        }
        self.merge(ends, &live);
        Ok(true)
    }
    /// Calls `f.call(...)` through the engine when the few functions did not match.
    fn call_receiver_fallback(&mut self, i: &Ins, ic: Option<usize>) {
        if i.b > 0 {
            self.call_through(i);
        } else {
            self.any_call(i, ic);
        }
    }
    /// Materializes a virtual argument list before a path that cannot keep it lazy.
    fn real_list(&mut self, list: Option<V>) {
        if let Some(l) = list
            && matches!(
                self.vals[l as usize].def,
                Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualRegExp { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            )
        {
            self.make_real(l);
        }
    }
    /// `Array.prototype.push.apply(dst, src)` without the engine when both are dense arrays.
    fn push_apply(&mut self, i: &Ins, dst: V, src: V) {
        let lazy = |b: &Self, v: V| {
            matches!(
                b.vals[v as usize].def,
                Def::Keys(_)
                    | Def::ForIn { .. }
                    | Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualRegExp { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            )
        };
        let dst = if lazy(self, dst) {
            self.make_real(dst)
        } else {
            dst
        };
        let empty_lit =
            matches!(&self.vals[src as usize].def, Def::VirtualArray(e, _) if e.is_empty());
        let src = if empty_lit {
            src
        } else if lazy(self, src) {
            self.make_real(src)
        } else {
            src
        };
        let (a, e, tag, empty, out) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        self.i32c(-1);
        self.set(out);
        if empty_lit {
            self.push_empty_len(dst, a, e, tag, out);
        } else {
            self.i32c(0);
            self.set(empty);
            self.is_dense_array_for_push(src, a);
            self.if_(VOID);
            self.push_array_is_empty_body(a, e, tag, empty);
            self.end();
            self.get(empty);
            self.if_(VOID);
            self.push_empty_len(dst, a, e, tag, out);
            self.else_();
            self.tagged(dst);
            self.tagged(src);
            self.call("h_array_push_all");
            self.set(out);
            self.end();
        }
        self.get(out);
        self.i32c(0);
        self.e(&[0x48]);
        self.guard("builtin needs the interpreter");
        self.effect();
        self.st.moved();
        self.st.arrays.remove(&dst);
        self.get(out);
        let v = self.take(Rep::Int, T_INT);
        self.set_reg(i.a, v);
    }
    /// Pushes whether `x` is an extensible dense Array with no exotic behavior; its cell in `a`.
    fn is_dense_array_for_push(&mut self, x: V, a: u32) {
        self.is_object(x);
        self.if_(I32);
        self.abs32(self.cx.abs.cells_ptr);
        self.tagged(x);
        self.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
        self.tee(a);
        self.load32(0);
        self.i32c(ShapeId::DENSE_ARRAY.0 as i32);
        self.e(&[0x46]);
        self.get(a);
        self.load8(26);
        self.i32c(ObjectKind::Array.as_u8() as i32);
        self.e(&[0x46, 0x71]);
        self.get(a);
        self.load32(24);
        self.i32c((EXTENSIBLE | IS_PROTO | 0b110) as i32);
        self.e(&[0x71]);
        self.i32c(EXTENSIBLE as i32);
        self.e(&[0x46, 0x71]);
        self.get(a);
        self.load32(24);
        self.i32c(i32::from(wind::heap::FLAG_EXOTIC));
        self.e(&[0x71, 0x45, 0x71]);
        self.else_();
        self.i32c(0);
        self.end();
    }
    /// In `if_`, sets `empty` when the dense array at cell `a` has no elements.
    fn push_array_is_empty_body(&mut self, a: u32, e: u32, tag: u32, empty: u32) {
        let (abs, el) = (self.cx.abs, self.cx.el);
        self.get(a);
        self.load32(8);
        self.tee(e);
        self.i32c(abs.elements_stride as i32);
        self.e(&[0x6C]);
        self.abs32(abs.elements_slots);
        self.e(&[0x6A]);
        self.tee(a);
        self.load8(el.tag);
        self.get(e);
        self.e(&[0x45, 0x45, 0x6C]);
        self.tee(tag);
        self.i32c(el.values as i32);
        self.e(&[0x4D]);
        self.if_(VOID);
        self.get(a);
        self.load32(el.len);
        self.get(tag);
        self.e(&[0x45, 0x45, 0x6C]);
        self.e(&[0x45]);
        self.if_(VOID);
        self.i32c(1);
        self.set(empty);
        self.end();
        self.end();
    }
    /// In `if_`, sets `out` to the dense array `dst`'s length; leaves `out` unchanged otherwise.
    fn push_empty_len(&mut self, dst: V, a: u32, e: u32, tag: u32, out: u32) {
        let (abs, el) = (self.cx.abs, self.cx.el);
        self.is_dense_array_for_push(dst, a);
        self.if_(VOID);
        self.get(a);
        self.load32(8);
        self.tee(e);
        self.i32c(abs.elements_stride as i32);
        self.e(&[0x6C]);
        self.abs32(abs.elements_slots);
        self.e(&[0x6A]);
        self.tee(a);
        self.load8(el.tag);
        self.get(e);
        self.e(&[0x45, 0x45, 0x6C]);
        self.tee(tag);
        self.get(tag);
        self.i32c(el.inline_i32 as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(a);
        self.load8(el.inline_i32_len);
        self.set(out);
        self.else_();
        self.get(tag);
        self.i32c(el.inline_val as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.i32c(1);
        self.set(out);
        self.else_();
        self.get(tag);
        self.i32c(el.values as i32);
        self.e(&[0x4D]);
        self.if_(VOID);
        self.get(a);
        self.load32(el.len);
        self.get(tag);
        self.e(&[0x45, 0x45, 0x6C]);
        self.set(out);
        self.end();
        self.end();
        self.end();
        self.end();
    }
    /// Allocates the locals and pushes whether `list` is a dense array with `n` arguments.
    fn unpack_dense_apply(&mut self, list: V, n: usize) -> DenseApply {
        let el = self.cx.el;
        let a = self.local(I32);
        let e = self.local(I32);
        let tag = self.local(I32);
        let len = self.local(I32);
        let ptr = self.local(I32);
        let mut loaded = Vec::with_capacity(n);
        for _ in 0..n {
            let l = self.local(I64);
            self.i64c(Value::UNDEFINED.to_bits());
            self.set(l);
            loaded.push(l);
        }
        // A dense array with room for the parameters is read here, else the engine does it.
        self.is_object(list);
        self.if_(I32);
        self.abs32(self.cx.abs.cells_ptr);
        self.tagged(list);
        self.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
        self.tee(a);
        self.load32(0);
        self.i32c(ShapeId::DENSE_ARRAY.0 as i32);
        self.e(&[0x46]);
        self.get(a);
        self.load8(26);
        self.i32c(ObjectKind::Array.as_u8() as i32);
        self.e(&[0x46, 0x71]);
        self.get(a);
        self.load32(24);
        self.i32c(i32::from(wind::heap::FLAG_EXOTIC));
        self.e(&[0x71, 0x45, 0x71]);
        self.if_(I32);
        self.get(a);
        self.load32(8);
        self.tee(e);
        self.if_(I32);
        self.abs32(self.cx.abs.elements_slots);
        self.get(e);
        self.i32c(self.cx.abs.elements_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(e);
        self.load32(el.ptr);
        self.set(ptr);
        self.get(e);
        self.load8(el.tag);
        // Hole-free numeric arrays may have more elements than the parameters.
        self.tee(tag);
        self.i32c(el.i32s as i32);
        self.e(&[0x46]);
        self.get(tag);
        self.i32c(el.f64s as i32);
        self.e(&[0x46, 0x72]);
        self.get(e);
        self.load32(el.len);
        self.tee(len);
        self.i32c(n as i32);
        self.e(&[0x4F, 0x71]);
        // Boxed values need at least the parameters and no holes among them.
        self.get(tag);
        self.i32c(el.values as i32);
        self.e(&[0x46]);
        self.get(len);
        self.i32c(n as i32);
        self.e(&[0x4F, 0x71]);
        self.if_(I32);
        if n == 0 {
            self.i32c(1);
        }
        for k in 0..n {
            self.get(ptr);
            self.load64(8 * k as u32);
            self.i64c(Value::EMPTY.to_bits());
            self.e(&[0x51, 0x45]);
            if k > 0 {
                self.e(&[0x71]);
            }
        }
        self.else_();
        self.i32c(0);
        self.end();
        self.e(&[0x72]);
        self.else_();
        self.i32c(0);
        self.end();
        self.else_();
        self.i32c(0);
        self.end();
        self.else_();
        self.i32c(0);
        self.end();
        DenseApply {
            tag,
            ptr,
            len,
            loaded,
        }
    }
    /// Reads the locals of `unpack_dense_apply` in the branch where its condition held.
    fn load_dense_apply(&mut self, d: &DenseApply) {
        let el = self.cx.el;
        self.get(d.tag);
        self.i32c(el.i32s as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        for (k, &l) in d.loaded.iter().enumerate() {
            self.get(d.ptr);
            self.load32(4 * k as u32);
            self.e(&[0xAD]);
            self.i64c(TAG_INT32);
            self.e(&[0x84]);
            self.set(l);
        }
        self.else_();
        self.get(d.tag);
        self.i32c(el.f64s as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        for (k, &l) in d.loaded.iter().enumerate() {
            self.get(d.ptr);
            self.mem(0x2B, 3, 8 * k as u32);
            let f = self.take(Rep::F64, T_NUM);
            self.tagged(f);
            self.set(l);
        }
        self.else_();
        for (k, &l) in d.loaded.iter().enumerate() {
            self.get(d.ptr);
            self.load64(8 * k as u32);
            self.set(l);
        }
        self.end();
        self.end();
    }
    /// `f.apply(thisArg, args)` where the callee is known. True when that settled the call.
    fn apply_receiver(
        &mut self,
        i: &Ins,
        site: &Site,
        recv: V,
        args: &[V],
        ic: Option<usize>,
    ) -> Res<bool> {
        let list = args.get(1).copied();
        if self.cx.opt.alloc
            && args.len() == 2
            && self.nest == 0
            && let Some((callee @ Callee::Native(Intrinsic::Push), expect)) =
                self.callee(&site.inner)
        {
            if self.check_callee(recv, &callee, expect) && !self.dead {
                self.push_apply(i, args[0], args[1]);
                return Ok(true);
            }
            if self.dead {
                return Ok(true);
            }
            self.real_list(list);
            return Ok(false);
        }
        if self.cx.opt.alloc
            && self.nest == 0
            && let Some((Callee::Native(k), expect)) = self.callee(&site.inner)
        {
            if !matches!(
                k,
                Intrinsic::Call
                    | Intrinsic::Apply
                    | Intrinsic::Each(_)
                    | Intrinsic::StrReplace
                    | Intrinsic::FromCharCode
            ) {
                let this_arg = args.first().copied().unwrap_or(self.undef);
                let virtual_elems = list.and_then(|l| match &self.vals[l as usize].def {
                    Def::VirtualArray(elems, _) => Some(elems.clone()),
                    _ => None,
                });
                let elems = match virtual_elems {
                    Some(elems) => {
                        let holes = elems.iter().any(|&ev| {
                            matches!(
                                self.vals[ev as usize].def,
                                Def::Const(b) if b == Value::EMPTY.to_bits()
                            )
                        });
                        (!holes).then_some(elems)
                    }
                    None => match list {
                        None => Some(Vec::new().into_boxed_slice()),
                        Some(l) => {
                            let t = self.ty(l);
                            (t != 0 && t & !(T_NULL | T_UNDEF) == 0)
                                .then(|| Vec::new().into_boxed_slice())
                        }
                    },
                };
                if let Some(elems) = elems
                    && self.will_intrinsic(k, this_arg, &elems)
                    && self.check_callee(recv, &Callee::Native(k), expect)
                {
                    if self.dead {
                        return Ok(true);
                    }
                    if self.enter(i, &Callee::Native(k), recv, this_arg, &elems)? {
                        return Ok(true);
                    }
                }
            }
            if self.dead {
                return Ok(true);
            }
            self.real_list(list);
            return Ok(false);
        }
        if self.apply_receiver_one_of(i, site, recv, args, ic)? {
            return Ok(true);
        }
        let Some((callee @ Callee::Fn(g), expect)) = self.callee(&site.inner) else {
            self.real_list(list);
            return Ok(false);
        };
        if self.nest != 0 {
            self.real_list(list);
            return Ok(false);
        }
        let m = self.cx.meta_of(g);
        let (strict, arrow) = (self.cx.meta.fns[m].strict, self.cx.meta.fns[m].arrow);
        let (params, counts, collects, kept) = {
            let fun = self.cx.fun(g);
            let code = fun.code.as_ref();
            (
                usize::from(fun.body.param_count),
                code.is_some_and(|code| code.counts),
                code.is_some_and(|code| code.collects),
                code.map_or(0, |code| code.kept),
            )
        };
        let plain = !collects && kept == 0;
        let this_arg = args.first().copied().unwrap_or(self.undef);
        let t = self.ty(this_arg);
        if !strict && !arrow && t & (T_OBJ | T_UNDEF | T_NULL) == 0 {
            self.real_list(list);
            return Ok(false);
        }
        let virtual_elems = list.and_then(|l| match &self.vals[l as usize].def {
            Def::VirtualArray(elems, _) => Some(elems.clone()),
            _ => None,
        });
        if let Some(elems) = virtual_elems {
            let l = list.expect("an argument list");
            let holes = elems.iter().any(|&ev| {
                matches!(
                    self.vals[ev as usize].def,
                    Def::Const(b) if b == Value::EMPTY.to_bits()
                )
            });
            if params <= 8
                && !holes
                && self.check_callee(recv, &callee, expect)
                && !self.dead
                && self.enter(i, &callee, recv, this_arg, &elems)?
            {
                return Ok(true);
            }
            if self.dead {
                return Ok(true);
            }
            self.make_real(l);
            return Ok(false);
        }
        let nullish = match list {
            None => true,
            Some(l) => {
                let t = self.ty(l);
                t != 0 && t & !(T_NULL | T_UNDEF) == 0
            }
        };
        if !nullish {
            let l = list.expect("an argument list");
            let lazy = matches!(
                &self.vals[l as usize].def,
                Def::Keys(_)
                    | Def::ForIn { .. }
                    | Def::TypeOf(_)
                    | Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualRegExp { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            );
            if params > 8 || !plain || lazy || self.ty(l) & T_OBJ == 0 {
                return Ok(false);
            }
        }
        if !self.check_callee(recv, &callee, expect) {
            return Ok(false);
        }
        if self.dead {
            return Ok(true);
        }
        if nullish {
            return self.enter(i, &callee, recv, this_arg, &[]);
        }
        let list = list.expect("an argument list");
        let before = self.st.clone();
        let dense = self.unpack_dense_apply(list, params);
        let (yes, no) = (self.new_block(), self.new_block());
        let edge = |to| Edge { to, moves: vec![] };
        self.blocks[self.cur].term = Term::If(edge(yes), edge(no));
        self.cur = yes;
        self.load_dense_apply(&dense);
        let mut arg_vals = Vec::with_capacity(params);
        for &l in &dense.loaded {
            self.get(l);
            arg_vals.push(self.take(Rep::Tagged, T_ANY & !T_EMPTY));
        }
        let given = if counts {
            self.get(dense.len);
            Some(self.take(Rep::Int, T_INT))
        } else {
            None
        };
        let called = self.enter_given(i, &callee, recv, this_arg, &arg_vals, given)?;
        if !called && !self.dead {
            self.apply_call_fallback(i, args.len(), ic);
        }
        let mut ends = Vec::new();
        if !self.dead {
            ends.push((self.st.clone(), self.cur, 0));
            self.blocks[self.cur].term = Term::Jump(Edge::default());
        }
        self.cur = no;
        self.dead = false;
        self.st = before;
        self.apply_call_fallback(i, args.len(), ic);
        if !self.dead {
            ends.push((self.st.clone(), self.cur, 0));
            self.blocks[self.cur].term = Term::Jump(Edge::default());
        }
        let f = self.frames.last().expect("a frame");
        let mut live = f.code.live_at(i.next);
        if f.construct {
            live.add(0);
        }
        self.merge(ends, &live);
        Ok(true)
    }
    /// `f.apply(thisArg, list)` where `f` is one of a few functions: compares `f` with each of
    /// them, and calls the one that it is without the engine. False when nothing was emitted.
    fn apply_receiver_one_of(
        &mut self,
        i: &Ins,
        site: &Site,
        recv: V,
        args: &[V],
        ic: Option<usize>,
    ) -> Res<bool> {
        if !(2..=4).contains(&site.inner.len())
            || self.nest != 0
            || !self.cx.opt.direct
            || !self.cx.opt.facts
        {
            return Ok(false);
        }
        let known: Vec<usize> = site
            .inner
            .iter()
            .filter_map(|&t| self.cx.target_fn(t))
            .filter(|&g| self.cx.fun(g).index.is_some())
            .collect();
        if known.is_empty() {
            return Ok(false);
        }
        let list = args.get(1).copied();
        let nullish = match list {
            None => true,
            Some(l) => {
                let t = self.ty(l);
                t != 0 && t & !(T_NULL | T_UNDEF) == 0
            }
        };
        let this_arg = args.first().copied().unwrap_or(self.undef);
        let virtual_elems = list.and_then(|l| match &self.vals[l as usize].def {
            Def::VirtualArray(e, _) => Some(e.clone()),
            _ => None,
        });
        let elems = if let Some(e) = virtual_elems {
            let holes = e.iter().any(|&ev| {
                matches!(
                    self.vals[ev as usize].def,
                    Def::Const(b) if b == Value::EMPTY.to_bits()
                )
            });
            if holes {
                return Ok(false);
            }
            e
        } else if nullish {
            Vec::new().into_boxed_slice()
        } else {
            let l = list.expect("a real argument list");
            return self.apply_dense_one_of(i, recv, l, this_arg, args.len(), ic, &known);
        };
        let t = self.ty(this_arg);
        let mut usable = Vec::with_capacity(known.len());
        for g in known {
            if self.apply_target_ok(g, t, elems.len(), nullish) {
                usable.push(g);
            }
        }
        if usable.is_empty() {
            return Ok(false);
        }
        let mut code = None;
        if usable.iter().any(|&g| self.cx.fun(g).profile.multi) {
            code = Some(self.closure_code(recv));
        }
        let mut ends = Vec::new();
        for g in usable {
            let multi = self.cx.fun(g).profile.multi;
            self.is_fn(recv, g, if multi { code } else { None });
            let (yes, no) = (self.new_block(), self.new_block());
            let to = |to| Edge { to, moves: vec![] };
            self.blocks[self.cur].term = Term::If(to(yes), to(no));
            let before = self.st.clone();
            self.cur = yes;
            self.st.ty.insert(recv, T_OBJ);
            if multi {
                self.st.instances.insert(recv, g);
            }
            let called = self.enter(i, &Callee::Fn(g), recv, this_arg, &elems)?;
            if !called && !self.dead {
                self.apply_call_fallback(i, args.len(), ic);
            }
            if !self.dead {
                ends.push((self.st.clone(), self.cur, 0));
                self.blocks[self.cur].term = Term::Jump(Edge::default());
            }
            self.cur = no;
            self.st = before;
            self.dead = false;
        }
        self.apply_call_fallback(i, args.len(), ic);
        if self.improve {
            self.spoiled();
        }
        ends.push((self.st.clone(), self.cur, 0));
        self.blocks[self.cur].term = Term::Jump(Edge::default());
        let f = self.frames.last().expect("a frame");
        let mut live = f.code.live_at(i.next);
        if f.construct {
            live.add(0);
        }
        self.merge(ends, &live);
        Ok(true)
    }
    /// Whether `f.apply` can call `g` with `argc` values, an empty list when `nullish`.
    fn apply_target_ok(&mut self, g: usize, this_ty: u16, argc: usize, nullish: bool) -> bool {
        let m = self.cx.meta_of(g);
        let (strict, arrow) = (self.cx.meta.fns[m].strict, self.cx.meta.fns[m].arrow);
        if !strict && !arrow && this_ty & (T_OBJ | T_UNDEF | T_NULL) == 0 {
            return false;
        }
        if !self.takes(g, argc) {
            return false;
        }
        if nullish {
            return true;
        }
        usize::from(self.cx.fun(g).body.param_count) <= 8
    }
    /// Whether `f.apply` can call `g` with a real dense array's elements, without the engine.
    fn apply_dense_target_ok(&mut self, g: usize, this_ty: u16) -> bool {
        let m = self.cx.meta_of(g);
        let (strict, arrow) = (self.cx.meta.fns[m].strict, self.cx.meta.fns[m].arrow);
        if !strict && !arrow && this_ty & (T_OBJ | T_UNDEF | T_NULL) == 0 {
            return false;
        }
        let (params, collects, kept) = {
            let fun = self.cx.fun(g);
            let code = fun.code.as_ref();
            (
                usize::from(fun.body.param_count),
                code.is_some_and(|code| code.collects),
                code.map_or(0, |code| code.kept),
            )
        };
        params <= 8 && !collects && kept == 0
    }
    /// `f.apply(thisArg, list)` with a few functions and a real array's elements. False when
    /// nothing can be inlined.
    #[allow(clippy::too_many_arguments)]
    fn apply_dense_one_of(
        &mut self,
        i: &Ins,
        recv: V,
        list: V,
        this_arg: V,
        args_len: usize,
        ic: Option<usize>,
        known: &[usize],
    ) -> Res<bool> {
        let lazy = matches!(
            &self.vals[list as usize].def,
            Def::Keys(_)
                | Def::ForIn { .. }
                | Def::TypeOf(_)
                | Def::VirtualArray(..)
                | Def::VirtualSplit { .. }
                | Def::VirtualObj { .. }
                | Def::VirtualRegExp { .. }
                | Def::VirtualClosure { .. }
                | Def::VirtualBoundFn { .. }
        );
        if lazy || self.ty(list) & T_OBJ == 0 {
            return Ok(false);
        }
        let t = self.ty(this_arg);
        let mut usable = Vec::with_capacity(known.len());
        for &g in known {
            if self.apply_dense_target_ok(g, t) {
                usable.push(g);
            }
        }
        if usable.is_empty() {
            return Ok(false);
        }
        let mut max_params = 0;
        for &g in &usable {
            let fun = self.cx.fun(g);
            max_params = max_params.max(usize::from(fun.body.param_count));
        }
        let before = self.st.clone();
        let dense = self.unpack_dense_apply(list, max_params);
        let (hit, miss) = (self.new_block(), self.new_block());
        let edge = |to| Edge { to, moves: vec![] };
        self.blocks[self.cur].term = Term::If(edge(hit), edge(miss));
        self.cur = hit;
        self.load_dense_apply(&dense);
        let mut code = None;
        if usable.iter().any(|&g| self.cx.fun(g).profile.multi) {
            code = Some(self.closure_code(recv));
        }
        let mut ends = Vec::new();
        for g in usable {
            let multi = self.cx.fun(g).profile.multi;
            self.is_fn(recv, g, if multi { code } else { None });
            let (yes, no) = (self.new_block(), self.new_block());
            let to = |to| Edge { to, moves: vec![] };
            self.blocks[self.cur].term = Term::If(to(yes), to(no));
            let branch = self.st.clone();
            self.cur = yes;
            self.st.ty.insert(recv, T_OBJ);
            if multi {
                self.st.instances.insert(recv, g);
            }
            let params = {
                let fun = self.cx.fun(g);
                usize::from(fun.body.param_count)
            };
            let mut arg_vals = Vec::with_capacity(params);
            for &l in &dense.loaded[..params] {
                self.get(l);
                arg_vals.push(self.take(Rep::Tagged, T_ANY & !T_EMPTY));
            }
            let counts = self.cx.fun(g).code.as_ref().is_some_and(|c| c.counts);
            let given = if counts {
                self.get(dense.len);
                Some(self.take(Rep::Int, T_INT))
            } else {
                None
            };
            let called = self.enter_given(i, &Callee::Fn(g), recv, this_arg, &arg_vals, given)?;
            if !called && !self.dead {
                self.apply_call_fallback(i, args_len, ic);
            }
            if !self.dead {
                ends.push((self.st.clone(), self.cur, 0));
                self.blocks[self.cur].term = Term::Jump(Edge::default());
            }
            self.cur = no;
            self.st = branch;
            self.dead = false;
        }
        self.apply_call_fallback(i, args_len, ic);
        if self.improve {
            self.spoiled();
        }
        if !self.dead {
            ends.push((self.st.clone(), self.cur, 0));
            self.blocks[self.cur].term = Term::Jump(Edge::default());
        }
        self.cur = miss;
        self.st = before;
        self.dead = false;
        self.apply_call_fallback(i, args_len, ic);
        if self.improve {
            self.spoiled();
        }
        if !self.dead {
            ends.push((self.st.clone(), self.cur, 0));
            self.blocks[self.cur].term = Term::Jump(Edge::default());
        }
        let f = self.frames.last().expect("a frame");
        let mut live = f.code.live_at(i.next);
        if f.construct {
            live.add(0);
        }
        self.merge(ends, &live);
        Ok(true)
    }
    /// Calls `f.apply(thisArg, list)` through the engine, with `h_apply_args` when possible.
    fn apply_call_fallback(&mut self, i: &Ins, args_len: usize, ic: Option<usize>) {
        if self.apply_fast_helper(i, args_len) {
            return;
        }
        let list = if args_len >= 2 {
            Some(self.reg(i.a + 3))
        } else {
            None
        };
        self.real_list(list);
        self.any_call(i, ic);
    }
    /// Calls `h_apply_args` for a direct `f.apply(thisArg, list)`, after its callee was checked.
    fn apply_fast_helper(&mut self, i: &Ins, args_len: usize) -> bool {
        let direct = matches!(i.op, Opcode::Call | Opcode::CallMethodIc);
        if !direct || args_len > 2 || i.b != args_len || self.nest != 0 || !i.has_receiver() {
            return false;
        }
        self.other_code_in_loop();
        let mut mapping = Vec::new();
        let v = self.reg(i.a + 1);
        let callee = self.real_with(v, &mut mapping);
        let this_arg = if args_len >= 1 {
            let v = self.reg(i.a + 2);
            self.real_with(v, &mut mapping)
        } else {
            self.undef
        };
        let arg_list = if args_len >= 2 {
            let v = self.reg(i.a + 3);
            self.real_with(v, &mut mapping)
        } else {
            self.undef
        };
        self.flush(i);
        self.push_frames(i.next);
        self.tagged(callee);
        self.tagged(this_arg);
        self.tagged(arg_list);
        self.call("h_apply_args");
        self.after_call(i.a);
        true
    }
    /// `f.call(this, ...)`, where any function can be `f`.
    pub(super) fn call_through(&mut self, i: &Ins) {
        self.other_code_in_loop();
        let (win, a) = (self.win(), i.a);
        for r in a + 1..=a + 1 + i.b {
            let v = self.reg(r);
            self.spill(win + r as u32, v);
        }
        self.flush(i);
        self.push_frames(i.next);
        self.get(L_BASE);
        self.i32c((win + a as u32 + 1) as i32);
        self.e(&[0x6A]);
        self.i32c(i.b as i32 - 1);
        if self.guessed && self.cx.opt.direct && self.cx.opt.facts {
            self.call_any();
        } else {
            self.call("h_call");
        }
        self.after_call(a);
    }
    /// `f.apply(x, arguments)`. When it always was the same `f`, this calls it, and else the engine
    /// passes the arguments on.
    pub(super) fn apply_op(&mut self, i: &Ins, site: &Site) -> Res<()> {
        let frame = self.frames.last().expect("a frame");
        let Some(given) = frame.given else {
            return Err("nobody counted the arguments".into());
        };
        if site.r & R_GENERAL != 0 {
            self.bail("instruction left to the interpreter");
            return Ok(());
        }
        let (apply, f, this) = (self.reg(i.a), self.reg(i.a + 1), self.reg(i.a + 2));
        let known = self
            .cx
            .apply
            .filter(|&n| site.targets == [Target::Native(n)]);
        if let Some(n) = known {
            match self.callee(&site.inner) {
                None => {
                    if self.apply_one_of(i, n, site, given, apply, f, this)? {
                        return Ok(());
                    }
                }
                Some((Callee::Fn(g), expect)) => {
                    if let Some(args) = self.passed_on(i, given, g) {
                        self.check_callee(
                            apply,
                            &Callee::Native(Intrinsic::Apply),
                            Expect::Native(n),
                        );
                        if self.dead || !self.check_callee(f, &Callee::Fn(g), expect) || self.dead {
                            return Ok(());
                        }
                        if self.enter(i, &Callee::Fn(g), f, this, &args)? {
                            return Ok(());
                        }
                    } else if self.cint(given).is_none()
                        && self.apply_counts(i, n, &Callee::Fn(g), expect, given, apply, f, this)?
                    {
                        return Ok(());
                    }
                }
                Some((Callee::Native(k), expect))
                    if !matches!(
                        k,
                        Intrinsic::Call
                            | Intrinsic::Apply
                            | Intrinsic::Each(_)
                            | Intrinsic::StrReplace
                            | Intrinsic::FromCharCode
                    ) =>
                {
                    let args = self
                        .cint(given)
                        .filter(|&n| n >= 0)
                        .map(|c| self.args(1, c as usize));
                    if let Some(args) = args
                        && self.will_intrinsic(k, this, &args)
                    {
                        self.check_callee(
                            apply,
                            &Callee::Native(Intrinsic::Apply),
                            Expect::Native(n),
                        );
                        if !self.dead
                            && self.check_callee(f, &Callee::Native(k), expect)
                            && !self.dead
                            && self.enter(i, &Callee::Native(k), f, this, &args)?
                        {
                            return Ok(());
                        }
                        if self.dead {
                            return Ok(());
                        }
                    }
                }
                Some((Callee::Native(_), _)) => {}
            }
        }
        self.apply_fallback(i);
        Ok(())
    }
    /// `f.apply(this, arguments)` through the engine.
    fn apply_fallback(&mut self, i: &Ins) {
        self.other_code_in_loop();
        let win = self.win();
        for r in (1..=i.kept).chain(i.a..i.a + 3) {
            if !self.frames.last().is_some_and(|f| f.code.captured.has(r)) {
                let v = self.reg(r);
                self.spill(win + r as u32, v);
            }
        }
        self.flush(i);
        self.push_frames(i.next);
        self.get(L_BASE);
        self.i32c((win + i.a as u32) as i32);
        self.e(&[0x6A]);
        self.call("h_apply");
        let out = self.local(I64);
        self.tee(out);
        self.i64c(Value::EMPTY.to_bits());
        self.e(&[0x51]);
        self.guard("another apply");
        self.get(out);
        self.after_call(i.a);
    }
    /// `f.apply(this, arguments)` where `f` is one of a few functions: compares `f` with each of
    /// them, and calls the one that it is without the engine. True when that settled the call.
    #[allow(clippy::too_many_arguments)]
    fn apply_one_of(
        &mut self,
        i: &Ins,
        apply_n: u32,
        site: &Site,
        given: V,
        apply: V,
        f: V,
        this: V,
    ) -> Res<bool> {
        if !(2..=4).contains(&site.inner.len())
            || self.nest != 0
            || !self.cx.opt.direct
            || !self.cx.opt.facts
        {
            return Ok(false);
        }
        let this_ty = self.ty(this);
        let mut usable = Vec::new();
        for t in &site.inner {
            let Some(g) = self.cx.target_fn(*t) else {
                continue;
            };
            let compiled = self.cx.fun(g).index.is_some();
            if !compiled || !self.apply_op_target_ok(g, given, this_ty) {
                continue;
            }
            usable.push(g);
        }
        if usable.is_empty() {
            return Ok(false);
        }
        let apply_ok = self.check_callee(
            apply,
            &Callee::Native(Intrinsic::Apply),
            Expect::Native(apply_n),
        );
        if !apply_ok {
            return Ok(false);
        }
        if self.dead {
            return Ok(true);
        }
        let mut code = None;
        if usable.iter().any(|&g| self.cx.fun(g).profile.multi) {
            code = Some(self.closure_code(f));
        }
        let mut ends = Vec::new();
        for g in usable {
            let multi = self.cx.fun(g).profile.multi;
            self.is_fn(f, g, if multi { code } else { None });
            let (yes, no) = (self.new_block(), self.new_block());
            let to = |to| Edge { to, moves: vec![] };
            self.blocks[self.cur].term = Term::If(to(yes), to(no));
            let before = self.st.clone();
            self.cur = yes;
            self.st.ty.insert(f, T_OBJ);
            if multi {
                self.st.instances.insert(f, g);
            }
            let called = if let Some(args) = self.passed_on(i, given, g) {
                self.enter(i, &Callee::Fn(g), f, this, &args)?
            } else {
                false
            };
            if !called && !self.dead {
                self.apply_fallback(i);
            }
            if !self.dead {
                ends.push((self.st.clone(), self.cur, 0));
                self.blocks[self.cur].term = Term::Jump(Edge::default());
            }
            self.cur = no;
            self.st = before;
            self.dead = false;
        }
        self.apply_fallback(i);
        if self.improve {
            self.spoiled();
        }
        ends.push((self.st.clone(), self.cur, 0));
        self.blocks[self.cur].term = Term::Jump(Edge::default());
        let f = self.frames.last().expect("a frame");
        let mut live = f.code.live_at(i.next);
        if f.construct {
            live.add(0);
        }
        self.merge(ends, &live);
        Ok(true)
    }
    /// Whether `f.apply` can call `g` with this frame's arguments, without the engine.
    fn apply_op_target_ok(&mut self, g: usize, given: V, this_ty: u16) -> bool {
        let m = self.cx.meta_of(g);
        let (strict, arrow) = (self.cx.meta.fns[m].strict, self.cx.meta.fns[m].arrow);
        if !strict && !arrow && this_ty & (T_OBJ | T_UNDEF | T_NULL) == 0 {
            return false;
        }
        let code = self.cx.fun(g).code.clone();
        let Some(code) = code else {
            return false;
        };
        match self.cint(given) {
            Some(n) => usize::try_from(n).is_ok_and(|n| self.takes(g, n)),
            None => !code.counts,
        }
    }
    /// `f.apply(this, arguments)` with a compiled `f` that asks how many arguments it got, and
    /// this frame's count only shows when it runs. True when it called `f`.
    #[allow(clippy::too_many_arguments)]
    fn apply_counts(
        &mut self,
        i: &Ins,
        apply_native: u32,
        callee: &Callee,
        expect: Expect,
        given: V,
        apply: V,
        f: V,
        this: V,
    ) -> Res<bool> {
        let g = match callee {
            Callee::Fn(g) => *g,
            Callee::Native(_) => return Ok(false),
        };
        self.other_code_in_loop();
        let Some(code) = self.cx.fun(g).code.clone() else {
            return Ok(false);
        };
        let Some(index) = self.cx.fun(g).index.filter(|_| self.cx.opt.direct) else {
            return Ok(false);
        };
        if !code.counts {
            return Ok(false);
        }
        let (params, most, multi) = {
            let fun = self.cx.fun(g);
            (
                usize::from(fun.body.param_count),
                code.most(&fun.body),
                fun.profile.multi,
            )
        };
        let m = self.cx.meta_of(g);
        let env = self.cx.meta.fns[m].env;
        let apply_ok = self.check_callee(
            apply,
            &Callee::Native(Intrinsic::Apply),
            Expect::Native(apply_native),
        );
        if self.dead {
            return Ok(true);
        }
        if !apply_ok || !self.check_callee(f, callee, expect) || self.dead {
            return Ok(self.dead);
        }
        let Some(this) = self.call_this(g, this) else {
            return Ok(false);
        };
        if self.dead {
            return Ok(true);
        }
        if most != u16::MAX {
            self.push(given, Rep::Int);
            self.i32c(i32::from(most));
            self.e(&[0x4A]);
            self.guard("arguments passed on need the interpreter");
            if self.dead {
                return Ok(true);
            }
        }
        let cap = if most == u16::MAX {
            i.kept
        } else {
            i.kept.min(usize::from(most))
        };
        let win = self.win() + i.a as u32 + 1;
        if params > 0 {
            let _ = self.p();
        }
        self.flush(i);
        if code.kept > 0 || code.collects {
            for r in params..cap {
                let v = self.reg(1 + r);
                self.spill(win + 1 + r as u32, v);
            }
        }
        self.push_frames(i.next);
        self.get(L_BASE);
        self.i32c(win as i32);
        self.e(&[0x6A]);
        self.get(L_DEPTH);
        self.i32c(self.frames.len() as i32);
        self.e(&[0x6A]);
        if multi {
            self.push(f, Rep::Obj);
        } else {
            self.abs32(env + 4);
        }
        self.tagged(this);
        if params > 0 {
            for r in 0..params {
                if r >= i.kept {
                    self.i64c(Value::UNDEFINED.to_bits());
                    continue;
                }
                self.i32c(r as i32);
                self.push(given, Rep::Int);
                self.e(&[0x49]);
                self.if_(I64);
                let v = self.reg(1 + r);
                self.tagged(v);
                self.else_();
                self.i64c(Value::UNDEFINED.to_bits());
                self.end();
            }
        }
        self.push(given, Rep::Int);
        let name = {
            let p = &self.cx.fun(g).profile;
            format!("call {}[{}]", p.name, p.start)
        };
        self.other_code_in_loop();
        *self.made.entry(name).or_default() += 1;
        self.op1(0x10, HELPERS.len() as u32 + index as u32);
        self.after_call_at(i.a, self.win() + i.a as u32);
        Ok(true)
    }
    /// The arguments of this function, as far as `g` looks at them. `None` when `g` wants to know
    /// how many there are, and that only shows when this runs.
    fn passed_on(&mut self, i: &Ins, given: V, g: usize) -> Option<Vec<V>> {
        if let Some(n) = self.cint(given) {
            return self.takes(g, n as usize).then(|| self.args(1, n as usize));
        }
        let (wants, counts) = {
            let fun = self.cx.fun(g);
            let counts = fun.code.as_ref().is_none_or(|code| code.counts);
            (usize::from(fun.body.param_count), counts)
        };
        if counts {
            return None;
        }
        let f = self.frames.last().expect("a frame").f;
        let params = usize::from(self.cx.fun(f).body.param_count);
        let win = self.win();
        let read = |b: &mut Self, at: usize| {
            if at < params {
                return b.reg(1 + at);
            } else if at >= i.kept {
                return b.undef;
            }
            let p = b.p();
            b.i32c(at as i32);
            b.push(given, Rep::Int);
            b.e(&[0x49]);
            b.if_(I64);
            b.get(p);
            b.load64(8 * (win + 1 + at as u32));
            b.else_();
            b.i64c(Value::UNDEFINED.to_bits());
            b.end();
            b.take(Rep::Tagged, T_ANY & !T_EMPTY)
        };
        Some((0..wants).map(|at| read(self, at)).collect())
    }
    /// Calls through the engine: whatever register `a` holds, or the property `ic` of the receiver
    /// after it.
    pub(super) fn any_call(&mut self, i: &Ins, ic: Option<usize>) {
        self.other_code_in_loop();
        let name = ic.map(|ic| self.name_id(ic).unwrap_or((ic as u32 | (1 << 31)) as i32));
        let (win, a, argc) = (self.win(), i.a, i.b);
        if !i.has_receiver() {
            self.set_reg(a + 1, self.undef);
        }
        for r in a + usize::from(ic.is_some())..=a + 1 + argc {
            let v = self.reg(r);
            self.spill(win + r as u32, v);
        }
        self.flush(i);
        self.push_frames(i.next);
        self.get(L_BASE);
        self.i32c((win + a as u32) as i32);
        self.e(&[0x6A]);
        self.i32c(argc as i32);
        match ic {
            Some(_) => {
                self.i32c(name.expect("named method"));
                self.call("h_call_method");
            }
            None if self.calls_page_functions(i) => self.call_any(),
            None => self.call("h_call"),
        }
        self.after_call(a);
    }
    /// Whether a site called functions of the page, which `call_any` finds faster than the engine.
    fn calls_page_functions(&self, i: &Ins) -> bool {
        // The engine records what did not fit a guess, so it has to do that call itself.
        self.guessed
            && self.cx.opt.direct
            && self.cx.opt.facts
            && self.site(i.pc).targets.iter().any(|&t| match t {
                Target::Fn(_) => true,
                Target::Native(n) => self.cx.intrinsics.get(&n) == Some(&Intrinsic::Call),
                Target::Other => false,
            })
    }
    /// Calls the module's function of that name, with the first two arguments on the stack.
    fn call_any(&mut self) {
        self.get(L_DEPTH);
        self.i32c(self.frames.len() as i32);
        self.e(&[0x6A]);
        *self.made.entry("call_any".to_owned()).or_default() += 1;
        self.op1(0x10, self.cx.call_any);
    }
    /// Takes a call's result, or leaves when it threw.
    pub(super) fn after_call(&mut self, a: usize) {
        self.after_call_at(a, self.win() + a as u32);
    }
    /// Registers in memory from `above` up were the callee's.
    pub(super) fn after_call_at(&mut self, a: usize, above: u32) {
        let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        self.tagged(v);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        let stub = self.stub(Stub::Unwind);
        self.leave_if(stub);
        self.ran_code(Some(above));
        self.st.homes.remove(&(self.win() + a as u32));
        self.set_reg(a, v);
    }
    /// Takes a call's result and drops it, or leaves when it threw.
    pub(super) fn after_call_discard(&mut self, above: u32) {
        let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        self.tagged(v);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        let stub = self.stub(Stub::Unwind);
        self.leave_if(stub);
        self.ran_code(Some(above));
    }
    /// Calls a known function with these arguments. False when nothing was emitted.
    pub(super) fn enter(
        &mut self,
        i: &Ins,
        callee: &Callee,
        fv: V,
        this: V,
        args: &[V],
    ) -> Res<bool> {
        self.enter_given(i, callee, fv, this, args, None)
    }
    /// The same, with the argument count when the arguments are not one value each.
    fn enter_given(
        &mut self,
        i: &Ins,
        callee: &Callee,
        fv: V,
        this: V,
        args: &[V],
        argc: Option<V>,
    ) -> Res<bool> {
        match callee {
            Callee::Native(k) => Ok(self.intrinsic(i, *k, this, args)),
            Callee::Fn(g) if !self.takes(*g, args.len()) => Ok(false),
            Callee::Fn(g) => {
                let Some(this) = self.call_this(*g, this) else {
                    return Ok(false);
                };
                if self.dead {
                    return Ok(true);
                }
                let win = self.win() + i.a as u32 + 1;
                self.call_known_full(i, *g, fv, this, args, win, false, Some(i.a), None, argc)
            }
        }
    }
    /// The `this` a compiled function receives, as `enter` prepares it. `None` when types
    /// prove that the engine has to call it.
    pub(super) fn call_this(&mut self, g: usize, this: V) -> Option<V> {
        let m = self.cx.meta_of(g);
        let (strict, arrow) = (self.cx.meta.fns[m].strict, self.cx.meta.fns[m].arrow);
        let mut this = this;
        if !strict && !arrow && self.ty(this) != T_OBJ {
            if self.ty(this) & !(T_UNDEF | T_NULL) == 0 {
                self.abs32(self.cx.abs.global_object);
                this = self.take(Rep::Obj, T_OBJ);
            } else if self.ty(this) & (T_OBJ | T_UNDEF | T_NULL) == 0 {
                return None;
            } else if self.ty(this) & (T_UNDEF | T_NULL) == 0
                || (self.hint_obj.contains(&this) && self.nest == 0)
            {
                self.object(this);
            } else {
                self.is_object(this);
                self.if_(I32);
                self.tagged(this);
                self.e(&[0xA7]);
                self.else_();
                self.tagged(this);
                self.i64c(Value::NULL.to_bits());
                self.e(&[0x51]);
                self.tagged(this);
                self.i64c(Value::UNDEFINED.to_bits());
                self.e(&[0x51, 0x72, 0x45]);
                self.guard("sloppy this needs boxing");
                self.abs32(self.cx.abs.global_object);
                self.end();
                this = self.take(Rep::Obj, T_OBJ);
            }
        }
        Some(this)
    }
    /// Whether a function has registers for this many arguments.
    pub(super) fn takes(&self, g: usize, argc: usize) -> bool {
        let fun = self.cx.fun(g);
        fun.code
            .as_ref()
            .is_none_or(|code| argc <= usize::from(code.most(&fun.body)))
    }
    /// Whether this call site will inline one known function, keeping its arguments virtual.
    pub(super) fn will_inline(&self, i: &Ins, site: &Site) -> bool {
        if site.r & R_GENERAL != 0 {
            return false;
        }
        let [t] = site.targets[..] else {
            return false;
        };
        let Some(g) = self.cx.target_fn(t) else {
            return false;
        };
        if !self.takes(g, i.b) {
            return false;
        }
        let Some(code) = self.cx.fun(g).code.clone() else {
            return false;
        };
        self.inline_fits(i, g, &code)
    }
    /// Whether `call_known` inlines `g` with this code.
    pub(super) fn inline_fits(&self, i: &Ins, g: usize, code: &Code) -> bool {
        let covered = {
            let f = self.frames.last().expect("a frame");
            f.code.has_handlers
                && self
                    .cx
                    .fun(f.f)
                    .body
                    .handlers()
                    .iter()
                    .any(|h| (h.try_start..h.try_end).contains(&(i.pc as u32)))
        };
        let size = self.hot_size(g);
        self.cx.opt.inline
            && !covered
            && !code.has_handlers
            && self.frames.len() < 8
            && !self.frames.iter().any(|f| f.f == g)
            && size > 0
            && size <= self.cx.opt.inline_len
            && pays_inlined(&self.cx.fun(g).profile, self.times(i.pc), &self.cx.opt)
            && (size <= 24 || self.inlined + size <= self.cx.opt.inline_total)
    }
    /// How many of a function's instructions ran in visit 1.
    pub(super) fn hot_size(&self, g: usize) -> usize {
        let fun = self.cx.fun(g);
        fun.code.as_ref().map_or(usize::MAX, |c| {
            c.ins
                .keys()
                .filter(|pc| self.cx.opt.cold || fun.profile.sites.contains_key(&(**pc as u32)))
                .count()
        })
    }
    /// How often each function that a call has seen was called there, about.
    fn times(&self, pc: usize) -> f64 {
        let site = self.site(pc);
        let several = site.targets.len().max(site.inner.len()).max(1);
        f64::from(site.n) / several as f64
    }
    /// Inlines `g`, or calls its compiled code, with its registers from `win`. `fv` is the closure.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn call_known(
        &mut self,
        i: &Ins,
        g: usize,
        fv: V,
        this: V,
        args: &[V],
        win: u32,
        construct: bool,
    ) -> Res<bool> {
        self.call_known_to(i, g, fv, this, args, win, construct, Some(i.a))
    }
    /// The same, with a register for the result, or `None` to discard it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn call_known_to(
        &mut self,
        i: &Ins,
        g: usize,
        fv: V,
        this: V,
        args: &[V],
        win: u32,
        construct: bool,
        dst: Option<usize>,
    ) -> Res<bool> {
        self.call_known_to_virtual(i, g, fv, this, args, win, construct, dst, None)
    }
    /// The same, with captured upvalues of a virtual closure.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn call_known_to_virtual(
        &mut self,
        i: &Ins,
        g: usize,
        fv: V,
        this: V,
        args: &[V],
        win: u32,
        construct: bool,
        dst: Option<usize>,
        virtual_ups: Option<Box<[Option<V>]>>,
    ) -> Res<bool> {
        self.call_known_full(i, g, fv, this, args, win, construct, dst, virtual_ups, None)
    }
    /// The same, with the argument count when the arguments are not one value each.
    #[allow(clippy::too_many_arguments)]
    fn call_known_full(
        &mut self,
        i: &Ins,
        g: usize,
        fv: V,
        this: V,
        args: &[V],
        win: u32,
        construct: bool,
        dst: Option<usize>,
        virtual_ups: Option<Box<[Option<V>]>>,
        argc: Option<V>,
    ) -> Res<bool> {
        let mut closure = self.cx.fun(g).profile.multi.then_some(fv);
        let window = matches!(
            i.op,
            Opcode::Call | Opcode::CallMethodIc | Opcode::Construct | Opcode::ApplyArguments
        );
        let code = self.cx.fun(g).code.clone().ok_or("callee has no code")?;
        let params = usize::from(self.cx.fun(g).body.param_count);
        // An inlined frame's deopt metadata assumes a constant argument count.
        let fits = self.inline_fits(i, g, &code) && !(code.counts && argc.is_some());
        if !fits && virtual_ups.is_some() {
            return Ok(false);
        }
        if fits {
            let size = self.hot_size(g);
            self.inlined += size;
            let name = {
                let p = &self.cx.fun(g).profile;
                format!("inlined {}[{}]", p.name, p.start)
            };
            *self.made.entry(name).or_default() += 1;
            let mut live = self.frames.last().expect("a frame").code.live_at(i.next);
            if let Some(a) = dst {
                live.del(a);
            }
            // Live virtual values become real before an inlined callee can spill or branch
            // around them; arguments sharing them follow the same objects.
            let mut virtuals: Vec<V> = live
                .iter()
                .filter(|&r| r < self.st.regs.len())
                .map(|r| self.st.regs[r])
                .filter(|&v| {
                    matches!(
                        self.vals[v as usize].def,
                        Def::VirtualArray(..)
                            | Def::VirtualSplit { .. }
                            | Def::VirtualObj { .. }
                            | Def::VirtualRegExp { .. }
                            | Def::VirtualClosure { .. }
                            | Def::VirtualBoundFn { .. }
                    )
                })
                .collect();
            virtuals.sort_unstable();
            virtuals.dedup();
            let mut mapping: Vec<(V, V)> = Vec::with_capacity(virtuals.len());
            for v in virtuals {
                let w = self.make_real(v);
                mapping.push((v, w));
            }
            let fv = mapping
                .iter()
                .find(|&&(x, _)| x == fv)
                .map_or(fv, |&(_, w)| w);
            closure = self.cx.fun(g).profile.multi.then_some(fv);
            let mut this = mapping
                .iter()
                .find(|&&(x, _)| x == this)
                .map_or(this, |&(_, w)| w);
            let mut args: Vec<V> = args
                .iter()
                .map(|&v| {
                    mapping
                        .iter()
                        .find(|&&(x, _)| x == v)
                        .map_or(v, |&(_, w)| w)
                })
                .collect();
            if code.collects {
                this = self.real_with(this, &mut mapping);
                for v in &mut args {
                    *v = self.real_with(*v, &mut mapping);
                }
            }
            let n = usize::from(self.cx.fun(g).body.max_regs).max(params + 1);
            let mut regs = vec![self.undef; n];
            regs[0] = this;
            for (r, &v) in args.iter().take(params.max(code.kept)).enumerate() {
                regs[r + 1] = v;
            }
            let given = if code.counts {
                match argc {
                    Some(v) => Some(v),
                    None => Some(self.konst(Value::from_i32(args.len() as i32).to_bits())),
                }
            } else {
                None
            };
            if code.collects {
                for (r, &v) in args.iter().enumerate().skip(params) {
                    self.spill(win + 1 + r as u32, v);
                }
            }
            let saved = std::mem::replace(&mut self.st.regs, regs);
            // Inner functions read captured registers from memory, as at a function's entry.
            if code.captured != Regs::default() {
                let args_end = if code.collects { args.len() } else { 0 };
                for r in code.captured.iter() {
                    if r < self.st.regs.len() && (r <= params || r > args_end) {
                        let v = self.st.regs[r];
                        self.spill(win + r as u32, v);
                        self.st.homes.remove(&(win + r as u32));
                    }
                }
            }
            self.frames.push(Frame {
                f: g,
                code,
                win,
                saved,
                saved_live: live,
                resume: i.next as u32,
                ret: dst.map_or(NO_RET, |r| r as u16),
                construct,
                given,
                closure,
                virtual_ups,
                rank: 0,
            });
            let ckpt = self.st.ckpt;
            let slow = self.slow.take();
            let returns = self.run()?;
            self.slow = slow;
            let frame = self.frames.pop().expect("the inlined frame");
            self.pc = i.pc;
            if returns.is_empty() {
                self.dead = true;
                return Ok(true);
            }
            let mut one = Regs::default();
            if dst.is_some() {
                one.add(0);
            }
            self.merge(returns, &one);
            // An inlined callee's upvalues close on return, as the interpreter's do.
            if frame.code.captured != Regs::default() {
                self.abs32(self.cx.abs.open_upvals_top);
                self.get(L_BASE);
                if win > 0 {
                    self.i32c(win as i32);
                    self.e(&[0x6A]);
                }
                self.e(&[0x4B]);
                self.if_(VOID);
                self.get(L_BASE);
                if win > 0 {
                    self.i32c(win as i32);
                    self.e(&[0x6A]);
                }
                self.call("h_close");
                self.end();
                self.st.loads.retain(|k, _| k.0 != CELL);
            }
            let result = dst.map(|_| self.st.regs[0]);
            self.st.regs = frame.saved;
            let level = self.frames.len();
            self.st.pushed = self.st.pushed.min(level);
            self.st.pcs.truncate(self.st.pushed);
            // Keep the checkpoint only when the body changed nothing visible.
            self.st.ckpt = self.st.ckpt.filter(|&id| ckpt == Some(id));
            if let (Some(a), Some(result)) = (dst, result) {
                for r in a + 1..if window { self.st.regs.len() } else { 0 } {
                    self.st.regs[r] = self.undef;
                }
                let result = if construct {
                    self.instance_or(result, this)
                } else {
                    result
                };
                self.set_reg(a, result);
            }
            return Ok(true);
        }
        // A path that is not inlined passes arguments to the engine or compiled code.
        self.other_code_in_loop();
        let mut mapping: Vec<(V, V)> = Vec::new();
        let this = self.real_with(this, &mut mapping);
        let mut mapped: Vec<V> = Vec::with_capacity(args.len());
        for &v in args {
            mapped.push(self.real_with(v, &mut mapping));
        }
        let args = mapped.as_slice();
        let Some(index) = self.cx.fun(g).index.filter(|_| self.cx.opt.direct) else {
            return if construct {
                Err("constructor is not compiled".into())
            } else {
                Ok(false)
            };
        };
        let m = self.cx.meta_of(g);
        let env = self.cx.meta.fns[m].env;
        if construct {
            // The constructor need not keep its instance alive, and the caller returns it.
            self.spill(win, this);
        }
        self.flush(i);
        if code.kept > 0 || code.collects {
            // It has no parameters for these, and looks for them here.
            for (r, &v) in args.iter().enumerate().skip(params) {
                self.spill(win + 1 + r as u32, v);
            }
        }
        self.push_frames(i.next);
        self.get(L_BASE);
        self.i32c(win as i32);
        self.e(&[0x6A]);
        self.get(L_DEPTH);
        self.i32c(self.frames.len() as i32);
        self.e(&[0x6A]);
        match closure {
            Some(v) => self.push(v, Rep::Obj),
            None => self.abs32(env + 4),
        }
        self.tagged(this);
        for r in 0..params {
            let v = args.get(r).copied().unwrap_or(self.undef);
            self.tagged(v);
        }
        if code.counts {
            match argc {
                Some(v) => self.push(v, Rep::Int),
                None => self.i32c(args.len() as i32),
            }
        }
        let name = {
            let p = &self.cx.fun(g).profile;
            format!("call {}[{}]", p.name, p.start)
        };
        *self.made.entry(name).or_default() += 1;
        self.op1(0x10, HELPERS.len() as u32 + index as u32);
        match dst {
            Some(a) => {
                self.after_call_at(a, if window { self.win() + a as u32 } else { win });
                if construct {
                    let v = self.reg(a);
                    let v = self.instance_or(v, this);
                    self.set_reg(a, v);
                }
            }
            None => {
                self.after_call_discard(if window { self.win() + i.a as u32 } else { win });
            }
        }
        Ok(true)
    }
    /// The result of `new`: what the constructor returned if that is an object, else the instance.
    pub(super) fn instance_or(&mut self, returned: V, instance: V) -> V {
        let t = self.ty(returned);
        if t & T_OBJ == 0 {
            return instance;
        }
        if t == T_OBJ {
            return returned;
        }
        self.tagged(returned);
        self.tagged(instance);
        self.is_object(returned);
        self.e(&[0x1B]);
        self.take(Rep::Tagged, T_OBJ)
    }
    /// Whether `g` is a plain constructor that has room for `argc` arguments.
    fn plain_ctor(&self, g: usize, argc: usize) -> bool {
        let flags = self.cx.fun(g).body.flags;
        [
            ChunkFlags::DERIVED_CTOR,
            ChunkFlags::ARROW,
            ChunkFlags::METHOD,
        ]
        .iter()
        .all(|&f| !flags.has(f))
            && self.takes(g, argc)
    }
    /// Makes a plain instance of `g` and calls its constructor with `args`.
    fn call_ctor(&mut self, i: &Ins, g: usize, v: V, args: &[V]) -> Res<()> {
        // Wind sizes instances by what earlier ones needed. The visit that the profile
        // comes from has its answer, so this one need not find out again.
        let room = self.cx.fun(g).profile.room;
        let class = (0..=4)
            .find(|&c| SlabClass::from_u8(c).is_some_and(|c| c.inline_slots() == room))
            .filter(|_| room > 0)
            .unwrap_or(SlabClass::Class4 as u8);
        let cell = self.cx.cell(24);
        let ctor = self.addr(v);
        self.get(ctor);
        self.load64(0);
        self.i32c(0);
        self.load64(cell);
        self.e(&[0x52]);
        self.abs32(cell + 8);
        self.push(v, Rep::Obj);
        self.e(&[0x47, 0x72]);
        self.if_(I32);
        self.i32c(1);
        self.else_();
        let off = self.local(I32);
        self.abs32(cell + 12);
        self.tee(off);
        self.i32c(1);
        self.e(&[0x71]);
        self.if_(I64);
        let aux = self.local(I32);
        self.get(ctor);
        self.load32(12);
        self.tee(aux);
        self.if_(I64);
        self.abs32(self.cx.abs.cells_ptr);
        self.get(aux);
        self.i32c(!15);
        self.e(&[0x71, 0x6A]);
        self.get(off);
        self.i32c(!1);
        self.e(&[0x71, 0x6A]);
        self.load64(0);
        self.else_();
        self.i64c(0);
        self.end();
        self.else_();
        self.get(ctor);
        self.get(off);
        self.e(&[0x6A]);
        self.load64(0);
        self.end();
        self.i32c(0);
        self.load64(cell + 16);
        self.e(&[0x52]);
        self.end();
        self.if_(VOID);
        self.i32c(cell as i32);
        self.push(v, Rep::Obj);
        self.call("h_fill_ctor");
        self.e(&[0x45]);
        self.guard("constructor has no plain prototype");
        self.end();
        let this = self.alloc(class, |b| b.abs32(cell + 16));
        let win = self.win() + i.a as u32;
        self.call_known(i, g, v, this, args, win, true)?;
        Ok(())
    }
    /// A `new` that named a few functions: compares the constructor it has now with each of them,
    /// and makes the one that it is without the engine. False when nothing was emitted.
    fn construct_one_of(&mut self, i: &Ins, site: &Site, v: V) -> Res<bool> {
        let known: Vec<usize> = site
            .targets
            .iter()
            .filter_map(|&t| self.cx.target_fn(t))
            .filter(|&g| self.cx.fun(g).index.is_some())
            .collect();
        // The list of targets ends at five, so there can be more.
        if !(2..=4).contains(&site.targets.len())
            || known.len() != site.targets.len()
            || self.nest != 0
            || !self.cx.opt.direct
            || !self.cx.opt.facts
            || !self.cx.opt.objects
        {
            return Ok(false);
        }
        if !known.iter().all(|&g| self.plain_ctor(g, i.b)) {
            return Ok(false);
        }
        let args = self.args(i.a + 1, i.b);
        let mut code = None;
        if known.iter().any(|&g| self.cx.fun(g).profile.multi) {
            code = Some(self.closure_code(v));
        }
        let mut ends = Vec::new();
        for g in known {
            let multi = self.cx.fun(g).profile.multi;
            self.is_fn(v, g, if multi { code } else { None });
            let (yes, no) = (self.new_block(), self.new_block());
            let to = |to| Edge { to, moves: vec![] };
            self.blocks[self.cur].term = Term::If(to(yes), to(no));
            let before = self.st.clone();
            self.cur = yes;
            self.st.ty.insert(v, T_OBJ);
            if multi {
                self.st.instances.insert(v, g);
            }
            self.call_ctor(i, g, v, &args)?;
            if !self.dead {
                ends.push((self.st.clone(), self.cur, 0));
                self.blocks[self.cur].term = Term::Jump(Edge::default());
            }
            self.cur = no;
            self.st = before;
            self.dead = false;
        }
        self.any_construct(i);
        if self.improve {
            self.spoiled();
        }
        ends.push((self.st.clone(), self.cur, 0));
        self.blocks[self.cur].term = Term::Jump(Edge::default());
        let f = self.frames.last().expect("a frame");
        let mut live = f.code.live_at(i.next);
        if f.construct {
            live.add(0);
        }
        self.merge(ends, &live);
        Ok(true)
    }
    pub(super) fn construct_op(&mut self, i: &Ins, site: &Site) -> Res<()> {
        let v = self.reg(i.a);
        if let Some((callee @ Callee::Native(Intrinsic::NewArray), expect)) =
            self.callee(&site.targets)
            && i.b <= 1
            && self.check_callee(v, &callee, expect)
        {
            let args = self.args(i.a + 1, i.b);
            if self.dead || self.intrinsic(i, Intrinsic::NewArray, self.undef, &args) {
                return Ok(());
            }
        }
        if let Some((callee @ Callee::Fn(g), expect)) = self.callee(&site.targets)
            && self.cx.opt.objects
            && self.cx.fun(g).index.is_some()
            && self.plain_ctor(g, i.b)
            && self.check_callee(v, &callee, expect)
        {
            if self.dead {
                return Ok(());
            }
            let args = self.args(i.a + 1, i.b);
            self.call_ctor(i, g, v, &args)?;
            return Ok(());
        }
        if !self.dead && self.construct_one_of(i, site, v)? {
            return Ok(());
        }
        if !self.dead {
            self.any_construct(i);
        }
        Ok(())
    }
    /// `new` through the engine.
    pub(super) fn any_construct(&mut self, i: &Ins) {
        let win = self.win();
        for r in i.a..=i.a + i.b {
            let v = self.reg(r);
            self.spill(win + r as u32, v);
        }
        self.flush(i);
        self.push_frames(i.next);
        self.get(L_BASE);
        self.i32c((win + i.a as u32) as i32);
        self.e(&[0x6A]);
        self.i32c(i.b as i32);
        self.call("h_construct");
        self.after_call(i.a);
    }
}
