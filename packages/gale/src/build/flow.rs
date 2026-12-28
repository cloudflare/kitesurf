// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Blocks: jumps, joins, loops and what is known at each of them.
use super::*;
use crate::rt::Expect;

/// Marks a loop header whose purity the compiler assumed this pass.
const PURE_MARK: usize = 1 << (usize::BITS - 3);
/// Class, shape, proto and property names of a virtual object join.
type VirtualJoin = (u8, u32, u32, Vec<Rc<str>>);

impl B<'_, '_> {
    // ------------------------------------------------------------ control flow
    pub(super) fn new_block(&mut self) -> usize {
        self.blocks.push(Block::default());
        self.blocks.len() - 1
    }
    pub(super) fn site(&self, pc: usize) -> Site {
        let f = self.frames.last().expect("a frame").f;
        self.cx
            .fun(f)
            .profile
            .sites
            .get(&(pc as u32))
            .cloned()
            .unwrap_or_default()
    }
    pub(super) fn unreached(&self, pc: usize) -> bool {
        if self.cx.opt.cold {
            return false;
        }
        let f = self.frames.last().expect("a frame").f;
        !self.cx.fun(f).profile.sites.contains_key(&(pc as u32))
    }
    /// Skips over jumps whose condition this state already decides.
    pub(super) fn thread(&self, st: &State, mut pc: usize) -> usize {
        let code = &self.frames.last().expect("a frame").code;
        for _ in 0..8 {
            // A loop has one way in, through its header.
            if code.loops.contains_key(&pc) {
                return pc;
            }
            let Some(i) = code.ins.get(&pc) else {
                return pc;
            };
            if i.op == Opcode::Jmp && i.to > pc {
                pc = i.to;
            } else if matches!(i.op, Opcode::JmpIfFalse | Opcode::JmpIfTrue)
                && !code.captured.has(i.a)
                && let Some(&v) = st.regs.get(i.a)
                && let Some(t) = self.truth_of(st, v)
            {
                pc = if t == (i.op == Opcode::JmpIfTrue) {
                    i.to
                } else {
                    i.next
                };
            } else {
                return pc;
            }
        }
        pc
    }
    pub(super) fn truth_of(&self, st: &State, v: V) -> Option<bool> {
        if let Some(&t) = st.truth.get(&v) {
            return Some(t);
        }
        if let Def::Str(_, text) = &self.vals[v as usize].def {
            return Some(!text.is_empty());
        }
        if let Def::Const(b) = self.vals[v as usize].def {
            let c = Value::from_bits(b);
            return match type_of(c) {
                T_UNDEF | T_NULL | T_EMPTY => Some(false),
                T_BOOL => Some(c == Value::TRUE),
                T_INT => Some(c.as_i32() != Some(0)),
                _ => None,
            };
        }
        let t = st.ty.get(&v).copied().unwrap_or(self.vals[v as usize].ty);
        if t & !(T_OBJ | T_SYM) == 0 {
            Some(true)
        } else if t & !(T_UNDEF | T_NULL) == 0 {
            Some(false)
        } else {
            None
        }
    }
    /// What a branch on `v` proves.
    pub(super) fn refine(&mut self, v: V, taken: bool) {
        if !self.cx.opt.facts {
            return;
        }
        self.st.truth.insert(v, taken);
        let t = self.ty(v);
        self.st.ty.insert(
            v,
            if taken {
                t & !(T_UNDEF | T_NULL | T_EMPTY)
            } else {
                t & !(T_OBJ | T_SYM)
            },
        );
        match self.vals[v as usize].def.clone() {
            Def::Same(a, b, neg) => {
                let (ta, tb) = (self.ty(a), self.ty(b));
                if taken != neg {
                    let both = |x: u16, y: u16| x & (y | if y & T_NUM != 0 { T_NUM } else { 0 });
                    self.st.ty.insert(a, both(ta, tb));
                    self.st.ty.insert(b, both(tb, ta));
                } else {
                    for (x, tx, y, ty) in [(a, ta, b, tb), (b, tb, a, ta)] {
                        let _ = y;
                        if ty == T_UNDEF || ty == T_NULL {
                            self.st.ty.insert(x, tx & !ty);
                        }
                    }
                }
            }
            Def::IsType(x, mask, call, neg) => {
                let t = self.ty(x);
                if taken != neg {
                    // `document.all` counts as `null`, but it has another type.
                    let odd = if call == LOOSE { T_OBJ | T_EMPTY } else { 0 };
                    self.st.ty.insert(x, t & (mask | odd));
                } else if call == 0 || call == LOOSE {
                    self.st.ty.insert(x, t & !mask);
                } else if call == 2 {
                    self.st.ty.insert(x, t & !T_NULL);
                }
            }
            _ => {}
        }
    }

    /// Goes to bytecode `to` with the current state.
    pub(super) fn go(
        &mut self,
        to: usize,
        pending: &mut BTreeMap<usize, Vec<Pending>>,
        headers: &Headers,
        from: usize,
    ) {
        if self.dead {
            return;
        }
        let st = self.st.clone();
        let to = self.thread(&st, to);
        self.pc = to;
        self.st.ckpt = self.st.ckpt.filter(|_| self.cx.opt.facts);
        if self.unreached(to) {
            self.st.ckpt = None;
            return self.bail("path not seen");
        }
        let rank = self.frames.last().expect("a frame").code.rank.clone();
        if rank.get(&to).copied().unwrap_or(0) <= from {
            let Some((header, phis)) = headers.get(&to).cloned() else {
                return self.bail("loop without header");
            };
            let mut moves = Vec::new();
            let mut ready = Vec::new();
            self.st.ckpt = None;
            for &(r, phi) in &phis {
                let mut v = self.st.regs[r];
                match self.vals[phi as usize].rep {
                    Rep::Int => v = self.int(v),
                    Rep::F64 => v = self.number(v),
                    Rep::Bool if self.ty(v) != T_BOOL => self.bail("not a boolean"),
                    _ => {}
                }
                if self.dead {
                    return;
                }
                ready.push((phi, v));
            }
            self.gc_check(from, to);
            let ready: Vec<(V, V)> = ready.into_iter().filter(|(p, v)| p != v).collect();
            let mut made = Vec::new();
            let mut real = Vec::new();
            for &(phi, v) in &ready {
                let v = self.move_value(v, &mut real);
                push_move(
                    &self.vals,
                    &mut self.locals,
                    self.nparams,
                    &self.st,
                    v,
                    self.vals[phi as usize].rep,
                    &mut made,
                    &mut moves,
                );
            }
            for &(phi, _) in ready.iter().rev() {
                moves.push(0x21);
                uleb(&mut moves, u64::from(self.vals[phi as usize].local));
            }
            self.blocks[self.cur].term = Term::Jump(Edge { to: header, moves });
        } else {
            self.blocks[self.cur].term = Term::Jump(Edge::default());
            pending
                .entry(to)
                .or_default()
                .push((self.st.clone(), self.cur, 0));
        }
        self.dead = true;
    }
    /// Collections happen on back edges, as in the interpreter, but only in loops that allocate or
    /// call.
    pub(super) fn gc_check(&mut self, _from: usize, to: usize) {
        let f = self.frames.last().expect("a frame");
        let fnum = f.f;
        let impure = self.cx.impure.contains(&(fnum, to));
        let effects = f.code.loops.get(&to).is_some_and(|l| l.effects);
        let skip = if impure {
            false
        } else if !effects {
            true
        } else {
            self.loop_is_pure(fnum, to) || !self.loop_allocs(fnum, to)
        };
        if skip {
            return;
        }
        let i = Ins {
            pc: to,
            next: to,
            to,
            ..code::decode(&[Opcode::Jmp as u32], 0)
        };
        self.look(&i);
    }
    /// Whether a loop's instructions can allocate or call, from what visit 1 saw.
    fn loop_allocs(&self, f: usize, to: usize) -> bool {
        let frame = self.frames.last().expect("a frame");
        let code = &frame.code;
        let Some(l) = code.loops.get(&to) else {
            return true;
        };
        if l.allocs {
            return true;
        }
        let fun = self.cx.fun(f);
        let start = code.rank.get(&to).copied().unwrap_or(0);
        let Some(blocks) = code.order.get(start..=l.last) else {
            return true;
        };
        for &block in blocks {
            let mut pc = block;
            while let Some(i) = code.ins.get(&pc) {
                if !quiet_ins(i, fun.profile.sites.get(&(pc as u32))) {
                    return true;
                }
                if i.flow() != Flow::Next || code.rank.contains_key(&i.next) {
                    break;
                }
                pc = i.next;
            }
        }
        false
    }
    /// Marks loops around the current frame as running other code, so they check the heap.
    pub(super) fn other_code_in_loop(&mut self) {
        let frame_lists: Vec<(usize, usize, Option<Rc<Code>>)> = self
            .frames
            .iter()
            .map(|f| (f.f, f.rank, self.cx.fun(f.f).code.clone()))
            .collect();
        let mut hits = Vec::new();
        for (fnum, rank, code) in frame_lists {
            let Some(code) = code else { continue };
            for (&h, l) in &code.loops {
                if let Some(&start) = code.rank.get(&h)
                    && start <= rank
                    && rank <= l.last
                    && self.cx.impure.contains(&(fnum, h | PURE_MARK))
                {
                    hits.push((fnum, h));
                }
            }
        }
        for key in hits {
            if self.cx.impure.insert(key) {
                self.retry = true;
            }
        }
    }
    /// Whether a loop only runs instructions whose compiled code calls and allocates nothing.
    fn loop_is_pure(&self, f: usize, h: usize) -> bool {
        let opt = self.cx.opt;
        if !self.improve
            || !opt.direct
            || !opt.facts
            || !opt.inline
            || !opt.alloc
            || opt.stress
            || opt.bare
            || opt.cold
        {
            return false;
        }
        let fun = self.cx.fun(f);
        let Some(code) = fun.code.as_deref() else {
            return false;
        };
        if code.has_handlers || code.collects || code.captured != Regs::default() {
            return false;
        }
        let Some(l) = code.loops.get(&h) else {
            return false;
        };
        let Some(&start) = code.rank.get(&h) else {
            return false;
        };
        let Some(blocks) = code.order.get(start..=l.last) else {
            return false;
        };
        let given = self
            .frames
            .last()
            .filter(|fr| fr.f == f)
            .and_then(|fr| fr.given)
            .and_then(|v| self.cint(v))
            .and_then(|n| usize::try_from(n).ok());
        let mut path = vec![f];
        for &block in blocks {
            let mut pc = block;
            while let Some(i) = code.ins.get(&pc) {
                let Some(site) = fun.profile.sites.get(&(pc as u32)) else {
                    return false;
                };
                if !self.pure_loop_ins(&fun, code, i, site, given, 0, 0, &mut path) {
                    return false;
                }
                if i.flow() != Flow::Next || code.rank.contains_key(&i.next) {
                    break;
                }
                pc = i.next;
            }
        }
        true
    }
    /// Whether one instruction in a loop or pure callee calls and allocates nothing.
    #[allow(clippy::too_many_arguments)]
    fn pure_loop_ins(
        &self,
        fun: &Fun,
        code: &Code,
        i: &Ins,
        site: &Site,
        given: Option<usize>,
        this_ty: u16,
        depth: usize,
        path: &mut Vec<usize>,
    ) -> bool {
        if site.r & (R_GENERAL | R_FAILED) != 0 {
            return false;
        }
        const BIT: u16 = T_NUM | T_UNDEF | T_NULL | T_BOOL;
        let num = |s: &Site| s.a != 0 && s.b != 0 && (s.a | s.b) & !T_NUM == 0;
        let bits = |s: &Site| s.a & !BIT == 0 && s.b & !BIT == 0;
        let same_ok = |s: &Site| s.a != 0 && s.b != 0 && (s.a | s.b) & (T_STR | T_BIG) == 0;
        match i.op {
            Opcode::Call => self.pure_call(fun, code, i, site, depth, path),
            Opcode::CallMethodIc => self.pure_method(fun, code, i, site, depth, path),
            Opcode::ApplyArguments => {
                self.pure_apply(fun, code, i, site, given, this_ty, depth, path)
            }
            Opcode::Mov
            | Opcode::LoadConst
            | Opcode::LoadSmi
            | Opcode::LoadPrim
            | Opcode::LoadPrims
            | Opcode::Jmp
            | Opcode::Return
            | Opcode::KeepArguments
            | Opcode::JmpIfFalse
            | Opcode::JmpIfTrue
            | Opcode::Not => true,
            Opcode::Add
            | Opcode::Sub
            | Opcode::Mul
            | Opcode::Div
            | Opcode::Mod
            | Opcode::AddIntImm
            | Opcode::AddIntImmJmp
            | Opcode::UpdateNumeric
            | Opcode::UpdateNumericJmp
            | Opcode::StepLtJmp
            | Opcode::MulImm
            | Opcode::AddWrap => num(site),
            Opcode::BinaryConst => {
                let raw = i.c as u8 & !BINARY_CONST_LEFT;
                match BinaryConstOp::from_u8(raw) {
                    Some(
                        BinaryConstOp::Add
                        | BinaryConstOp::Sub
                        | BinaryConstOp::Mul
                        | BinaryConstOp::Div
                        | BinaryConstOp::Mod
                        | BinaryConstOp::NumericSub
                        | BinaryConstOp::Lt
                        | BinaryConstOp::Le
                        | BinaryConstOp::Gt
                        | BinaryConstOp::Ge
                        | BinaryConstOp::Eq
                        | BinaryConstOp::NotEq,
                    ) => num(site),
                    Some(
                        BinaryConstOp::BitAnd
                        | BinaryConstOp::BitOr
                        | BinaryConstOp::BitXor
                        | BinaryConstOp::Shl
                        | BinaryConstOp::Shr
                        | BinaryConstOp::Ushr,
                    ) => bits(site) && site.a != 0 && site.b != 0,
                    Some(BinaryConstOp::StrictEq | BinaryConstOp::StrictNotEq) => same_ok(site),
                    None => false,
                }
            }
            Opcode::BitAnd
            | Opcode::BitOr
            | Opcode::BitXor
            | Opcode::Shl
            | Opcode::Shr
            | Opcode::Ushr => bits(site) && site.a != 0 && site.b != 0,
            Opcode::BitAndImm
            | Opcode::BitOrImm
            | Opcode::BitXorImm
            | Opcode::ShlImm
            | Opcode::ShrImm
            | Opcode::UshrImm => bits(site) && site.a != 0,
            Opcode::Neg => site.a != 0 && site.a & !T_NUM == 0,
            Opcode::StrictEq | Opcode::EqJmpFalse => same_ok(site),
            Opcode::EqJmpFalseImm => site.a != 0 && site.a & (T_STR | T_BIG) == 0,
            Opcode::Lt | Opcode::Le | Opcode::LtJmpFalse | Opcode::LeJmpFalse => num(site),
            Opcode::LtJmpFalseImm | Opcode::LeJmpFalseImm => site.a != 0 && site.a & !T_NUM == 0,
            Opcode::CmpJmp => {
                let (test, _) = i.test();
                match test {
                    CompareTest::StrictEq => same_ok(site),
                    _ => num(site),
                }
            }
            Opcode::CmpImmJmp => match i.test().0 {
                CompareTest::StrictEq => site.a != 0 && site.a & (T_STR | T_BIG) == 0,
                _ => site.a != 0 && site.a & !T_NUM == 0,
            },
            Opcode::CmpConstJmp => {
                let k = fun.body.consts.get(i.bx).copied();
                matches!(k.map(type_of), Some(T_INT | T_F64))
                    && site.a != 0
                    && site.a & (T_STR | T_BIG) == 0
            }
            Opcode::CmpPrimJmp => site.a != 0 && site.a & (T_STR | T_BIG) == 0,
            Opcode::Switch => site.a == T_INT && i.bx <= 11,
            Opcode::GetGlobalIc => site.r & R_ENGINE == 0,
            Opcode::GetUpval => true,
            Opcode::GetPropIc => self.pure_get_prop(fun, i, site),
            Opcode::GetElem | Opcode::GetElemRef | Opcode::GetElemAt => quiet_ins(i, Some(site)),
            Opcode::Ext => {
                i.is(ExtOp::TypeOf)
                    || i.is(ExtOp::CheckTdz)
                    || (i.is(ExtOp::StrictNotEq) && same_ok(site))
                    || (i.is(ExtOp::BitNot) && site.a != 0 && site.a & !T_NUM == 0)
                    || (i.is(ExtOp::Pow) && num(site))
                    || (i.is(ExtOp::NewArray) && self.pure_new_array(fun, code, i, site))
            }
            _ => false,
        }
    }
    /// The type of `reg` before `pc`, from the profile of what wrote it, when that is simple.
    fn reg_type_before(&self, fun: &Fun, code: &Code, pc: usize, reg: usize) -> Option<u16> {
        let mut cur = pc;
        let mut reg = reg;
        for _ in 0..8 {
            let Some((p, ins)) = self.def_before(code, cur, reg) else {
                return (reg == 0).then_some(T_ANY);
            };
            match ins.op {
                Opcode::Mov => {
                    cur = p;
                    reg = ins.bx;
                }
                Opcode::LoadSmi => return Some(T_INT),
                Opcode::LoadConst => return Some(type_of(fun.body.consts[ins.bx])),
                Opcode::LoadPrim => {
                    return Some([T_UNDEF, T_NULL, T_BOOL, T_BOOL, T_EMPTY, T_ANY][ins.bx.min(5)]);
                }
                Opcode::GetGlobalIc => {
                    let t = fun.profile.sites.get(&(p as u32)).map_or(0, |s| s.a);
                    return (t != 0).then_some(t);
                }
                Opcode::NewObject => return Some(T_OBJ),
                _ => return None,
            }
        }
        None
    }
    /// The instruction that wrote `reg` before `pc`, in the same block.
    fn def_before(&self, code: &Code, pc: usize, reg: usize) -> Option<(usize, Ins)> {
        for (&p, ins) in code.ins.range(..pc).rev() {
            if ins.operands().is_some_and(|(_, defs)| defs.contains(&reg)) {
                if code.rank.keys().any(|&b| b > p && b <= pc) {
                    return None;
                }
                return Some((p, *ins));
            }
        }
        None
    }
    /// Whether a `NewArray` in a pure loop only holds primitive elements for an apply call.
    fn pure_new_array(&self, fun: &Fun, code: &Code, i: &Ins, site: &Site) -> bool {
        if site.r & (R_GENERAL | R_FAILED) != 0 {
            return false;
        }
        let start = (i.payload & 255) as usize;
        let count = ((i.payload >> 8) & 255) as usize;
        if count > 8 {
            return false;
        }
        let next = match code.ins.get(&i.next) {
            Some(n)
                if n.op == Opcode::CallMethodIc || (n.op == Opcode::Call && n.has_receiver()) =>
            {
                n
            }
            _ => return false,
        };
        let call = self.site(next.pc);
        let apply = match call.targets[..] {
            [Target::Native(n)] => matches!(self.cx.intrinsics.get(&n), Some(&Intrinsic::Apply)),
            _ => false,
        };
        if !apply || next.b != 2 || next.a + 3 != (i.bx & 255) {
            return false;
        }
        let prim = T_NUM | T_STR | T_BOOL | T_NULL | T_UNDEF;
        (start..start + count).all(|r| {
            self.reg_type_before(fun, code, i.pc, r)
                .is_some_and(|t| t != 0 && t & !prim == 0)
        })
    }
    /// Whether `g` receives `this` without boxing, and its type to check its body with.
    fn pure_this(&self, g: usize, fun: &Fun, code: &Code, pc: usize, reg: usize) -> Option<u16> {
        let fun_g = self.cx.fun(g);
        let flags = fun_g.body.flags;
        let strict = flags.has(ChunkFlags::STRICT);
        let arrow = flags.has(ChunkFlags::ARROW);
        drop(fun_g);
        let ty = self.reg_type_before(fun, code, pc, reg);
        if strict || arrow {
            return Some(ty.unwrap_or(T_ANY));
        }
        match ty {
            None => Some(T_ANY),
            Some(0) => Some(T_ANY),
            Some(t) if t & (T_OBJ | T_UNDEF | T_NULL) != 0 => Some(T_OBJ),
            Some(_) => None,
        }
    }
    /// The arguments an apply list in `reg` passes, and whether it is an array literal.
    fn pure_apply_list(
        &self,
        fun: &Fun,
        code: &Code,
        pc: usize,
        reg: usize,
    ) -> Option<(usize, bool)> {
        let (p, ins) = self.def_before(code, pc, reg)?;
        let site = fun.profile.sites.get(&(p as u32))?;
        if ins.is(ExtOp::NewArray) && self.pure_new_array(fun, code, &ins, site) {
            return Some((((ins.payload >> 8) & 255) as usize, true));
        }
        if ins.op == Opcode::LoadPrim && ins.bx <= 1 {
            return Some((0, false));
        }
        if ins.op == Opcode::GetGlobalIc && site.a == T_UNDEF {
            return Some((0, false));
        }
        None
    }
    /// Whether a call that has a receiver inlines one pure function, or `call` on one.
    fn pure_receiver_call(
        &self,
        fun: &Fun,
        code: &Code,
        i: &Ins,
        site: &Site,
        depth: usize,
        path: &mut Vec<usize>,
    ) -> bool {
        let times = f64::from(site.n) / site.targets.len().max(site.inner.len()).max(1) as f64;
        match (&site.targets[..], &site.inner[..]) {
            ([Target::Fn(t)], _) => {
                let Some(g) = self.cx.target_fn(Target::Fn(*t)) else {
                    return false;
                };
                let Some(this_ty) = self.pure_this(g, fun, code, i.pc, i.a + 1) else {
                    return false;
                };
                if !self.takes(g, i.b) || path.contains(&g) {
                    return false;
                }
                path.push(g);
                let ok = self.pure_callee(g, i.b, times, this_ty, depth + 1, path);
                path.pop();
                ok
            }
            ([Target::Native(n)], [Target::Fn(t)]) => {
                let Some(g) = self.cx.target_fn(Target::Fn(*t)) else {
                    return false;
                };
                let intrinsic = self.cx.intrinsics.get(n);
                match intrinsic {
                    Some(&Intrinsic::Call) => {
                        if i.b == 0 {
                            return false;
                        }
                        let Some(this_ty) = self.pure_this(g, fun, code, i.pc, i.a + 2) else {
                            return false;
                        };
                        let argc = i.b - 1;
                        if !self.takes(g, argc) || path.contains(&g) {
                            return false;
                        }
                        path.push(g);
                        let ok = self.pure_callee(g, argc, times, this_ty, depth + 1, path);
                        path.pop();
                        ok
                    }
                    Some(&Intrinsic::Apply) => {
                        if i.b != 2 {
                            return false;
                        }
                        let Some(this_ty) = self.pure_this(g, fun, code, i.pc, i.a + 2) else {
                            return false;
                        };
                        let Some((argc, array)) = self.pure_apply_list(fun, code, i.pc, i.a + 3)
                        else {
                            return false;
                        };
                        if !self.takes(g, argc)
                            || (array && !self.pure_apply_target(g))
                            || path.contains(&g)
                        {
                            return false;
                        }
                        path.push(g);
                        let ok = self.pure_callee(g, argc, times, this_ty, depth + 1, path);
                        path.pop();
                        ok
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }
    /// Whether a method call in a pure loop resolves to one pure function on plain shapes.
    fn pure_method(
        &self,
        fun: &Fun,
        code: &Code,
        i: &Ins,
        site: &Site,
        depth: usize,
        path: &mut Vec<usize>,
    ) -> bool {
        if site.a != T_OBJ || site.many || site.r & R_ENGINE != 0 || site.maps.is_empty() {
            return false;
        }
        let Some(name) = fun.ic_names.get(i.c).and_then(|n| n.as_deref()) else {
            return false;
        };
        let bytes = name.as_bytes();
        if name == "NaN"
            || name == "Infinity"
            || bytes
                .first()
                .is_some_and(|c| c.is_ascii_digit() || *c == b'-' || *c == b'+')
        {
            return false;
        }
        let special = matches!(name, "name" | "length" | "prototype");
        let mut kind0 = None;
        for &m in &site.maps {
            if m.0 == 1 || (2..5).contains(&m.0) {
                return false;
            }
            let kind = meta_kind(m);
            match kind {
                1 => {}
                3 | 4 if !special => {}
                _ => return false,
            }
            if kind0.is_some_and(|k| k != kind) {
                return false;
            }
            kind0 = Some(kind);
            if m.0 >= 6
                && self
                    .cx
                    .shape_paths
                    .get(m.0 as usize - 6)
                    .is_none_or(|p| p.is_none())
            {
                return false;
            }
        }
        let several = site.targets.len().max(site.inner.len()).max(1);
        let times = f64::from(site.n) / several as f64;
        match (&site.targets[..], &site.inner[..]) {
            ([Target::Fn(t)], _) => {
                let Some(g) = self.cx.target_fn(Target::Fn(*t)) else {
                    return false;
                };
                if !self.takes(g, i.b) || path.contains(&g) {
                    return false;
                }
                path.push(g);
                let ok = self.pure_callee(g, i.b, times, T_OBJ, depth + 1, path);
                path.pop();
                ok
            }
            ([Target::Native(n)], [Target::Fn(t)]) => {
                let Some(g) = self.cx.target_fn(Target::Fn(*t)) else {
                    return false;
                };
                match self.cx.intrinsics.get(n) {
                    Some(&Intrinsic::Call) => {
                        if i.b == 0 {
                            return false;
                        }
                        let Some(this_ty) = self.pure_this(g, fun, code, i.pc, i.a + 2) else {
                            return false;
                        };
                        let argc = i.b - 1;
                        if !self.takes(g, argc) || path.contains(&g) {
                            return false;
                        }
                        path.push(g);
                        let ok = self.pure_callee(g, argc, times, this_ty, depth + 1, path);
                        path.pop();
                        ok
                    }
                    Some(&Intrinsic::Apply) => {
                        if i.b != 2 {
                            return false;
                        }
                        let Some(this_ty) = self.pure_this(g, fun, code, i.pc, i.a + 2) else {
                            return false;
                        };
                        let Some((argc, array)) = self.pure_apply_list(fun, code, i.pc, i.a + 3)
                        else {
                            return false;
                        };
                        if !self.takes(g, argc)
                            || (array && !self.pure_apply_target(g))
                            || path.contains(&g)
                        {
                            return false;
                        }
                        path.push(g);
                        let ok = self.pure_callee(g, argc, times, this_ty, depth + 1, path);
                        path.pop();
                        ok
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }
    /// Whether `apply` can inline `g` with a literal argument list.
    fn pure_apply_target(&self, g: usize) -> bool {
        let f = self.cx.fun(g);
        let code = f.code.as_deref();
        let params = usize::from(f.body.param_count);
        params <= 4
            && !code.is_some_and(|c| c.counts || c.collects)
            && code.map_or(0, |c| c.kept) <= params
    }
    /// Whether a property read of a loop or pure callee uses no engine code.
    fn pure_get_prop(&self, fun: &Fun, i: &Ins, site: &Site) -> bool {
        if site.r & R_ENGINE != 0 || site.a != T_OBJ || site.many || site.maps.is_empty() {
            return false;
        }
        if site.maps.iter().any(|m| {
            m.0 >= 6
                && self
                    .cx
                    .shape_paths
                    .get(m.0 as usize - 6)
                    .is_none_or(|p| p.is_none())
        }) {
            return false;
        }
        let Some(name) = fun.ic_names.get(i.c).and_then(|n| n.as_deref()) else {
            return false;
        };
        let b = name.as_bytes();
        if name == "NaN"
            || name == "Infinity"
            || b.first()
                .is_some_and(|c| c.is_ascii_digit() || *c == b'-' || *c == b'+')
        {
            return false;
        }
        let special = matches!(name, "name" | "length" | "prototype");
        let mut kind0 = None;
        for &m in &site.maps {
            if m.0 == 1 || (2..5).contains(&m.0) {
                return false;
            }
            let kind = meta_kind(m);
            match kind {
                2 if name == "length" => {}
                1 | 3 | 4 => {
                    if (kind != 1 || m.0 == 5) && special {
                        return false;
                    }
                }
                _ => return false,
            }
            if kind0.is_some_and(|k| k != kind) {
                return false;
            }
            kind0 = Some(kind);
        }
        true
    }
    /// Whether a call in a pure loop or pure callee is inlined from a pure function.
    fn pure_call(
        &self,
        fun: &Fun,
        code: &Code,
        i: &Ins,
        site: &Site,
        depth: usize,
        path: &mut Vec<usize>,
    ) -> bool {
        if i.has_receiver() {
            return self.pure_receiver_call(fun, code, i, site, depth, path);
        }
        let [Target::Fn(t)] = site.targets[..] else {
            return false;
        };
        let Some(g) = self.cx.target_fn(Target::Fn(t)) else {
            return false;
        };
        if !self.takes(g, i.b) {
            return false;
        }
        let callee = self.cx.fun(g);
        let flags = callee.body.flags;
        let strict = flags.has(ChunkFlags::STRICT);
        let arrow = flags.has(ChunkFlags::ARROW);
        drop(callee);
        let this_ty = if strict || arrow { T_UNDEF } else { T_OBJ };
        let several = site.targets.len().max(site.inner.len()).max(1);
        let times = f64::from(site.n) / several as f64;
        if path.contains(&g) {
            return false;
        }
        path.push(g);
        let ok = self.pure_callee(g, i.b, times, this_ty, depth + 1, path);
        path.pop();
        ok
    }
    /// Whether `f.apply(x, arguments)` in a pure callee calls a pure target.
    #[allow(clippy::too_many_arguments)]
    fn pure_apply(
        &self,
        fun: &Fun,
        code: &Code,
        i: &Ins,
        site: &Site,
        given: Option<usize>,
        this_ty: u16,
        depth: usize,
        path: &mut Vec<usize>,
    ) -> bool {
        let Some(apply) = self.cx.apply else {
            return false;
        };
        if site.targets != [Target::Native(apply)] {
            return false;
        }
        let [Target::Fn(t)] = site.inner[..] else {
            return false;
        };
        let Some(g) = self.cx.target_fn(Target::Fn(t)) else {
            return false;
        };
        let Some(argc) = given else {
            return false;
        };
        if !self.takes(g, argc) || code.order.len() != 1 {
            return false;
        }
        let Some(ty) = self.this_arg_type(fun, code, i.pc, i.a + 2, this_ty) else {
            return false;
        };
        let fun_g = self.cx.fun(g);
        let flags = fun_g.body.flags;
        let strict = flags.has(ChunkFlags::STRICT);
        let arrow = flags.has(ChunkFlags::ARROW);
        drop(fun_g);
        if !strict && !arrow && ty & (T_OBJ | T_UNDEF | T_NULL) == 0 {
            return false;
        }
        let g_this = if strict || arrow { ty } else { T_OBJ };
        if path.contains(&g) {
            return false;
        }
        let several = site.targets.len().max(site.inner.len()).max(1);
        let times = f64::from(site.n) / several as f64;
        path.push(g);
        let ok = self.pure_callee(g, argc, times, g_this, depth + 1, path);
        path.pop();
        ok
    }
    /// Whether `g` will inline here and only call or allocate nothing.
    fn pure_callee(
        &self,
        g: usize,
        argc: usize,
        times: f64,
        this_ty: u16,
        depth: usize,
        path: &mut Vec<usize>,
    ) -> bool {
        if depth > 3 || self.frames.len() + depth >= 8 {
            return false;
        }
        if self.frames.iter().any(|f| f.f == g) {
            return false;
        }
        let fun = self.cx.fun(g);
        let Some(code) = fun.code.as_deref() else {
            return false;
        };
        if code.has_handlers
            || !code.loops.is_empty()
            || code.collects
            || code.captured != Regs::default()
        {
            return false;
        }
        let size = self.hot_size(g);
        if size == 0 || size > 24 || size > self.cx.opt.inline_len {
            return false;
        }
        if !pays_inlined(&fun.profile, times, &self.cx.opt) {
            return false;
        }
        let given = if code.counts { Some(argc) } else { None };
        for (&pc, i) in &code.ins {
            let Some(site) = fun.profile.sites.get(&(pc as u32)) else {
                return false;
            };
            if !self.pure_loop_ins(&fun, code, i, site, given, this_ty, depth, path) {
                return false;
            }
        }
        true
    }
    /// What the register `reg` holds before `pc`, as far as the pure callee check needs it.
    fn this_arg_type(
        &self,
        fun: &Fun,
        code: &Code,
        pc: usize,
        reg: usize,
        this_ty: u16,
    ) -> Option<u16> {
        let mut cur = pc;
        let mut reg = reg;
        for _ in 0..64 {
            let mut found = None;
            for (&p, ins) in code.ins.range(..cur).rev() {
                if ins.operands().is_some_and(|(_, defs)| defs.contains(&reg)) {
                    found = Some((p, *ins));
                    break;
                }
            }
            let Some((p, ins)) = found else {
                if reg == 0 {
                    return Some(this_ty);
                }
                let params = usize::from(fun.body.param_count);
                if reg >= 1 && reg <= params {
                    return None;
                }
                return Some(T_UNDEF);
            };
            match ins.op {
                Opcode::Mov => {
                    cur = p;
                    reg = ins.bx;
                }
                Opcode::LoadPrim => match ins.bx {
                    0 => return Some(T_UNDEF),
                    1 => return Some(T_NULL),
                    2 | 3 => return Some(T_BOOL),
                    4 => return Some(T_EMPTY),
                    5 => {
                        cur = p;
                        reg = 0;
                    }
                    _ => return Some(T_ANY),
                },
                Opcode::LoadSmi => return Some(T_INT),
                Opcode::LoadConst => return Some(type_of(fun.body.consts[ins.bx])),
                Opcode::GetGlobalIc => {
                    let t = fun.profile.sites.get(&(p as u32)).map_or(0, |s| s.a);
                    return Some(if t == 0 { T_ANY } else { t });
                }
                Opcode::GetUpval => return Some(T_ANY),
                _ => return None,
            }
        }
        None
    }
    /// Lets the collector run before `i` when somebody asked for that.
    pub(super) fn look(&mut self, i: &Ins) {
        self.abs32(self.cx.abs.call_limit);
        self.e(&[0x45]);
        // The registers go to memory for this, on the cold path only.
        let before = self.st.clone();
        let saved: Vec<Vec<V>> = self.frames.iter().map(|f| f.saved.clone()).collect();
        self.if_(VOID);
        self.flush(i);
        self.push_frames(i.pc);
        self.call("h_gc");
        if let Some(n) = before.flen {
            self.i32c(0);
            self.get(L_DEPTH);
            self.i32c(n as i32);
            self.e(&[0x6A]);
            self.store32(self.cx.abs.frames_len);
        }
        self.end();
        // The collector moves nothing, but memory now holds one or the other.
        for (f, saved) in self.frames.iter_mut().zip(saved) {
            f.saved = saved;
        }
        let after = std::mem::replace(&mut self.st, before);
        let end = self.end_of_registers();
        self.st
            .homes
            .retain(|h, v| *h < end && after.homes.get(h) == Some(v));
        self.st.ckpt = self.st.ckpt.filter(|_| after.ckpt.is_some());
        self.st.pcs.iter_mut().for_each(|pc| *pc = None);
        self.st.fresh.clear();
    }
    /// Branches on the `i32` on the stack. `v` is the value it came from, for what it proves.
    pub(super) fn fork(
        &mut self,
        yes: usize,
        no: usize,
        v: Option<V>,
        pending: &mut BTreeMap<usize, Vec<Pending>>,
        headers: &Headers,
        from: usize,
    ) {
        let base = self.st.clone();
        // A side that visit 1 never took is a fallback, not a block.
        for (cold, warm, taken) in [(yes, no, true), (no, yes, false)] {
            let mut st = base.clone();
            std::mem::swap(&mut self.st, &mut st);
            if let Some(v) = v {
                self.refine(v, taken);
            }
            let to = self.thread(&self.st.clone(), cold);
            let after = std::mem::replace(&mut self.st, base.clone());
            if self.unreached(to) && !self.unreached(self.thread(&base, warm)) {
                if !taken {
                    self.e(&[0x45]);
                }
                let (pc, ckpt) = (self.pc, self.st.ckpt);
                self.st = after;
                self.st.ckpt = None;
                self.pc = to;
                self.guard("path not seen");
                self.pc = pc;
                self.st = base;
                self.st.ckpt = ckpt;
                if let Some(v) = v {
                    self.refine(v, !taken);
                }
                return self.go(warm, pending, headers, from);
            }
        }
        let at = self.cur;
        let (y, n) = (self.new_block(), self.new_block());
        self.blocks[at].term = Term::If(
            Edge {
                to: y,
                moves: vec![],
            },
            Edge {
                to: n,
                moves: vec![],
            },
        );
        for (blk, to, taken) in [(y, yes, true), (n, no, false)] {
            self.cur = blk;
            self.st = base.clone();
            self.dead = false;
            if let Some(v) = v {
                self.refine(v, taken);
            }
            self.go(to, pending, headers, from);
        }
        self.dead = true;
    }

    /// The common shape and property names when all `vs` are unaliased virtual objects.
    fn virtual_join(
        &self,
        list: &[Pending],
        live: &Regs,
        r: usize,
        vs: &[V],
    ) -> Option<VirtualJoin> {
        let (class0, shape0, proto0, names0) = match &self.vals[*vs.first()? as usize].def {
            Def::VirtualObj {
                class,
                shape,
                proto,
                props,
                ..
            } => (
                *class,
                *shape,
                *proto,
                props.iter().map(|(k, _)| k.clone()).collect::<Vec<_>>(),
            ),
            _ => return None,
        };
        for (i, &v) in vs.iter().enumerate() {
            let (class, shape, proto, props) = match &self.vals[v as usize].def {
                Def::VirtualObj {
                    class,
                    shape,
                    proto,
                    props,
                    ..
                } => (*class, *shape, *proto, props),
                _ => return None,
            };
            if class != class0
                || shape != shape0
                || proto != proto0
                || props.len() != names0.len()
                || !props.iter().zip(&names0).all(|((k, _), n)| k == n)
                || props.iter().any(|(_, ev)| {
                    matches!(
                        self.vals[*ev as usize].def,
                        Def::VirtualArray(..)
                            | Def::VirtualSplit { .. }
                            | Def::VirtualObj { .. }
                            | Def::VirtualRegExp { .. }
                            | Def::VirtualMatchCap { .. }
                            | Def::VirtualClosure { .. }
                            | Def::VirtualBoundFn { .. }
                    )
                })
            {
                return None;
            }
            let s = &list.get(i)?.0;
            if s.regs
                .iter()
                .enumerate()
                .any(|(j, &w)| j != r && live.has(j) && w == v)
            {
                return None;
            }
        }
        Some((class0, shape0, proto0, names0))
    }
    /// The register representation that a join of these values uses at type `ty`.
    fn join_rep(&self, ty: u16, vs: &[V]) -> Rep {
        if ty == T_INT && vs.iter().all(|&v| self.vals[v as usize].rep != Rep::F64) {
            Rep::Int
        } else if ty == T_BOOL {
            Rep::Bool
        } else if ty == T_OBJ {
            Rep::Obj
        } else if ty & !T_NUM == 0 && vs.iter().any(|&v| self.vals[v as usize].rep == Rep::F64) {
            Rep::F64
        } else {
            Rep::Tagged
        }
    }
    /// Joins the states that reach one place. `live` says which registers matter there.
    pub(super) fn merge(&mut self, mut list: Vec<Pending>, live: &Regs) {
        if list.len() == 1 {
            let (st, blk, _) = list.remove(0);
            self.st = st;
            // Nothing else comes here, so the code continues where its only predecessor ended.
            self.blocks[blk].term = Term::Open;
            self.cur = blk;
            self.dead = false;
            return;
        }
        let blk = self.new_block();
        let mut out = list[0].0.clone();
        let mut moves: Vec<Vec<(V, V)>> = vec![vec![]; list.len()];
        let mut phis: Vec<(V, Vec<V>)> = Vec::new();
        let mut field_phis: Vec<(V, Vec<V>)> = Vec::new();
        let mut want: Vec<(usize, Vec<V>)> = Vec::new();
        for r in 0..out.regs.len() {
            if !live.has(r) {
                out.regs[r] = self.undef;
                continue;
            }
            want.push((r, list.iter().map(|(s, ..)| s.regs[r]).collect()));
        }
        // A virtual value moved into one join must move into every copy of it.
        let mut touched: Vec<V> = Vec::new();
        let mut joins: BTreeMap<usize, VirtualJoin> = BTreeMap::new();
        for (r, vs) in &want {
            if vs.iter().all(|v| *v == vs[0]) {
                continue;
            }
            if let Some(j) = self.virtual_join(&list, live, *r, vs) {
                joins.insert(*r, j);
                continue;
            }
            for &v in vs {
                if matches!(
                    self.vals[v as usize].def,
                    Def::VirtualArray(..)
                        | Def::VirtualSplit { .. }
                        | Def::VirtualObj { .. }
                        | Def::VirtualRegExp { .. }
                        | Def::VirtualClosure { .. }
                        | Def::VirtualBoundFn { .. }
                ) && !touched.contains(&v)
                {
                    touched.push(v);
                }
            }
        }
        let mut virtual_maps: Vec<(V, M)> = Vec::new();
        for (r, vs) in want {
            if let Some((class, shape, proto, names)) = joins.remove(&r) {
                let mut props: Vec<(Rc<str>, V)> = Vec::with_capacity(names.len());
                for (k, name) in names.into_iter().enumerate() {
                    let fvs: Vec<V> = list
                        .iter()
                        .map(|(s, ..)| match &self.vals[s.regs[r] as usize].def {
                            Def::VirtualObj { props, .. } => props[k].1,
                            _ => unreachable!("virtual join checked"),
                        })
                        .collect();
                    let known = phis
                        .iter()
                        .chain(field_phis.iter())
                        .find(|(_, w)| *w == fvs)
                        .map(|(phi, _)| *phi);
                    let field = if fvs.iter().all(|&v| v == fvs[0]) {
                        fvs[0]
                    } else if let Some(phi) = known {
                        phi
                    } else {
                        let ty = list
                            .iter()
                            .zip(&fvs)
                            .map(|((s, ..), v)| {
                                s.ty.get(v).copied().unwrap_or(self.vals[*v as usize].ty)
                            })
                            .fold(0, |a, b| a | b);
                        let rep = self.join_rep(ty, &fvs);
                        let phi = self.val(rep, ty, Def::Plain);
                        push_phi_moves(&mut moves, phi, &fvs);
                        field_phis.push((phi, fvs));
                        phi
                    };
                    props.push((name, field));
                }
                let c = SlabClass::from_u8(class).unwrap_or(SlabClass::Class3);
                let cap = u32::from(c.inline_slots());
                let meta = EXTENSIBLE | u32::from(ObjectKind::Ordinary.as_u8()) << 16 | cap << 24;
                let cell = if props.is_empty() {
                    0
                } else {
                    self.cx.array_scratch()
                };
                let vobj = self.lazy(
                    T_OBJ,
                    Def::VirtualObj {
                        class,
                        shape,
                        proto,
                        props: props.into_boxed_slice(),
                        cell,
                    },
                );
                virtual_maps.push((vobj, (shape, meta)));
                out.regs[r] = vobj;
                continue;
            }
            let same = vs.iter().all(|v| *v == vs[0]);
            if same && !touched.contains(&vs[0]) {
                out.regs[r] = vs[0];
                continue;
            }
            // Two registers that hold the same values on every path share one join.
            if let Some(&(phi, _)) = phis.iter().find(|(_, w)| *w == vs) {
                out.regs[r] = phi;
                continue;
            }
            let types: Vec<u16> = list
                .iter()
                .zip(&vs)
                .map(|((s, ..), v)| s.ty.get(v).copied().unwrap_or(self.vals[*v as usize].ty))
                .collect();
            let ty = types.iter().fold(0, |a, b| a | b);
            let rep = self.join_rep(ty, &vs);
            let phi = self.val(rep, ty, Def::Plain);
            push_phi_moves(&mut moves, phi, &vs);
            phis.push((phi, vs));
            out.regs[r] = phi;
        }
        let states: Vec<&State> = list.iter().map(|(s, ..)| s).collect();
        let phi_of = |vs: &[V]| phis.iter().find(|(_, w)| w == vs).map(|(p, _)| *p);
        out.ty = join(&states, |s| &s.ty, |a, b| Some(a | b));
        out.truth = join(&states, |s| &s.truth, |a, b| (a == b).then_some(*a));
        out.maps = join(
            &states,
            |s| &s.maps,
            |a, b| {
                let mut all = a.clone();
                all.extend(b.iter().filter(|m| !a.contains(m)));
                (shapes_in(&all) <= 4).then_some(all)
            },
        );
        for (phi, vs) in &phis {
            let mut all: Vec<M> = Vec::new();
            let known = states.iter().zip(vs).all(|(s, v)| {
                s.maps.get(v).is_some_and(|m| {
                    all.extend(
                        m.iter()
                            .filter(|x| !all.contains(x))
                            .copied()
                            .collect::<Vec<_>>(),
                    );
                    true
                })
            });
            if known && shapes_in(&all) <= 4 {
                out.maps.insert(*phi, all);
            }
            if let Some(t) = states
                .iter()
                .zip(vs)
                .map(|(s, v)| self.truth_of(s, *v))
                .reduce(|a, b| a.filter(|_| a == b))
                .flatten()
            {
                out.truth.insert(*phi, t);
            }
        }
        for &(vobj, m) in &virtual_maps {
            out.maps.insert(vobj, vec![m]);
        }
        out.loads = join(&states, |s| &s.loads, |a, b| (a == b).then_some(*a));
        out.addrs = join(&states, |s| &s.addrs, |a, b| (a == b).then_some(*a));
        out.over = join(&states, |s| &s.over, |a, b| (a == b).then_some(*a));
        out.arrays = join(&states, |s| &s.arrays, |a, b| (a == b).then_some(*a));
        out.typed = join(&states, |s| &s.typed, |a, b| (a == b).then_some(*a));
        out.homes = BTreeMap::new();
        for &h in states[0].homes.keys() {
            let vs: Option<Vec<V>> = states.iter().map(|s| s.homes.get(&h).copied()).collect();
            if let Some(vs) = vs {
                if vs.iter().all(|v| *v == vs[0]) {
                    out.homes.insert(h, vs[0]);
                } else if let Some(p) = phi_of(&vs) {
                    out.homes.insert(h, p);
                }
            }
        }
        out.cells = states.iter().all(|s| s.cells);
        if !touched.is_empty() {
            out.moved();
        }
        out.p = states.iter().all(|s| s.p);
        out.fp = states.iter().all(|s| s.fp);
        out.pushed = states.iter().map(|s| s.pushed).min().unwrap_or(0);
        out.pcs = (0..out.pushed)
            .map(|k| {
                states[0]
                    .pcs
                    .get(k)
                    .copied()
                    .flatten()
                    .filter(|pc| states.iter().all(|s| s.pcs.get(k) == Some(&Some(*pc))))
            })
            .collect();
        out.flen = states[0]
            .flen
            .filter(|n| states.iter().all(|s| s.flen == Some(*n)));
        out.ckpt = None;
        out.instances = join(&states, |s| &s.instances, |a, b| (a == b).then_some(*a));
        out.canon = join(&states, |s| &s.canon, |a, b| (a == b).then_some(*a));
        out.names = join(&states, |s| &s.names, |a, b| (a == b).then_some(*a));
        out.ups = join(&states, |s| &s.ups, |a, b| (a == b).then_some(*a));
        out.fresh = states[0]
            .fresh
            .iter()
            .copied()
            .filter(|v| states.iter().all(|s| s.fresh.contains(v)))
            .collect();
        out.oks = states[0]
            .oks
            .iter()
            .copied()
            .filter(|o| states.iter().all(|s| s.oks.contains(o)))
            .collect();
        for ((st, from, side), moves) in list.iter_mut().zip(&moves) {
            let (from, side) = (*from, *side);
            let mut bytes = Vec::new();
            let mut made = Vec::new();
            let mut real = Vec::new();
            for &(phi, v) in moves {
                let v = self.move_value_in(from, st, v, &mut real);
                push_move(
                    &self.vals,
                    &mut self.locals,
                    self.nparams,
                    &*st,
                    v,
                    self.vals[phi as usize].rep,
                    &mut made,
                    &mut bytes,
                );
            }
            for &(phi, _) in moves.iter().rev() {
                bytes.push(0x21);
                uleb(&mut bytes, u64::from(self.vals[phi as usize].local));
            }
            match (&mut self.blocks[from].term, side) {
                (Term::Jump(e), _) | (Term::If(e, _), 1) | (Term::If(_, e), 2) => {
                    *e = Edge {
                        to: blk,
                        moves: bytes,
                    }
                }
                _ => {}
            }
        }
        self.st = out;
        self.cur = blk;
        self.dead = false;
    }

    /// Compiles the bytecode of the innermost frame from the current state. Returns the states at
    /// its returns.
    pub(super) fn run(&mut self) -> Res<Vec<Pending>> {
        let (f, code) = {
            let x = self.frames.last().expect("a frame");
            (x.f, x.code.clone())
        };
        let pre = if self.cx.opt.facts {
            self.loop_types(f, &code)
        } else {
            BTreeMap::new()
        };
        let mut pending: BTreeMap<usize, Vec<Pending>> = BTreeMap::new();
        let mut headers: Headers = BTreeMap::new();
        let mut returns = Vec::new();
        self.blocks[self.cur].term = Term::Jump(Edge::default());
        pending.insert(0, vec![(self.st.clone(), self.cur, 0)]);
        for (rank, &start) in code.order.iter().enumerate() {
            let Some(list) = pending.remove(&start) else {
                continue;
            };
            if let Some(f) = self.frames.last_mut() {
                f.rank = rank;
            }
            let live = self.frames.last().expect("a frame").live_at(start);
            self.merge(list, &live);
            if let Some(l) = code.loops.get(&start) {
                if let Some(exit) = self.zero_trip_exit(start, rank, l, &code) {
                    self.pc = start;
                    self.go(exit, &mut pending, &headers, rank);
                    continue;
                }
                self.enter_loop(start, l, &live, pre.get(&start), &mut headers);
            }
            let mut pc = start;
            loop {
                let Some(i) = code.ins.get(&pc).copied() else {
                    return Err(format!("no instruction at {pc}"));
                };
                self.pc = pc;
                if i.operands().is_none() {
                    self.bail("instruction left to the interpreter");
                } else {
                    self.step(&i, &mut pending, &headers, rank, &mut returns)?;
                }
                if self.vals.len() > 60_000 || self.blocks.len() > 20_000 {
                    return Err("too large".into());
                }
                if self.dead {
                    break;
                }
                pc = i.next;
                if code.rank.contains_key(&pc) {
                    self.go(pc, &mut pending, &headers, rank);
                    break;
                }
            }
        }
        Ok(returns)
    }
    /// The exit when a loop's first instruction jumps out on constant operands.
    fn zero_trip_exit(
        &self,
        start: usize,
        rank: usize,
        l: &code::Loop,
        code: &code::Code,
    ) -> Option<usize> {
        let ins = code.ins.get(&start)?;
        let outside = code
            .rank
            .get(&ins.to)
            .is_none_or(|&r| r < rank || r > l.last);
        if !outside {
            return None;
        }
        let reg = |r: usize| {
            if code.captured.has(r) {
                return None;
            }
            self.st.regs.get(r).copied()
        };
        let int = |r: usize| reg(r).and_then(|v| self.cint(v));
        match ins.op {
            Opcode::LtJmpFalse | Opcode::LeJmpFalse => {
                let (a, b) = (int(ins.a)?, int(ins.b)?);
                let le = ins.op == Opcode::LeJmpFalse;
                let holds = if le { a <= b } else { a < b };
                (!holds).then_some(ins.to)
            }
            Opcode::LtJmpFalseImm | Opcode::LeJmpFalseImm => {
                let (a, b) = (int(ins.a)?, ins.bx as i32);
                let le = ins.op == Opcode::LeJmpFalseImm;
                let holds = if le { a <= b } else { a < b };
                (!holds).then_some(ins.to)
            }
            Opcode::EqJmpFalse => (int(ins.a)? != int(ins.b)?).then_some(ins.to),
            Opcode::EqJmpFalseImm => (int(ins.a)? != ins.bx as i32).then_some(ins.to),
            Opcode::CmpJmp | Opcode::CmpImmJmp => {
                let a = int(ins.a)?;
                let b = if ins.op == Opcode::CmpImmJmp {
                    ins.bx as i32
                } else {
                    int(ins.b)?
                };
                let (test, when) = ins.test();
                let holds = match test {
                    CompareTest::StrictEq | CompareTest::LooseEq => a == b,
                    CompareTest::Lt => a < b,
                    CompareTest::Le => a <= b,
                    CompareTest::Gt => a > b,
                    CompareTest::Ge => a >= b,
                    CompareTest::Below => (a as u32) < (b as u32),
                    CompareTest::BelowOrEqual => (a as u32) <= (b as u32),
                    CompareTest::Above => (a as u32) > (b as u32),
                    CompareTest::AboveOrEqual => (a as u32) >= (b as u32),
                    CompareTest::SameType => true,
                };
                (holds == when).then_some(ins.to)
            }
            Opcode::JmpIfFalse => (!self.truth_of(&self.st, reg(ins.a)?)?).then_some(ins.to),
            Opcode::JmpIfTrue => self.truth_of(&self.st, reg(ins.a)?)?.then_some(ins.to),
            _ => None,
        }
    }
    pub(super) fn enter_loop(
        &mut self,
        start: usize,
        l: &code::Loop,
        live: &Regs,
        pre: Option<&BTreeMap<usize, u16>>,
        headers: &mut Headers,
    ) {
        self.pc = start;
        self.st.ckpt = None;
        // Virtual values live into a loop are made once, before its rounds, except read-only
        // small VirtualArrays (such as inlined `...rest`) that stay unallocated across the loop.
        let loop_read_only_arr = |v: V| -> bool {
            let Def::VirtualArray(elems, _) = &self.vals[v as usize].def else {
                return false;
            };
            if elems.is_empty()
                || elems.len() > 8
                || elems.iter().any(|&e| {
                    self.cbits(e) == Some(Value::EMPTY.to_bits())
                        || matches!(
                            self.vals[e as usize].def,
                            Def::Keys(_)
                                | Def::ForIn { .. }
                                | Def::VirtualArray(..)
                                | Def::VirtualSplit { .. }
                                | Def::VirtualObj { .. }
                                | Def::VirtualRegExp { .. }
                                | Def::VirtualClosure { .. }
                                | Def::VirtualBoundFn { .. }
                        )
                })
            {
                return false;
            }
            let frame = self.frames.last().expect("a frame");
            let code = &frame.code;
            let Some(&h_rank) = code.rank.get(&start) else {
                return false;
            };
            let regs: Vec<usize> = live
                .iter()
                .filter(|&r| r < self.st.regs.len() && self.st.regs[r] == v)
                .collect();
            if regs
                .iter()
                .any(|&r| l.assigned.has(r) || code.captured.has(r))
            {
                return false;
            }
            for &blk_pc in &code.order[h_rank..=l.last] {
                let mut pc = blk_pc;
                loop {
                    let Some(ins) = code.ins.get(&pc) else {
                        return false;
                    };
                    let Some((uses, _)) = ins.operands() else {
                        return false;
                    };
                    for &r in &regs {
                        if !uses.contains(&r) {
                            continue;
                        }
                        let site = self.site(ins.pc);
                        let ok = site.r & R_GENERAL == 0
                            && ((ins.op == Opcode::GetPropIc
                                && r == ins.b
                                && site.r & R_ENGINE == 0
                                && self.name_at(ins.c).as_deref() == Some("length"))
                                || (ins.op == Opcode::GetElem
                                    && r == ins.b
                                    && r != ins.c
                                    && site.b == T_INT));
                        if !ok {
                            return false;
                        }
                    }
                    if ins.flow() != Flow::Next || code.rank.contains_key(&ins.next) {
                        break;
                    }
                    pc = ins.next;
                }
            }
            true
        };
        let virtual_live = live.iter().any(|r| {
            r < self.st.regs.len()
                && matches!(
                    self.vals[self.st.regs[r] as usize].def,
                    Def::VirtualArray(..)
                        | Def::VirtualSplit { .. }
                        | Def::VirtualObj { .. }
                        | Def::VirtualRegExp { .. }
                        | Def::VirtualClosure { .. }
                        | Def::VirtualBoundFn { .. }
                )
        });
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
                ) && !loop_read_only_arr(v)
            })
            .collect();
        virtuals.sort_unstable();
        virtuals.dedup();
        for v in virtuals {
            self.make_real(v);
        }
        self.st.moved();
        // Pre-load read-only globals the header reads unconditionally, before its first branch.
        let mut names: Vec<Rc<str>> = Vec::new();
        {
            let frame = self.frames.last().expect("a frame");
            let code = &frame.code;
            let fun = self.cx.fun(frame.f);
            let mut pc = start;
            while let Some(ins) = code.ins.get(&pc) {
                if ins.op == Opcode::GetGlobalIc {
                    names.push(fun.atom_names[ins.bx].clone());
                    if names.len() >= 8 {
                        break;
                    }
                } else if !matches!(
                    ins.op,
                    Opcode::Mov
                        | Opcode::LoadConst
                        | Opcode::LoadSmi
                        | Opcode::LoadPrim
                        | Opcode::LoadPrims
                        | Opcode::GetUpval
                        | Opcode::StrictEq
                        | Opcode::Not
                        | Opcode::Neg
                        | Opcode::Lt
                        | Opcode::Le
                        | Opcode::Add
                        | Opcode::AddIntImm
                        | Opcode::AddWrap
                        | Opcode::Sub
                        | Opcode::Mul
                        | Opcode::MulImm
                        | Opcode::BitAnd
                        | Opcode::BitOr
                        | Opcode::BitXor
                        | Opcode::Shl
                        | Opcode::Shr
                        | Opcode::Ushr
                        | Opcode::BitAndImm
                        | Opcode::BitOrImm
                        | Opcode::BitXorImm
                        | Opcode::ShlImm
                        | Opcode::ShrImm
                        | Opcode::UshrImm
                ) {
                    break;
                }
                if ins.flow() != Flow::Next || code.rank.contains_key(&ins.next) {
                    break;
                }
                pc = ins.next;
            }
        }
        let save = self.pc;
        self.pc = start;
        let mut loaded: Vec<(Rc<str>, V)> = Vec::new();
        for name in &names {
            let (_, at, changes) = self.cx.global(name);
            if changes {
                continue;
            }
            if let Some(&v) = self.st.loads.get(&(GLOBAL, at)) {
                loaded.push((name.clone(), v));
                continue;
            }
            if let Some(v) = self.global(name) {
                loaded.push((name.clone(), v));
            }
            if self.dead {
                self.pc = save;
                return;
            }
        }
        let fnum = self.frames.last().map_or(0, |f| f.f);
        let impure = self.cx.impure.contains(&(fnum, start));
        let mut pure = !impure && l.effects && self.loop_is_pure(fnum, start);
        if pure && virtual_live {
            self.cx.impure.insert((fnum, start));
            self.retry = true;
            pure = false;
        }
        if pure {
            self.cx.impure.insert((fnum, start | PURE_MARK));
            let (loop_code, atom_names) = {
                let frame = self.frames.last().expect("a frame");
                (frame.code.clone(), self.cx.fun(frame.f).atom_names.clone())
            };
            let blocks: Vec<usize> = loop_code
                .rank
                .get(&start)
                .and_then(|&r| loop_code.order.get(r..=l.last))
                .unwrap_or(&[])
                .to_vec();
            self.preload_body_globals(&loop_code, &blocks, &atom_names, &mut loaded);
            if self.dead {
                self.pc = save;
                return;
            }
            self.preload_body_upvals(&loop_code, &blocks, &atom_names, &loaded);
            if self.dead {
                self.pc = save;
                return;
            }
        }
        self.pc = save;
        let effects = impure || (!pure && l.effects);
        let mut phis = Vec::new();
        let mut moves = Vec::new();
        for r in l
            .assigned
            .iter()
            .filter(|&r| live.has(r) && r < self.st.regs.len())
            .collect::<Vec<_>>()
        {
            if self.frames.last().is_some_and(|f| f.code.captured.has(r)) {
                continue;
            }
            // Values that a loop brings around are checked in the name of its first instruction.
            let general = self.site(start).r & R_GENERAL != 0;
            let t = pre.and_then(|p| p.get(&r)).copied().unwrap_or(T_ANY);
            let t = if general { T_ANY } else { t };
            let mut v = self.st.regs[r];
            let vt = self.ty(v);
            let (rep, ty) = match t {
                T_INT if vt & T_INT != 0 => (Rep::Int, T_INT),
                T_BOOL if vt == T_BOOL => (Rep::Bool, T_BOOL),
                _ if t & !T_NUM == 0 && t != 0 && vt & T_NUM != 0 => (Rep::F64, T_NUM),
                _ => (Rep::Tagged, T_ANY),
            };
            match rep {
                Rep::Int => v = self.int(v),
                Rep::F64 => v = self.number(v),
                _ => {}
            }
            if self.dead {
                return;
            }
            moves.push((r, rep, ty, v));
        }
        let mut bytes = Vec::new();
        let mut made = Vec::new();
        let mut real = Vec::new();
        for &(_, rep, _, v) in &moves {
            let v = self.move_value(v, &mut real);
            push_move(
                &self.vals,
                &mut self.locals,
                self.nparams,
                &self.st,
                v,
                rep,
                &mut made,
                &mut bytes,
            );
        }
        for &(r, rep, ty, _) in &moves {
            let phi = self.val(rep, ty, Def::Plain);
            phis.push((r, phi));
        }
        for &(_, phi) in phis.iter().rev() {
            bytes.push(0x21);
            uleb(&mut bytes, u64::from(self.vals[phi as usize].local));
        }
        let header = self.new_block();
        self.blocks[self.cur].term = Term::Jump(Edge {
            to: header,
            moves: bytes,
        });
        self.cur = header;
        for &(r, phi) in &phis {
            self.st.regs[r] = phi;
        }
        let win = self.win();
        // The loop can write any register to memory. That changes nothing only when memory has the
        // register's value already, and not what an inlined function left there.
        let homes = std::mem::take(&mut self.st.homes);
        self.st.homes = homes
            .into_iter()
            .filter(|&(h, v)| {
                self.register_at(h) == Some(v) && (h < win || !l.assigned.has((h - win) as usize))
            })
            .collect();
        let s = &mut self.st;
        s.ckpt = None;
        // A collection at the end of a round makes objects old.
        s.fresh.clear();
        if effects {
            s.moved();
            s.maps.clear();
            s.loads.clear();
            s.arrays.clear();
            s.typed.clear();
            s.canon.retain(|k, v| k == v);
            s.oks.clear();
            s.p = false;
            s.fp = false;
            s.pushed = 0;
            s.pcs.clear();
            s.flen = None;
        }
        headers.insert(start, (header, phis));
    }
    /// Pre-loads read-only globals that the body of a pure loop reads, before its header.
    fn preload_body_globals(
        &mut self,
        code: &Code,
        blocks: &[usize],
        atom_names: &[Rc<str>],
        loaded: &mut Vec<(Rc<str>, V)>,
    ) {
        let mut names: Vec<Rc<str>> = Vec::new();
        for &blk in blocks {
            let mut pc = blk;
            while let Some(i) = code.ins.get(&pc) {
                if i.op == Opcode::GetGlobalIc
                    && let Some(name) = atom_names.get(i.bx)
                    && !names.iter().any(|n| n == name)
                {
                    names.push(name.clone());
                }
                if i.flow() != Flow::Next || code.rank.contains_key(&i.next) {
                    break;
                }
                pc = i.next;
            }
        }
        for name in names {
            if loaded.len() >= 24 || loaded.iter().any(|(n, _)| n.as_ref() == name.as_ref()) {
                continue;
            }
            let (_, at, changes) = self.cx.global(&name);
            if changes {
                continue;
            }
            if let Some(&v) = self.st.loads.get(&(GLOBAL, at)) {
                loaded.push((name, v));
                continue;
            }
            if let Some(v) = self.global(&name) {
                loaded.push((name, v));
            }
            if self.dead {
                return;
            }
        }
    }
    /// Pre-loads the upvalues of one multi-closure target. True when compiling stops.
    fn preload_target_upvals(&mut self, g: usize, v: V) -> bool {
        let multi = self.cx.fun(g).profile.multi;
        let upvals: Vec<usize> = {
            let fg = self.cx.fun(g);
            fg.code.as_deref().map_or(Vec::new(), |cg| {
                let mut idx: Vec<usize> = cg
                    .ins
                    .values()
                    .filter(|x| x.op == Opcode::GetUpval)
                    .map(|x| x.bx)
                    .collect();
                idx.sort_unstable();
                idx.dedup();
                idx
            })
        };
        if !multi || self.st.instances.get(&v).is_some_and(|&h| h != g) {
            return false;
        }
        let _ = self.check_callee(v, &Callee::Fn(g), Expect::Any);
        if self.dead {
            return true;
        }
        for idx in upvals {
            let _ = self.preload_upval(g, v, idx);
        }
        false
    }
    /// Pre-loads upvalues that pure inlined callees called in a loop read from their closure.
    fn preload_body_upvals(
        &mut self,
        code: &Code,
        blocks: &[usize],
        atom_names: &[Rc<str>],
        loaded: &[(Rc<str>, V)],
    ) {
        for &blk in blocks {
            let mut origins: BTreeMap<usize, Rc<str>> = BTreeMap::new();
            let mut pc = blk;
            while let Some(&ins) = code.ins.get(&pc) {
                if matches!(
                    ins.op,
                    Opcode::Call | Opcode::CallMethodIc | Opcode::ApplyArguments
                ) {
                    let site = self.site(ins.pc);
                    let call_method = matches!(
                        (&site.targets[..], &site.inner[..]),
                        ([Target::Native(n)], [Target::Fn(_)])
                            if matches!(
                                self.cx.intrinsics.get(n),
                                Some(&Intrinsic::Call) | Some(&Intrinsic::Apply)
                            )
                    );
                    let closure_reg = match ins.op {
                        Opcode::ApplyArguments => Some(ins.a + 1),
                        Opcode::CallMethodIc if call_method => Some(ins.a + 1),
                        Opcode::Call if ins.has_receiver() && call_method => Some(ins.a + 1),
                        Opcode::Call if !ins.has_receiver() => Some(ins.a),
                        _ => None,
                    };
                    let target =
                        closure_reg
                            .and_then(|r| origins.get(&r).cloned())
                            .and_then(|name| {
                                let t = match (&site.targets[..], &site.inner[..]) {
                                    ([Target::Fn(t)], _)
                                        if !ins.has_receiver()
                                            && ins.op != Opcode::CallMethodIc =>
                                    {
                                        Target::Fn(*t)
                                    }
                                    ([Target::Native(n)], [Target::Fn(t)]) if call_method => {
                                        Target::Fn(*t)
                                    }
                                    _ => return None,
                                };
                                let g = self.cx.target_fn(t)?;
                                let v = loaded
                                    .iter()
                                    .find(|(n, _)| n.as_ref() == name.as_ref())
                                    .map(|&(_, v)| v)?;
                                Some((g, v))
                            });
                    if let Some((g, v)) = target
                        && self.preload_target_upvals(g, v)
                    {
                        return;
                    }
                }
                if ins.op == Opcode::GetGlobalIc {
                    if let Some(name) = atom_names.get(ins.bx) {
                        origins.insert(ins.a, name.clone());
                    }
                } else if let Some((_, defs)) = ins.operands() {
                    for d in defs {
                        origins.remove(&d);
                    }
                }
                if ins.flow() != Flow::Next || code.rank.contains_key(&ins.next) {
                    break;
                }
                pc = ins.next;
            }
        }
    }
    /// Whether a value on an edge is a virtual container that the edge must materialize.
    fn edge_virtual(&self, v: V) -> bool {
        match &self.vals[v as usize].def {
            Def::VirtualObj { .. }
            | Def::VirtualSplit { .. }
            | Def::VirtualRegExp { .. }
            | Def::VirtualClosure { .. }
            | Def::VirtualBoundFn { .. } => true,
            Def::VirtualArray(e, _) => self.cx.opt.alloc && e.is_empty(),
            _ => false,
        }
    }
    /// The value to move: a virtual container is materialized here, once for its edge.
    fn move_value(&mut self, v: V, built: &mut Vec<(V, V)>) -> V {
        if !self.edge_virtual(v) {
            return v;
        }
        if let Some(&(_, w)) = built.iter().find(|&&(x, _)| x == v) {
            return w;
        }
        let w = self.make_real(v);
        built.push((v, w));
        w
    }
    /// `move_value` for the moves of an edge that leaves a block other than the current one.
    fn move_value_in(&mut self, from: usize, st: &mut State, v: V, built: &mut Vec<(V, V)>) -> V {
        if !self.edge_virtual(v) {
            return v;
        }
        if let Some(&(_, w)) = built.iter().find(|&&(x, _)| x == v) {
            return w;
        }
        let cur = std::mem::replace(&mut self.cur, from);
        let previous = std::mem::replace(&mut self.st, std::mem::take(st));
        let w = self.make_real(v);
        *st = std::mem::replace(&mut self.st, previous);
        self.cur = cur;
        built.push((v, w));
        w
    }

    /// Types of registers at loop headers, assuming that operations keep producing what visit 1
    /// saw.
    pub(super) fn loop_types(
        &self,
        f: usize,
        code: &Code,
    ) -> BTreeMap<usize, BTreeMap<usize, u16>> {
        if code.loops.is_empty() {
            return BTreeMap::new();
        }
        let fun = self.cx.fun(f);
        let n = usize::from(fun.body.max_regs).min(256);
        let params = usize::from(fun.body.param_count);
        let mut first = vec![T_UNDEF; n];
        for (r, t) in first.iter_mut().enumerate().take(params + 1) {
            *t = if self.frames.len() > 1 || r > 0 {
                self.st.regs.get(r).map_or(T_ANY, |&v| self.ty(v))
            } else {
                T_ANY
            };
        }
        let mut at: BTreeMap<usize, Vec<u16>> = BTreeMap::from([(0, first)]);
        let none = Site::default();
        for _ in 0..12 {
            let mut changed = false;
            for &start in &code.order {
                let Some(mut s) = at.get(&start).cloned() else {
                    continue;
                };
                // Joins drop dead registers to `undefined`, so loop types must include that.
                let live_in = code.live_at(start);
                for (r, slot) in s.iter_mut().enumerate() {
                    if !live_in.has(r) {
                        *slot |= T_UNDEF;
                    }
                }
                let mut pc = start;
                while let Some(i) = code.ins.get(&pc) {
                    let site = fun.profile.sites.get(&(pc as u32));
                    let seen = site.unwrap_or(&none);
                    let t = result_type(&fun, i, seen, &s);
                    if let Some(a) = i.clobbers_above() {
                        s.iter_mut().skip(a).for_each(|slot| *slot |= T_UNDEF);
                    }
                    let (_, defs) = i.operands().unwrap_or_default();
                    for d in defs.into_iter().filter(|&d| d < n && site.is_some()) {
                        s[d] = t;
                    }
                    // The register with an index takes a step or keeps a non-object key.
                    let index = match i.op {
                        Opcode::GetElemAt | Opcode::GetElemRef if i.c != i.a => Some(i.c),
                        Opcode::SetElemAt => Some(i.b),
                        _ => None,
                    };
                    if let Some(r) = index.filter(|&r| r < n && seen.b == T_INT) {
                        s[r] = T_INT;
                    }
                    let mut flow = |to: usize, s: &Vec<u16>| {
                        if fun.profile.sites.contains_key(&(to as u32)) {
                            changed |= widen(&mut at, to, s);
                        }
                    };
                    match i.flow() {
                        Flow::Next if code.rank.contains_key(&i.next) => {
                            flow(i.next, &s);
                            break;
                        }
                        Flow::Next => pc = i.next,
                        Flow::Jump => {
                            flow(i.to, &s);
                            break;
                        }
                        Flow::Branch => {
                            flow(i.to, &s);
                            flow(i.next, &s);
                            break;
                        }
                        Flow::Table => {
                            code.tables[&pc].iter().for_each(|&to| flow(to, &s));
                            break;
                        }
                        Flow::Stop | Flow::Unknown => break,
                    }
                }
            }
            if !changed {
                break;
            }
        }
        code.loops
            .keys()
            .filter_map(|h| {
                at.get(h)
                    .map(|s| (*h, s.iter().copied().enumerate().collect()))
            })
            .collect()
    }
}

/// Whether compiled code for an instruction can neither allocate nor call.
fn quiet_ins(i: &Ins, site: Option<&Site>) -> bool {
    match i.op {
        Opcode::Mov
        | Opcode::LoadConst
        | Opcode::LoadSmi
        | Opcode::LoadPrim
        | Opcode::LoadPrims
        | Opcode::Add
        | Opcode::Sub
        | Opcode::Mul
        | Opcode::Div
        | Opcode::Mod
        | Opcode::AddIntImm
        | Opcode::BitAnd
        | Opcode::BitOr
        | Opcode::BitXor
        | Opcode::Shl
        | Opcode::Shr
        | Opcode::Ushr
        | Opcode::Neg
        | Opcode::Not
        | Opcode::Lt
        | Opcode::Le
        | Opcode::Jmp
        | Opcode::JmpIfFalse
        | Opcode::JmpIfTrue
        | Opcode::LtJmpFalse
        | Opcode::LeJmpFalse
        | Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::GetUpval
        | Opcode::Return
        | Opcode::BitAndImm
        | Opcode::BitOrImm
        | Opcode::BitXorImm
        | Opcode::ShlImm
        | Opcode::ShrImm
        | Opcode::UshrImm
        | Opcode::MulImm
        | Opcode::BinaryConst
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumeric
        | Opcode::UpdateNumericJmp
        | Opcode::StepLtJmp
        | Opcode::AddWrap
        | Opcode::CmpPrimJmp => true,
        Opcode::StrictEq | Opcode::EqJmpFalse | Opcode::EqJmpFalseImm => {
            site.is_some_and(|s| s.a & (T_STR | T_BIG) == 0 && s.b & (T_STR | T_BIG) == 0)
        }
        Opcode::CmpJmp | Opcode::CmpImmJmp | Opcode::CmpConstJmp => {
            site.is_some_and(|s| s.a & (T_STR | T_BIG) == 0 && s.b & (T_STR | T_BIG) == 0)
        }
        Opcode::Switch => site.is_some_and(|s| s.a == T_INT),
        Opcode::GetPropIc => site.is_some_and(|s| {
            s.a == T_OBJ
                && s.r & R_ENGINE == 0
                && !s.many
                && !s.maps.is_empty()
                && s.maps.iter().all(|m| meta_kind(*m) == 1 && m.0 != 1)
        }),
        Opcode::GetElem | Opcode::GetElemRef | Opcode::GetElemAt => site.is_some_and(|s| {
            s.a == T_OBJ
                && s.b == T_INT
                && s.r & R_ENGINE == 0
                && !s.many
                && !s.maps.is_empty()
                && !s.targets.is_empty()
                && ((s.maps.iter().all(|m| meta_kind(*m) == 2 && m.0 != 1)
                    && s.targets
                        .iter()
                        .all(|t| ArrayKind::from_target(t).is_some()))
                    || (s.targets.len() == 1
                        && s.maps.iter().all(|m| meta_kind(*m) == 19 && m.0 != 1)
                        && TypedKind::from_target(&s.targets[0]).is_some()))
        }),
        Opcode::SetElem | Opcode::SetElemAt | Opcode::GetGlobalIc => true,
        Opcode::Ext => {
            i.is(ExtOp::TypeOf)
                || i.is(ExtOp::GetArgument)
                || i.is(ExtOp::CheckTdz)
                || (i.is(ExtOp::Pow)
                    && site.is_some_and(|s| s.a != 0 && s.b != 0 && (s.a | s.b) & !T_NUM == 0))
        }
        _ => false,
    }
}

/// Adds the types that reach a block. True when that changed something.
fn widen(at: &mut BTreeMap<usize, Vec<u16>>, to: usize, s: &[u16]) -> bool {
    let new: Vec<u16> = match at.get(&to) {
        Some(old) => old.iter().zip(s).map(|(a, b)| a | b).collect(),
        None => s.to_vec(),
    };
    if at.get(&to) == Some(&new) {
        return false;
    }
    at.insert(to, new);
    true
}

/// What the result of an instruction can be, given what visit 1 saw there.
#[allow(unreachable_patterns, reason = "see `code::flow_of`")]
fn result_type(fun: &Fun, i: &Ins, seen: &Site, s: &[u16]) -> u16 {
    let num = |a: u16, b: u16| {
        if (a | b) & !T_INT == 0 && seen.r & R_OVERFLOW == 0 {
            T_INT
        } else if (a | b) & !T_NUM == 0 {
            T_NUM
        } else {
            T_ANY
        }
    };
    match i.op {
        Opcode::Mov => s.get(i.bx).copied().unwrap_or(T_ANY),
        Opcode::LoadSmi => T_INT,
        Opcode::LoadConst => type_of(fun.body.consts[i.bx]),
        Opcode::LoadPrim => [T_UNDEF, T_NULL, T_BOOL, T_BOOL, T_EMPTY, T_ANY][i.bx.min(5)],
        // `Mod` only returns an integer on the path compiled code guards for.
        Opcode::Add | Opcode::Sub | Opcode::Mul | Opcode::Mod if seen.n > 0 => num(seen.a, seen.b),
        Opcode::Neg if seen.n > 0 => num(seen.a, T_INT),
        Opcode::AddIntImm
        | Opcode::UpdateNumeric
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumericJmp
        | Opcode::StepLtJmp
        | Opcode::MulImm
            if seen.n > 0 =>
        {
            num(seen.a, T_INT)
        }
        Opcode::BinaryConst if seen.n > 0 => {
            match BinaryConstOp::from_u8(i.c as u8 & !BINARY_CONST_LEFT) {
                Some(
                    BinaryConstOp::Add
                    | BinaryConstOp::Sub
                    | BinaryConstOp::NumericSub
                    | BinaryConstOp::Mul,
                ) => num(seen.a, seen.b),
                Some(BinaryConstOp::Mod) => num(seen.a, seen.b),
                Some(BinaryConstOp::Div) if (seen.a | seen.b) & !T_NUM == 0 => T_NUM,
                Some(BinaryConstOp::Ushr) => num(seen.a, seen.b),
                Some(
                    BinaryConstOp::StrictEq
                    | BinaryConstOp::Lt
                    | BinaryConstOp::Le
                    | BinaryConstOp::Eq
                    | BinaryConstOp::NotEq
                    | BinaryConstOp::StrictNotEq
                    | BinaryConstOp::Gt
                    | BinaryConstOp::Ge,
                ) => T_BOOL,
                Some(
                    BinaryConstOp::BitAnd
                    | BinaryConstOp::BitOr
                    | BinaryConstOp::BitXor
                    | BinaryConstOp::Shl
                    | BinaryConstOp::Shr,
                ) if (seen.a | seen.b) & !T_NUM == 0 => T_INT,
                _ => T_ANY,
            }
        }
        Opcode::Div if seen.n > 0 && (seen.a | seen.b) & !T_NUM == 0 => T_NUM,
        Opcode::Ext
            if seen.n > 0
                && i.is(ExtOp::Pow)
                && seen.a != 0
                && seen.b != 0
                && (seen.a | seen.b) & !T_NUM == 0 =>
        {
            T_NUM
        }
        Opcode::BitAnd | Opcode::BitOr | Opcode::BitXor | Opcode::Shl | Opcode::Shr
            if seen.n > 0 && (seen.a | seen.b) & !T_NUM == 0 =>
        {
            T_INT
        }
        Opcode::Ushr if seen.n > 0 => num(seen.a, seen.b),
        Opcode::BitAndImm
        | Opcode::BitOrImm
        | Opcode::BitXorImm
        | Opcode::ShlImm
        | Opcode::ShrImm
            if seen.n > 0 && seen.a & !T_NUM == 0 =>
        {
            T_INT
        }
        Opcode::UshrImm if seen.n > 0 => num(seen.a, T_INT),
        Opcode::Not | Opcode::StrictEq => T_BOOL,
        Opcode::LoadPrims if i.c == 0 => T_UNDEF,
        Opcode::LoadPrims => T_EMPTY,
        Opcode::AddWrap if seen.n > 0 && (seen.a | seen.b) & !T_NUM == 0 => T_INT,
        Opcode::GetElemAt if ElemIndex::from_word(i.payload).value_to_int() => T_NUM,
        Opcode::GetElem | Opcode::GetElemRef | Opcode::GetElemAt
            if seen.r & R_OUT == 0
                && !seen.many
                && seen.a == T_OBJ
                && seen.b == T_INT
                && !seen.maps.is_empty()
                && seen.maps.iter().all(|m| meta_kind(*m) == 2 && m.0 != 1) =>
        {
            match seen.targets[..] {
                [Target::Native(0)] => T_INT,
                [Target::Native(1)]
                | [Target::Native(0), Target::Native(1)]
                | [Target::Native(1), Target::Native(0)] => T_NUM,
                _ => T_ANY,
            }
        }
        Opcode::GetElem | Opcode::GetElemRef | Opcode::GetElemAt
            if seen.r & R_OUT == 0
                && !seen.many
                && seen.a == T_OBJ
                && seen.b == T_INT
                && !seen.maps.is_empty()
                && seen.maps.iter().all(|m| meta_kind(*m) == 19 && m.0 != 1)
                && !seen.targets.is_empty()
                && seen
                    .targets
                    .iter()
                    .all(|t| TypedKind::from_target(t).is_some()) =>
        {
            if seen
                .targets
                .iter()
                .all(|t| TypedKind::from_target(t).is_some_and(TypedKind::is_int))
            {
                T_INT
            } else {
                T_NUM
            }
        }
        _ => T_ANY,
    }
}

/// Appends `(phi, v)` for each value to its predecessor's move list.
fn push_phi_moves(moves: &mut [Vec<(V, V)>], phi: V, vs: &[V]) {
    for (m, &v) in moves.iter_mut().zip(vs) {
        m.push((phi, v));
    }
}

pub(super) fn join<K: Ord + Copy, T: Clone>(
    states: &[&State],
    of: impl Fn(&State) -> &BTreeMap<K, T>,
    both: impl Fn(&T, &T) -> Option<T>,
) -> BTreeMap<K, T> {
    let mut out = of(states[0]).clone();
    for s in &states[1..] {
        let m = of(s);
        out = out
            .into_iter()
            .filter_map(|(k, a)| m.get(&k).and_then(|b| both(&a, b)).map(|t| (k, t)))
            .collect();
    }
    out
}

/// Pushes a move, making each virtual array once for all moves that share it.
#[allow(clippy::too_many_arguments)]
fn push_move(
    vals: &[Val],
    locals: &mut Vec<u8>,
    nparams: u32,
    st: &State,
    v: V,
    rep: Rep,
    made: &mut Vec<(V, u32)>,
    out: &mut Vec<u8>,
) {
    if matches!(
        vals[v as usize].def,
        Def::VirtualArray(..)
            | Def::VirtualSplit { .. }
            | Def::VirtualObj { .. }
            | Def::VirtualRegExp { .. }
            | Def::VirtualClosure { .. }
            | Def::VirtualBoundFn { .. }
    ) {
        let known = made.iter().find(|m| m.0 == v).map(|m| m.1);
        if let Some(l) = known {
            out.push(0x20);
            uleb(out, u64::from(l));
        } else {
            let l = nparams + locals.len() as u32;
            locals.push(I64);
            push_into(vals, st, v, Rep::Tagged, out);
            out.push(0x22);
            uleb(out, u64::from(l));
            made.push((v, l));
        }
        if rep != Rep::Tagged {
            out.push(0xA7);
        }
        return;
    }
    push_into(vals, st, v, rep, out);
}

pub(super) fn push_into(vals: &[Val], st: &State, v: V, rep: Rep, out: &mut Vec<u8>) {
    let val = &vals[v as usize];
    let ty = st.ty.get(&v).copied().unwrap_or(val.ty);
    let get = |out: &mut Vec<u8>| {
        out.push(0x20);
        uleb(out, u64::from(val.local));
    };
    let i64c = |out: &mut Vec<u8>, b: u64| {
        out.push(0x42);
        sleb(out, b as i64);
    };
    let i32c = |out: &mut Vec<u8>, b: i32| {
        out.push(0x41);
        sleb(out, i64::from(b));
    };
    let f64c = |out: &mut Vec<u8>, b: f64| {
        out.push(0x44);
        out.extend_from_slice(&b.to_le_bytes());
    };
    match &val.def {
        Def::Const(b) => {
            let c = Value::from_bits(*b);
            match rep {
                Rep::Tagged => i64c(out, *b),
                Rep::Int => i32c(out, c.as_i32().unwrap_or(0)),
                Rep::Bool => i32c(out, i32::from(c == Value::TRUE)),
                Rep::F64 => f64c(out, c.as_f64().unwrap_or(f64::NAN)),
                Rep::Obj => i32c(out, 0),
            }
            return;
        }
        Def::Str(addr, _) => {
            i32c(out, 0);
            out.extend([0x29, 3]);
            uleb(out, u64::from(*addr));
            return;
        }
        Def::ForIn { obj, rec, at } => {
            out.push(0x20);
            uleb(out, u64::from(*rec));
            push_into(vals, st, *obj, Rep::Tagged, out);
            out.push(0x20);
            uleb(out, u64::from(*at));
            out.push(0x10);
            uleb(out, u64::from(helper("h_forin_make")));
            if rep != Rep::Tagged {
                out.push(0xA7);
            }
            return;
        }
        Def::Keys(rec) => {
            out.push(0x20);
            uleb(out, u64::from(*rec));
            out.push(0x10);
            uleb(out, u64::from(helper("h_keys_make")));
            if rep != Rep::Tagged {
                out.push(0xA7);
            }
            return;
        }
        Def::VirtualSplit { text, sep } => {
            push_into(vals, st, *text, Rep::Tagged, out);
            push_into(vals, st, *sep, Rep::Tagged, out);
            out.push(0x10);
            uleb(out, u64::from(helper("h_str_split")));
            if rep != Rep::Tagged {
                out.push(0xA7);
            }
            return;
        }
        Def::VirtualMatchCap { val, .. } => {
            // Spilled to the interpreter: null when no match, else the capture value.
            i64c(out, Value::NULL.to_bits());
            push_into(vals, st, *val, Rep::Tagged, out);
            push_into(vals, st, *val, Rep::Tagged, out);
            i64c(out, Value::EMPTY.to_bits());
            out.push(0x51);
            out.push(0x1B);
            match rep {
                Rep::Tagged => {}
                Rep::Int | Rep::Bool | Rep::Obj => out.push(0xA7),
                Rep::F64 => out.push(0xBF),
            }
            return;
        }
        Def::VirtualArray(elems, cell) => {
            if elems.is_empty() {
                i32c(out, 0);
                i32c(out, 0);
            } else {
                for (k, &ev) in elems.iter().enumerate() {
                    i32c(out, (*cell + 8 * k as u32) as i32);
                    push_into(vals, st, ev, Rep::Tagged, out);
                    out.extend([0x37, 3, 0]);
                }
                i32c(out, *cell as i32);
                i32c(out, elems.len() as i32);
            }
            out.push(0x10);
            uleb(out, u64::from(helper("h_array_mem")));
            if rep != Rep::Tagged {
                out.push(0xA7);
            }
            return;
        }
        Def::VirtualRegExp { pat, flags, .. } => {
            out.push(0x20);
            uleb(out, u64::from(val.local));
            i32c(out, i32::from(*pat));
            i32c(out, i32::from(*flags));
            out.push(0x10);
            uleb(out, u64::from(helper("h_new_regexp")));
            if rep != Rep::Tagged {
                out.push(0xA7);
            }
            return;
        }
        Def::VirtualObj {
            class,
            shape,
            proto,
            props,
            cell,
        } => {
            if !props.is_empty() {
                for (k, (_, ev)) in props.iter().enumerate() {
                    i32c(out, (*cell + 8 * k as u32) as i32);
                    push_into(vals, st, *ev, Rep::Tagged, out);
                    out.extend([0x37, 3, 0]);
                }
            }
            i32c(out, i32::from(*class));
            i32c(out, *shape as i32);
            i32c(out, *proto as i32);
            i32c(out, if props.is_empty() { 0 } else { *cell as i32 });
            i32c(out, props.len() as i32);
            out.push(0x10);
            uleb(out, u64::from(helper("h_obj_mem")));
            if rep != Rep::Tagged {
                out.push(0xA7);
            }
            return;
        }
        Def::VirtualClosure {
            child_index,
            parent_cl,
            ups,
            ..
        } => {
            let cell = val.local;
            for (k, uv) in ups.iter().enumerate() {
                let Some(uv) = *uv else { continue };
                i32c(out, (cell + 8 * k as u32) as i32);
                push_into(vals, st, uv, Rep::Tagged, out);
                out.extend([0x37, 3, 0]);
            }
            out.push(0x20);
            uleb(out, u64::from(*parent_cl));
            i32c(out, i32::from(*child_index));
            i32c(out, cell as i32);
            i32c(out, ups.len() as i32);
            out.push(0x10);
            uleb(out, u64::from(helper("h_new_closure_vals")));
            if rep != Rep::Tagged {
                out.push(0xA7);
            }
            return;
        }
        Def::VirtualBoundFn {
            target,
            this_arg,
            args,
        } => {
            let cell = val.local;
            for (k, &a) in args.iter().enumerate() {
                i32c(out, (cell + 8 * k as u32) as i32);
                push_into(vals, st, a, Rep::Tagged, out);
                out.extend([0x37, 3, 0]);
            }
            push_into(vals, st, *target, Rep::Tagged, out);
            push_into(vals, st, *this_arg, Rep::Tagged, out);
            i32c(out, cell as i32);
            i32c(out, args.len() as i32);
            out.push(0x10);
            uleb(out, u64::from(helper("h_bind_fn")));
            if rep != Rep::Tagged {
                out.push(0xA7);
            }
            return;
        }
        Def::TypeOf(x) => {
            if matches!(
                vals[*x as usize].def,
                Def::VirtualObj { .. } | Def::VirtualRegExp { .. }
            ) {
                i32c(out, 0);
                out.extend([0x28, 2]);
                uleb(out, u64::from(area() + AREA_OBJECT_PROTO));
                out.push(0xAD);
                i64c(out, TAG_OBJECT);
                out.push(0x84);
            } else {
                push_into(vals, st, *x, Rep::Tagged, out);
            }
            out.push(0x10);
            uleb(out, u64::from(helper("h_typeof")));
            return;
        }
        _ => {}
    }
    match (val.rep, rep) {
        (a, b) if a == b => get(out),
        (Rep::Int, Rep::Tagged) => {
            get(out);
            out.push(0xAD);
            i64c(out, TAG_INT32);
            out.push(0x84);
        }
        (Rep::Bool, Rep::Tagged) => {
            get(out);
            out.push(0xAD);
            i64c(out, Value::FALSE.to_bits());
            out.push(0x84);
        }
        (Rep::Obj, Rep::Tagged) => {
            get(out);
            out.push(0xAD);
            i64c(out, TAG_OBJECT);
            out.push(0x84);
        }
        (Rep::F64, Rep::Tagged) => {
            // A whole number becomes an integer as in the interpreter, except -0. Any NaN becomes
            // the one that is not a tag.
            get(out);
            out.extend([0xFC, 0x02, 0xAD]);
            i64c(out, TAG_INT32);
            out.push(0x84);
            get(out);
            f64c(out, f64::NAN);
            get(out);
            get(out);
            out.extend([0x61, 0x1B, 0xBD]);
            get(out);
            out.extend([0xFC, 0x02, 0xB7, 0xBD]);
            get(out);
            out.extend([0xBD, 0x51, 0x1B]);
        }
        (Rep::Int, Rep::F64) => {
            get(out);
            out.push(0xB7);
        }
        (Rep::Tagged, Rep::Int | Rep::Bool | Rep::Obj) => {
            get(out);
            out.push(0xA7);
        }
        (Rep::Tagged, Rep::F64) => {
            if ty == T_INT {
                get(out);
                out.extend([0xA7, 0xB7]);
            } else if ty == T_F64 {
                get(out);
                out.push(0xBF);
            } else {
                get(out);
                i64c(out, TAG_INT32);
                out.extend([0x5A, 0x04, F64]);
                get(out);
                out.extend([0xA7, 0xB7, 0x05]);
                get(out);
                out.extend([0xBF, 0x0B]);
            }
        }
        (Rep::F64, Rep::Int) => {
            get(out);
            out.extend([0xFC, 0x02]);
        }
        (a, b) => panic!("no conversion from {a:?} to {b:?}"),
    }
}
