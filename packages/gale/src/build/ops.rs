// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What each instruction becomes.
use super::*;
use crate::rt::{GLOBAL_BARE, GLOBAL_WATCHED};

impl B<'_, '_> {
    pub(super) fn step(
        &mut self,
        i: &Ins,
        pending: &mut Waiting,
        headers: &Headers,
        rank: usize,
        returns: &mut Vec<Pending>,
    ) -> Res<()> {
        // The same goes for an instruction whose result is such a list, see `comes_back`.
        let keys = matches!(
            self.callee(&self.site(i.pc).targets),
            Some((Callee::Native(Intrinsic::ObjectKeys), _))
        );
        let match_cap = matches!(
            self.callee(&self.site(i.pc).targets),
            Some((
                Callee::Native(Intrinsic::RegExpExec | Intrinsic::StrMatch),
                _
            ))
        ) && self.result_used_only_for_cap(i, i.a).is_some();
        let names = keys || match_cap || i.is(ExtOp::ForInStart);
        let arguments = i.is(ExtOp::GetArgument) || i.is(ExtOp::GetArgumentsLength);
        let can = i.flow() == Flow::Next && engine::can_run(i.op) && !names && !arguments;
        let outer = std::mem::replace(&mut self.slow, can.then(Slow::default));
        self.fast_step(i, pending, headers, rank, returns)?;
        let slow = std::mem::replace(&mut self.slow, outer);
        let Some(slow) = slow.filter(|s| !s.from.is_empty()) else {
            return Ok(());
        };
        // The engine does what the guess did not fit, and both ways join.
        let fast = (!self.dead).then(|| (self.st.clone(), self.cur, 0));
        let f = self.frames.last().expect("a frame");
        let (before, after) = (f.live_at(i.pc), f.live_at(i.next));
        self.merge(slow.from, &before);
        self.get(slow.guard);
        self.call("h_failed");
        self.guessed = false;
        self.general(i, pending, headers, rank);
        self.guessed = true;
        if let Some(fast) = fast {
            self.blocks[self.cur].term = Term::Jump(Edge::default());
            self.blocks[fast.1].term = Term::Jump(Edge::default());
            let slow = (self.st.clone(), self.cur, 0);
            self.merge(vec![fast, slow], &after);
        }
        Ok(())
    }
    #[allow(unreachable_patterns, reason = "see `code::flow_of`")]
    fn fast_step(
        &mut self,
        i: &Ins,
        pending: &mut Waiting,
        headers: &Headers,
        rank: usize,
        returns: &mut Vec<Pending>,
    ) -> Res<()> {
        let site = self.site(i.pc);
        let f = self.frames.last().expect("a frame").f;
        self.real_operands(i);
        let cap_elem =
            matches!(i.op, Opcode::GetElem | Opcode::GetElemRef)
                && self.st.regs.get(i.b).is_some_and(|&v| {
                    matches!(self.vals[v as usize].def, Def::VirtualMatchCap { .. })
                });
        if site.r & R_GENERAL != 0
            && engine::can_run(i.op)
            && i.op != Opcode::StepLtJmp
            && !i.is(ExtOp::GetArgument)
            && !cap_elem
        {
            self.general(i, pending, headers, rank);
            self.forget();
            return Ok(());
        }
        match i.op {
            Opcode::Mov => {
                let v = self.reg(i.bx);
                self.set_reg(i.a, v);
            }
            Opcode::LoadConst => {
                let v = self.constant(f, i.bx);
                self.set_reg(i.a, v);
            }
            Opcode::LoadSmi => {
                let v = self.konst(Value::from_i32(i32::from(i.bx as u16 as i16)).to_bits());
                self.set_reg(i.a, v);
            }
            Opcode::LoadPrim => {
                let v = match i.bx {
                    1 => self.konst(Value::NULL.to_bits()),
                    2 => self.konst(Value::FALSE.to_bits()),
                    3 => self.konst(Value::TRUE.to_bits()),
                    4 => self.konst(Value::EMPTY.to_bits()),
                    5 => self.reg(0),
                    _ => self.undef,
                };
                self.set_reg(i.a, v);
            }
            Opcode::LoadPrims => {
                let v = if i.c == PrimKind::Empty as usize {
                    self.konst(Value::EMPTY.to_bits())
                } else {
                    self.undef
                };
                (i.a..i.a + i.b).for_each(|r| self.set_reg(r, v));
            }
            Opcode::AddWrap => self.add_wrap(i, &site),
            Opcode::Add => {
                if !self.concat3(i, &site) {
                    self.arith_regs(i, Arith::Add, &site);
                }
            }
            Opcode::Sub => self.arith_regs(i, Arith::Sub, &site),
            Opcode::Mul => self.arith_regs(i, Arith::Mul, &site),
            Opcode::Div => self.arith_regs(i, Arith::Div, &site),
            Opcode::Mod => self.arith_regs(i, Arith::Mod, &site),
            Opcode::AddIntImm
            | Opcode::UpdateNumeric
            | Opcode::AddIntImmJmp
            | Opcode::UpdateNumericJmp
            | Opcode::MulImm => {
                let l = self.reg(i.b);
                let imm = if i.op == Opcode::MulImm {
                    i.c as i32
                } else {
                    i32::from(decode_imm8(i.word))
                };
                let r = self.konst(Value::from_i32(imm).to_bits());
                let updates = matches!(i.op, Opcode::UpdateNumeric | Opcode::UpdateNumericJmp);
                let jumps = matches!(i.op, Opcode::AddIntImmJmp | Opcode::UpdateNumericJmp);
                let numeric = site.a & !T_NUM == 0 && site.a != 0;
                if !numeric && jumps {
                    self.bail("loop counter is not a number");
                } else if !numeric && updates {
                    self.slow_op(i);
                } else if imm == 0 && updates {
                    self.set_reg(i.a, l);
                } else {
                    self.arith(
                        i,
                        if i.op == Opcode::MulImm {
                            Arith::Mul
                        } else {
                            Arith::Add
                        },
                        l,
                        r,
                        &site,
                    );
                }
                if jumps && !self.dead {
                    self.go(i.to, pending, headers, rank);
                }
            }
            Opcode::StepLtJmp => {
                let a = self.reg(i.a);
                let b = self.reg(i.b);
                let a = self.int(a);
                let b = if self.dead { a } else { self.int(b) };
                if !self.dead {
                    self.push(a, Rep::Int);
                    self.i32c(i32::MAX);
                    self.e(&[0x46]);
                    self.guard("loop counter overflow");
                    self.push(a, Rep::Int);
                    self.i32c(1);
                    self.e(&[0x6A]);
                    let next = self.take(Rep::Int, T_INT);
                    let cmp = Site {
                        a: T_INT,
                        b: T_INT,
                        ..site.clone()
                    };
                    if self.less(next, b, false, &cmp) {
                        self.set_reg(i.a, next);
                        self.fork(i.to, i.next, None, pending, headers, rank);
                    } else if !self.dead {
                        self.fork_slow(i, pending, headers, rank);
                    }
                }
            }
            Opcode::BitAnd => self.bit_regs(i, Bit::And, &site),
            Opcode::BitOr => self.bit_regs(i, Bit::Or, &site),
            Opcode::BitXor => self.bit_regs(i, Bit::Xor, &site),
            Opcode::Shl => self.bit_regs(i, Bit::Shl, &site),
            Opcode::Shr => self.bit_regs(i, Bit::Shr, &site),
            Opcode::Ushr => self.bit_regs(i, Bit::Ushr, &site),
            Opcode::BitAndImm => self.bit_imm(i, Bit::And, site),
            Opcode::BitOrImm => self.bit_imm(i, Bit::Or, site),
            Opcode::BitXorImm => self.bit_imm(i, Bit::Xor, site),
            Opcode::ShlImm => self.bit_imm(i, Bit::Shl, site),
            Opcode::ShrImm => self.bit_imm(i, Bit::Shr, site),
            Opcode::UshrImm => self.bit_imm(i, Bit::Ushr, site),
            Opcode::Neg => self.negate(i, &site),
            Opcode::Not => {
                let v = self.reg(i.bx);
                if let Some(t) = self.truth_of(&self.st.clone(), v) {
                    let c = self.konst(if t { Value::FALSE } else { Value::TRUE }.to_bits());
                    self.set_reg(i.a, c);
                } else {
                    self.truthy(v);
                    self.e(&[0x45]);
                    let n = self.take(Rep::Bool, T_BOOL);
                    // `!x` proves the opposite about whatever `x` was made of.
                    self.vals[n as usize].def = match self.vals[v as usize].def.clone() {
                        Def::Same(a, b, neg) => Def::Same(a, b, !neg),
                        Def::IsType(a, m, c, neg) => Def::IsType(a, m, c, !neg),
                        _ => Def::Plain,
                    };
                    self.set_reg(i.a, n);
                }
            }
            Opcode::StrictEq => {
                let (l, r) = (self.reg(i.b), self.reg(i.c));
                let v = self.same(l, r, false, &site);
                self.set_reg(i.a, v);
            }
            Opcode::Lt | Opcode::Le => {
                let (l, r) = (self.reg(i.b), self.reg(i.c));
                if self.less(l, r, i.op == Opcode::Le, &site) {
                    let v = self.take(Rep::Bool, T_BOOL);
                    self.set_reg(i.a, v);
                } else if !self.dead {
                    self.slow_op(i);
                }
            }
            Opcode::Jmp => self.go(i.to, pending, headers, rank),
            Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
                let v = self.reg(i.a);
                let (yes, no) = if i.op == Opcode::JmpIfTrue {
                    (i.to, i.next)
                } else {
                    (i.next, i.to)
                };
                match self.truth_of(&self.st.clone(), v) {
                    Some(t) => self.go(if t { yes } else { no }, pending, headers, rank),
                    None => {
                        if let Def::VirtualMatchCap { val, .. } = self.vals[v as usize].def {
                            self.tagged(val);
                            self.i64c(Value::EMPTY.to_bits());
                            self.e(&[0x52]);
                        } else {
                            self.truthy(v);
                        }
                        self.fork(yes, no, Some(v), pending, headers, rank);
                    }
                }
            }
            Opcode::LtJmpFalse
            | Opcode::LeJmpFalse
            | Opcode::LtJmpFalseImm
            | Opcode::LeJmpFalseImm => {
                let l = self.reg(i.a);
                let imm = matches!(i.op, Opcode::LtJmpFalseImm | Opcode::LeJmpFalseImm);
                let r = if imm {
                    self.konst(Value::from_i32(i.bx as i32).to_bits())
                } else {
                    self.reg(i.b)
                };
                let site = if imm { Site { b: T_INT, ..site } } else { site };
                let or_equal = matches!(i.op, Opcode::LeJmpFalse | Opcode::LeJmpFalseImm);
                let ints = (site.a == 0 || site.a == T_INT) && (site.b == 0 || site.b == T_INT);
                if ints && let (Some(a), Some(b)) = (self.cint(l), self.cint(r)) {
                    let less = if or_equal { a <= b } else { a < b };
                    self.go(if less { i.next } else { i.to }, pending, headers, rank);
                } else if self.less(l, r, or_equal, &site) {
                    self.fork(i.next, i.to, None, pending, headers, rank);
                } else if !self.dead {
                    self.fork_slow(i, pending, headers, rank);
                }
            }
            Opcode::CmpJmp | Opcode::CmpImmJmp => {
                let l = self.reg(i.a);
                let (r, site) = if i.op == Opcode::CmpImmJmp {
                    let imm = self.konst(Value::from_i32(i.bx as i32).to_bits());
                    (imm, Site { b: T_INT, ..site })
                } else {
                    (self.reg(i.b), site)
                };
                let (test, when) = i.test();
                let (yes, no) = if when { (i.to, i.next) } else { (i.next, i.to) };
                let ints = (site.a == 0 || site.a == T_INT) && (site.b == 0 || site.b == T_INT);
                let held = if ints {
                    match (test, self.cint(l), self.cint(r)) {
                        (CompareTest::Lt, Some(a), Some(b)) => Some(a < b),
                        (CompareTest::Le, Some(a), Some(b)) => Some(a <= b),
                        (CompareTest::Gt, Some(a), Some(b)) => Some(a > b),
                        (CompareTest::Ge, Some(a), Some(b)) => Some(a >= b),
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some(held) = held {
                    self.go(if held { yes } else { no }, pending, headers, rank);
                } else {
                    let equal = match test {
                        CompareTest::StrictEq => Some(self.same(l, r, false, &site)),
                        CompareTest::LooseEq => self.loose(l, r, false, &site),
                        _ => None,
                    };
                    let ordered = match test {
                        CompareTest::StrictEq | CompareTest::LooseEq | CompareTest::SameType => {
                            false
                        }
                        CompareTest::Lt => self.less(l, r, false, &site),
                        CompareTest::Le => self.less(l, r, true, &site),
                        CompareTest::Gt => self.less(r, l, false, &site.swapped()),
                        CompareTest::Ge => self.less(r, l, true, &site.swapped()),
                        CompareTest::Below => self.less_unsigned(l, r, 0x49, &site),
                        CompareTest::BelowOrEqual => self.less_unsigned(l, r, 0x4D, &site),
                        CompareTest::Above => self.less_unsigned(l, r, 0x4B, &site),
                        CompareTest::AboveOrEqual => self.less_unsigned(l, r, 0x4F, &site),
                    };
                    if self.dead {
                    } else if let Some(v) = equal {
                        self.fork_on(v, yes, no, pending, headers, rank);
                    } else if ordered {
                        self.fork(yes, no, None, pending, headers, rank);
                    } else {
                        self.fork_slow(i, pending, headers, rank);
                    }
                }
            }
            Opcode::CmpPrimJmp => {
                let l = self.reg(i.a);
                let v = match i.bx as u16 {
                    0 => self.is_type(l, T_UNDEF, 0, false),
                    1 => self.is_type(l, T_NULL, 0, false),
                    PRIM_NULLISH => self.is_nullish(l, T_UNDEF | T_NULL, false),
                    PRIM_STRICT_NULLISH => self.is_type(l, T_UNDEF | T_NULL, 0, false),
                    k if k >= PRIM_TYPE => {
                        let name = engine::TYPE_NAMES[usize::from(k - PRIM_TYPE)];
                        let (mask, call) = text_type(name).expect("the name of a type");
                        if mask == T_UNDEF {
                            self.is_nullish(l, mask, false)
                        } else {
                            self.is_type(l, mask, call, false)
                        }
                    }
                    k => {
                        let k = if k == 2 { Value::FALSE } else { Value::TRUE };
                        let r = self.konst(k.to_bits());
                        self.same(l, r, false, &site)
                    }
                };
                let (yes, no) = if i.test().1 {
                    (i.to, i.next)
                } else {
                    (i.next, i.to)
                };
                self.fork_on(v, yes, no, pending, headers, rank);
            }
            Opcode::CmpConstJmp => {
                let (l, r) = (self.reg(i.a), self.constant(f, i.bx));
                let v = self.same(l, r, false, &site);
                let (yes, no) = if i.test().1 {
                    (i.to, i.next)
                } else {
                    (i.next, i.to)
                };
                self.fork_on(v, yes, no, pending, headers, rank);
            }
            Opcode::Switch => self.switch(i, f, &site, pending, headers, rank),
            Opcode::EqJmpFalse | Opcode::EqJmpFalseImm => {
                let l = self.reg(i.a);
                let imm = i.op == Opcode::EqJmpFalseImm;
                let r = if imm {
                    self.konst(Value::from_i32(i.bx as i32).to_bits())
                } else {
                    self.reg(i.b)
                };
                let site = if imm { Site { b: T_INT, ..site } } else { site };
                let v = self.same(l, r, false, &site);
                self.fork_on(v, i.next, i.to, pending, headers, rank);
            }
            Opcode::BinaryConst => self.binary_const(i, f, &site),
            Opcode::GetPropIc => {
                let obj = self.reg(i.b);
                if self.getter(i, obj, &site)? {
                    self.forget();
                    return Ok(());
                }
                match self.get_prop(obj, &site, i.c) {
                    Some(v) => self.set_reg(i.a, v),
                    None if self.dead => {}
                    None => self.slow_op(i),
                }
            }
            Opcode::SetPropIc | Opcode::DefinePropIc => {
                let (obj, v) = (self.reg(i.a), self.reg(i.b));
                if i.op == Opcode::SetPropIc && self.setter(i, obj, v, &site)? {
                    self.forget();
                    return Ok(());
                }
                if !self.set_prop(i, obj, v, &site) && !self.dead {
                    let (obj, v) = (self.reg(i.a), self.reg(i.b));
                    if i.op == Opcode::SetPropIc
                        && self.cx.opt.alloc
                        && site.r & R_ENGINE == 0
                        && let Some(name) = self.name_at(i.c)
                        && &*name != "length"
                        && !name.starts_with(|c: char| c == '-' || c.is_ascii_digit())
                    {
                        let name = self.cx.name_id(name);
                        self.tagged(obj);
                        self.i32c(name as i32);
                        self.tagged(v);
                        self.call("h_set_any");
                        self.e(&[0x45]);
                        self.guard("property write needs the interpreter");
                        self.effect();
                        let s = &mut self.st;
                        s.maps.clear();
                        s.loads.retain(|k, _| k.0 == CELL);
                        s.moved();
                    } else {
                        self.slow_op(i);
                    }
                }
            }
            Opcode::GetElem | Opcode::GetElemRef => {
                let (obj, key) = (self.reg(i.b), self.reg(i.c));
                match self.get_elem(obj, key, &site) {
                    Some(v) => self.set_reg(i.a, v),
                    None if self.dead => {}
                    None => self.slow_op(i),
                }
            }
            Opcode::SetElem => {
                let key = self.reg(i.b);
                if !self.set_elem(i, key, &site) && !self.dead {
                    self.slow_op(i);
                }
            }
            Opcode::GetElemAt => {
                let at = ElemIndex::from_word(i.payload);
                let (obj, key) = (self.reg(i.b), self.reg(i.c));
                let out = site.r & R_OUT != 0;
                let value = match self.key_at(key, at, out, &site) {
                    Some((index, next)) => self
                        .get_elem(obj, index, &site)
                        .map(|v| if at.value_to_int() { self.int(v) } else { v })
                        .map(|v| (v, next)),
                    None => None,
                };
                match value {
                    _ if self.dead => {}
                    Some((v, next)) => {
                        if let Some(next) = next {
                            self.set_reg(i.c, next);
                        }
                        self.set_reg(i.a, v);
                    }
                    None => self.slow_op(i),
                }
            }
            Opcode::SetElemAt => {
                let at = ElemIndex::from_word(i.payload);
                let key = self.reg(i.b);
                let out = site.r & R_OUT != 0;
                let key = self.key_at(key, at, out, &site);
                let done = key.is_some_and(|(index, next)| {
                    let done = self.set_elem(i, index, &site);
                    if let Some(next) = next.filter(|_| done && !self.dead) {
                        self.set_reg(i.b, next);
                    }
                    done
                });
                if !done && !self.dead {
                    self.slow_op(i);
                }
            }
            Opcode::GetGlobalIc => {
                let name = self.cx.fun(f).atom_names[i.bx].clone();
                if let Some(mut v) = self.global(&name) {
                    if self.cx.opt.facts && site.r & R_GENERAL == 0 && site.n >= 2 && self.nest == 0
                    {
                        match site.a {
                            // Lazily hint strings/objects so consumers guard only when needed.
                            T_STR => {
                                self.hint_str.insert(v);
                            }
                            T_OBJ => {
                                self.hint_obj.insert(v);
                            }
                            T_INT => v = self.int(v),
                            _ => {}
                        }
                    }
                    if !self.dead {
                        self.set_reg(i.a, v);
                    }
                }
            }
            Opcode::GetUpval => {
                let vu = self.frames.last().and_then(|fr| fr.virtual_ups.as_ref());
                let vu = vu.and_then(|ups| ups.get(i.bx).copied().flatten());
                let v = vu.unwrap_or_else(|| self.upval(f, i.bx));
                self.set_reg(i.a, v);
            }
            Opcode::SetUpval => self.set_upval(i, f),
            Opcode::Call => self.call_op(i, &site)?,
            Opcode::CallMethodIc => self.method_op(i, &site)?,
            Opcode::Construct => self.construct_op(i, &site)?,
            Opcode::Return => {
                let v = if i.c == usize::from(RETURN_ITER_RESULT) {
                    let (val, done) = (self.reg(i.a), self.reg(i.b));
                    let proto = self.cx.vm.intrinsics.object_proto.map_or(0, ObjectId::raw);
                    if self.frames.len() > 1
                        && self.cx.opt.objects
                        && self.cx.opt.alloc
                        && proto != 0
                    {
                        let s1 = self.cx.next_shape(0, "value");
                        let shape = self.cx.next_shape(s1, "done");
                        let val = if described(&self.vals[val as usize].def) {
                            self.make_real(val)
                        } else {
                            val
                        };
                        let done = if described(&self.vals[done as usize].def) {
                            self.make_real(done)
                        } else {
                            done
                        };
                        let cell = self.cx.array_scratch();
                        let v = self.lazy(
                            T_OBJ,
                            Def::VirtualObj {
                                class: SlabClass::Class1 as u8,
                                shape,
                                proto,
                                props: Box::new([
                                    (Rc::from("value"), val),
                                    (Rc::from("done"), done),
                                ]),
                                cell,
                            },
                        );
                        let cap = u32::from(SlabClass::Class1.inline_slots());
                        let kind = u32::from(ObjectKind::Ordinary.as_u8());
                        let meta = EXTENSIBLE | kind << 16 | cap << 24;
                        self.st.maps.insert(v, vec![(shape, meta)]);
                        v
                    } else {
                        self.mark_impure();
                        self.tagged(val);
                        self.tagged(done);
                        self.call("h_iter_result");
                        let obj = self.take(Rep::Tagged, T_OBJ);
                        self.st.moved();
                        obj
                    }
                } else if i.bx == usize::from(RETURN_UNDEFINED) {
                    self.undef
                } else {
                    self.reg(i.a)
                };
                if self.frames.len() > 1 {
                    self.st.regs = vec![v];
                    self.blocks[self.cur].term = Term::Jump(Edge::default());
                    returns.push((self.st.clone(), self.cur, 0));
                } else {
                    self.leave_frame();
                    self.tagged(v);
                    self.e(&[0x0F]);
                    self.blocks[self.cur].term = Term::End;
                }
                self.dead = true;
            }
            Opcode::NewObject => {
                let class = (i.bx >> 13) as u8;
                let presized = i.bx & usize::from(NEW_OBJECT_PRESIZE) != 0;
                let low = i.bx & usize::from(NEW_OBJECT_LOW_MASK);
                let c = SlabClass::from_u8(class).unwrap_or(SlabClass::Class3);
                let plain_empty =
                    (!presized && low == 0) || (presized && low <= usize::from(c.inline_slots()));
                let proto = self.cx.vm.intrinsics.object_proto.map_or(0, ObjectId::raw);
                if plain_empty && self.cx.opt.objects && self.cx.opt.alloc && proto != 0 {
                    let v = self.lazy(
                        T_OBJ,
                        Def::VirtualObj {
                            class,
                            shape: 0,
                            proto,
                            props: Box::new([]),
                            cell: 0,
                        },
                    );
                    let cap = u32::from(c.inline_slots());
                    let kind = u32::from(ObjectKind::Ordinary.as_u8());
                    let meta = EXTENSIBLE | kind << 16 | cap << 24;
                    self.st.maps.insert(v, vec![(0, meta)]);
                    self.set_reg(i.a, v);
                } else if plain_empty && self.cx.opt.objects {
                    let v = self.alloc(class, |b| b.i32c(proto as i32));
                    self.set_reg(i.a, v);
                } else {
                    self.slow_op(i);
                }
            }
            // Whoever calls this passes no more arguments than there are registers for them.
            Opcode::KeepArguments => self.set_reg(i.a, self.undef),
            Opcode::ApplyArguments => self.apply_op(i, &site)?,
            Opcode::Ext => {
                let created = i.is(ExtOp::CreateArguments) && self.create_arguments(i);
                let argument = i.is(ExtOp::GetArgument) && self.fast_argument(i, &site);
                if !created && !argument {
                    self.ext(i, &site, pending, headers, rank)?;
                }
            }
            _ => self.bail("instruction left to the interpreter"),
        }
        self.forget();
        Ok(())
    }
    /// One instruction without any guess.
    fn general(&mut self, i: &Ins, pending: &mut Waiting, headers: &Headers, rank: usize) {
        match i.flow() {
            Flow::Branch => self.fork_slow(i, pending, headers, rank),
            Flow::Jump => {
                self.slow_op(i);
                self.go(i.to, pending, headers, rank);
            }
            Flow::Stop | Flow::Table | Flow::Unknown => {
                self.bail("instruction left to the interpreter")
            }
            Flow::Next if i.op == Opcode::Call => self.any_call(i, None),
            Flow::Next if i.op == Opcode::CallMethodIc => self.any_call(i, Some(i.c)),
            Flow::Next if i.op == Opcode::Construct => self.any_construct(i),
            Flow::Next => self.slow_op(i),
        }
    }
    /// Makes the unmapped `arguments` object without the engine. False when the engine must.
    fn create_arguments(&mut self, i: &Ins) -> bool {
        if i.payload & 1 != 0 {
            return false;
        }
        let Some((f, win, given)) = self.frames.last().map(|f| (f.f, f.win, f.given)) else {
            return false;
        };
        let Some(given) = given else {
            return false;
        };
        let m = self.cx.meta_of(f);
        let strict = self.cx.meta.fns[m].strict;
        let params = usize::from(self.cx.fun(f).body.param_count);
        let mut flags = u32::from(strict);
        if i.payload & (1 << 31) != 0 {
            flags |= 2;
        }
        for r in 1..=params {
            let v = self.reg(r);
            self.spill(win + r as u32, v);
        }
        let raw = self.local(I64);
        self.get(L_BASE);
        if win > 0 {
            self.i32c(win as i32);
            self.e(&[0x6A]);
        }
        self.push(given, Rep::Int);
        self.closure_id();
        self.i32c(flags as i32);
        self.call("h_create_arguments");
        self.tee(raw);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("arguments object needs the interpreter");
        self.get(raw);
        let v = self.take(Rep::Tagged, T_OBJ);
        self.st.moved();
        self.set_reg(i.bx & 255, v);
        true
    }
    /// `arguments[i]` for an inlined callee with fixed arguments, or a site that recorded
    /// types left to the interpreter. True when this handled it.
    fn fast_argument(&mut self, i: &Ins, site: &Site) -> bool {
        if i.payload & engine::ARGUMENT_REST != 0 {
            return false;
        }
        let Some(given) = self.frames.last().and_then(|f| f.given) else {
            return false;
        };
        let constant = i.payload & engine::ARGUMENT_CONSTANT != 0;
        let inlined = self.inlined_arity();
        if let Some(n) = inlined {
            let kept = self.frames.last().expect("a frame").code.kept;
            if kept == 0 || n > kept || (!constant && n > 8) {
                return false;
            }
        } else {
            let handled = if constant {
                site.r & R_GENERAL != 0
            } else {
                site.b != T_INT || site.r & R_GENERAL != 0
            };
            if !handled {
                return false;
            }
        }
        if !constant {
            let r = (i.payload & 255) as usize;
            let typed = site.b & T_INT != 0 || site.b == 0 || {
                let f = self.frames.last().expect("a frame");
                !f.code.captured.has(r) && self.st.regs.get(r).is_some_and(|&v| self.ty(v) == T_INT)
            };
            if !typed {
                return false;
            }
        }
        let at = if constant {
            self.konst(Value::from_i32((i.payload & 0xFFFF) as i32).to_bits())
        } else {
            let at = self.reg((i.payload & 255) as usize);
            self.int(at)
        };
        if self.dead {
            return true;
        }
        let dst = i.bx & 255;
        let Some(n) = inlined else {
            return self.runtime_argument(i, site, at, given);
        };
        if let Some(k) = self.cint(at) {
            let inside = usize::try_from(k).ok().filter(|&k| k < n);
            if let Some(k) = inside {
                let v = self.reg(1 + k);
                self.set_reg(dst, v);
            } else {
                self.miss_argument(dst, site);
            }
            return true;
        }
        if n == 0 {
            self.miss_argument(dst, site);
            return true;
        }
        self.pick_argument(dst, site, at, n);
        true
    }
    /// Picks `arguments[at]` out of an inlined callee's fixed arguments, leaving an i64.
    fn pick_argument(&mut self, dst: usize, site: &Site, at: V, n: usize) {
        let mut mapping = Vec::new();
        let args: Vec<V> = (0..n)
            .map(|k| {
                let v = self.reg(1 + k);
                self.real_with(v, &mut mapping)
            })
            .collect();
        let guards = site.r & (R_OUT | R_GENERAL) == 0;
        if guards {
            self.push(at, Rep::Int);
            self.i32c(n as i32);
            self.e(&[0x4F]);
            self.guard("no such argument");
        } else {
            self.push(at, Rep::Int);
            self.i32c(n as i32);
            self.e(&[0x49]);
            self.if_(I64);
        }
        for (k, &v) in args.iter().enumerate() {
            if k + 1 == n {
                self.tagged(v);
            } else {
                self.push(at, Rep::Int);
                self.i32c(k as i32);
                self.e(&[0x46]);
                self.if_(I64);
                self.tagged(v);
                self.else_();
            }
        }
        for _ in 1..n {
            self.end();
        }
        if guards {
            let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
            self.set_reg(dst, v);
        } else {
            self.else_();
            self.call("h_no_argument");
            self.end();
            let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
            self.tagged(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("argument needs the interpreter");
            if !self.dead {
                self.set_reg(dst, v);
            }
        }
    }
    /// `arguments[i]` when every built-in index is out of range.
    fn miss_argument(&mut self, dst: usize, site: &Site) {
        if site.r & (R_OUT | R_GENERAL) == 0 {
            self.bail("no such argument");
            return;
        }
        self.call("h_no_argument");
        let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        self.tagged(v);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("argument needs the interpreter");
        if !self.dead {
            self.set_reg(dst, v);
        }
    }
    /// `arguments[i]` of a frame whose argument count shows only when it runs.
    fn runtime_argument(&mut self, i: &Ins, site: &Site, at: V, given: V) -> bool {
        let win = self.win();
        let dst = i.bx & 255;
        let known = self.cint(at).and_then(|at| usize::try_from(at).ok());
        let in_memory =
            |b: &Self, r: usize| b.frames.last().is_some_and(|f| f.code.captured.has(r));
        let direct = known
            .map(|at| 1 + at)
            .filter(|&r| r <= i.kept && !in_memory(self, r));
        if known.is_none() {
            let keep: Vec<usize> = (1..=i.kept).filter(|&r| !in_memory(self, r)).collect();
            for r in keep {
                let v = self.st.regs[r];
                self.spill(win + r as u32, v);
            }
        }
        let p = self.p();
        let load = |b: &mut Self| {
            if let Some(r) = direct {
                let v = b.st.regs[r];
                b.tagged(v);
            } else {
                b.get(p);
                b.push(at, Rep::Int);
                b.e(&[0x41, 3, 0x74, 0x6A]);
                b.load64(8 * (win + 1));
            }
        };
        let general = site.r & (R_OUT | R_GENERAL) != 0;
        if general {
            self.push(at, Rep::Int);
            self.push(given, Rep::Int);
            self.e(&[0x49]);
            self.if_(I64);
            load(self);
            self.else_();
            self.call("h_no_argument");
            self.end();
        } else {
            self.push(at, Rep::Int);
            self.push(given, Rep::Int);
            self.e(&[0x4F]);
            self.guard("no such argument");
            load(self);
        }
        let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        if general {
            self.tagged(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("argument needs the interpreter");
        }
        if !self.dead {
            self.set_reg(dst, v);
        }
        true
    }
    fn arith_regs(&mut self, i: &Ins, op: Arith, site: &Site) {
        let (l, r) = (self.reg(i.b), self.reg(i.c));
        self.arith(i, op, l, r, site);
    }
    fn bit_regs(&mut self, i: &Ins, op: Bit, site: &Site) {
        let (l, r) = (self.reg(i.b), self.reg(i.c));
        self.bits(i, op, l, r, site);
    }
    fn bit_imm(&mut self, i: &Ins, op: Bit, site: Site) {
        let l = self.reg(i.b);
        let r = self.konst(Value::from_i32(i.c as i32).to_bits());
        self.bits(i, op, l, r, &Site { b: T_INT, ..site });
    }
    /// Goes to `yes` when the boolean `v` is true, else to `no`.
    pub(super) fn fork_on(
        &mut self,
        v: V,
        yes: usize,
        no: usize,
        pending: &mut Waiting,
        headers: &Headers,
        rank: usize,
    ) {
        match self.truth_of(&self.st.clone(), v) {
            _ if self.dead => {}
            Some(t) => self.go(if t { yes } else { no }, pending, headers, rank),
            None => {
                self.push(v, Rep::Bool);
                self.fork(yes, no, Some(v), pending, headers, rank);
            }
        }
    }
    /// Lets the engine run a conditional jump, and goes where it says.
    pub(super) fn fork_slow(
        &mut self,
        i: &Ins,
        pending: &mut Waiting,
        headers: &Headers,
        rank: usize,
    ) {
        let next = self.run_op(i);
        for d in i.operands().unwrap_or_default().1 {
            self.reload(d);
        }
        self.get(next);
        self.i32c(i.next as i32);
        self.e(&[0x46]);
        self.fork(i.next, i.to, None, pending, headers, rank);
    }
    /// Reading the length or an element works on the description of `Object.keys`. Everything else
    /// needs the array.
    pub(super) fn real_operands(&mut self, i: &Ins) {
        let Some((uses, _)) = i.operands() else {
            return;
        };
        for r in uses {
            let Some(&v) = self.st.regs.get(r) else {
                continue;
            };
            let def = &self.vals[v as usize].def;
            let loops = matches!(def, Def::ForIn { .. });
            let keys = matches!(def, Def::Keys(_));
            let arr = matches!(def, Def::VirtualArray(..));
            let split = matches!(def, Def::VirtualSplit { .. });
            let obj = matches!(def, Def::VirtualObj { .. });
            let rx = matches!(def, Def::VirtualRegExp { .. });
            let rx_global = matches!(def, Def::VirtualRegExp { global: true, .. });
            let clos = matches!(def, Def::VirtualClosure { .. } | Def::VirtualBoundFn { .. });
            if !loops && !keys && !arr && !split && !obj && !rx && !clos {
                continue;
            }
            let site = self.site(i.pc);
            let fine = i.op == Opcode::Mov
                || (loops && i.is(ExtOp::ForInNext))
                || (keys
                    && ((i.op == Opcode::GetPropIc
                        && self.name_at(i.c).as_deref() == Some("length"))
                        || (i.op == Opcode::GetElem && r == i.b && r != i.c && site.b == T_INT)
                        || (r == i.a + 1
                            && i.op == Opcode::CallMethodIc
                            && matches!(
                                self.callee(&site.targets),
                                Some((Callee::Native(Intrinsic::Each(_)), _))
                            ))))
                || (arr
                    && site.r & R_GENERAL == 0
                    && ((i.op == Opcode::GetPropIc
                        && self.name_at(i.c).as_deref() == Some("length")
                        && site.r & R_ENGINE == 0)
                        || (i.op == Opcode::GetElem && r == i.b && r != i.c && site.b == T_INT)
                        || (i.op == Opcode::Return
                            && i.c != usize::from(RETURN_ITER_RESULT)
                            && self.frames.len() > 1)
                        || (i.is(ExtOp::IterOpen) && (i.payload >> 24) == 0)
                        || (i.is(ExtOp::UnpackArray) && r == (i.bx & 0xFF))
                        || ((i.is(ExtOp::IterStep) || i.is(ExtOp::IterSkipClose))
                            && r == (i.bx >> 8) + 1)
                        || (r == i.a + 3
                            && i.has_receiver()
                            && matches!(i.op, Opcode::Call | Opcode::CallMethodIc)
                            && matches!(
                                self.callee(&site.targets),
                                Some((Callee::Native(Intrinsic::Apply), _))
                            ))))
                || (split
                    && ((site.r & R_GENERAL == 0
                        && ((i.op == Opcode::GetElem
                            && r == i.b
                            && r != i.c
                            && site.b == T_INT)
                            || matches!(i.op, Opcode::JmpIfFalse | Opcode::JmpIfTrue)))
                        || (i.op == Opcode::Return
                            && i.c != usize::from(RETURN_ITER_RESULT)
                            && self.frames.len() > 1)
                        || (r == i.a + 1
                            && i.op == Opcode::CallMethodIc
                            && matches!(
                                self.callee(&site.targets),
                                Some((Callee::Native(Intrinsic::Each(_)), _))
                            ))))
                || (obj && self.virtual_allowed(i, r, &site))
                || (rx
                    && matches!(i.op, Opcode::Call | Opcode::CallMethodIc)
                    && i.has_receiver()
                    && ((!rx_global
                        && r == i.a + 1
                        && matches!(
                            self.callee(&site.targets),
                            Some((
                                Callee::Native(Intrinsic::RegExpTest | Intrinsic::RegExpExec),
                                _
                            ))
                        ))
                        || (!rx_global
                            && r == i.a + 2
                            && matches!(
                                self.callee(&site.targets),
                                Some((Callee::Native(Intrinsic::StrSearch), _))
                            ))
                        || (r == i.a + 2
                            && matches!(
                                self.callee(&site.targets),
                                Some((
                                    Callee::Native(Intrinsic::StrSplit | Intrinsic::StrMatch),
                                    _
                                ))
                            ))
                        || (r == i.a + 2
                            && i.b == 2
                            && self.reg_ty(i.a + 2) & T_OBJ != 0
                            && self.reg_ty(i.a + 1) & T_STR != 0
                            && self.reg_ty(i.a + 3) & T_STR != 0
                            && self.reg_ty(i.a + 3) & T_OBJ == 0
                            && matches!(
                                self.callee(&site.targets),
                                Some((Callee::Native(Intrinsic::StrReplace), _))
                            ))))
                || (clos
                    && ((i.op == Opcode::Call && r == i.a)
                        || (i.op == Opcode::Return
                            && i.c != usize::from(RETURN_ITER_RESULT)
                            && self.frames.len() > 1)
                        || (i.op == Opcode::CallMethodIc
                            && r == i.a + 1
                            && matches!(
                                self.callee(&site.targets),
                                Some((Callee::Native(Intrinsic::Bind), _))
                            ))
                        || (i.op == Opcode::CallMethodIc
                            && r == i.a + 2
                            && matches!(def, Def::VirtualClosure { .. })
                            && matches!(
                                self.callee(&site.targets),
                                Some((Callee::Native(Intrinsic::Each(_)), _))
                            ))));
            if !fine {
                self.make_real(v);
            }
        }
    }
    /// The type known for a register, leaving captured slots unknown.
    fn reg_ty(&self, r: usize) -> u16 {
        let f = self.frames.last().expect("a frame");
        if f.code.captured.has(r) {
            T_ANY
        } else {
            self.st.regs.get(r).map_or(0, |&v| self.ty(v))
        }
    }
    /// Whether an instruction can keep a virtual object unallocated in this operand.
    fn virtual_allowed(&self, i: &Ins, r: usize, site: &Site) -> bool {
        let p = |k: u32| (i.payload >> (8 * k) & 255) as usize;
        let other_ok = |a: usize, b: usize| {
            let other = if r == a { b } else { a };
            let v = self.st.regs.get(other).copied().unwrap_or(self.undef);
            self.ty(v) & T_OBJ == 0
        };
        match i.op {
            Opcode::Mov | Opcode::Not => true,
            Opcode::StrictEq => other_ok(i.b, i.c),
            Opcode::GetPropIc => r == i.b,
            Opcode::SetPropIc | Opcode::DefinePropIc => r == i.a && site.r & R_ENGINE == 0,
            Opcode::JmpIfFalse | Opcode::JmpIfTrue | Opcode::CmpPrimJmp => true,
            Opcode::Return => i.c != usize::from(RETURN_ITER_RESULT) && self.frames.len() > 1,
            Opcode::Ext => match ExtOp::from_byte(i.ext) {
                Some(ExtOp::Eq | ExtOp::NotEq | ExtOp::StrictNotEq) => other_ok(p(0), p(1)),
                Some(
                    ExtOp::TypeOf
                    | ExtOp::JmpIfNullish
                    | ExtOp::JmpIfNotNullish
                    | ExtOp::CheckObject
                    | ExtOp::CheckTdz,
                ) => true,
                _ => false,
            },
            Opcode::Call | Opcode::CallMethodIc => {
                r >= i.a + 2
                    && (self.will_inline(i, site)
                        || (r == i.a + 2
                            && matches!(
                                self.callee(&site.targets),
                                Some((Callee::Native(Intrinsic::Bind), _))
                            )))
            }
            Opcode::Construct => r > i.a && self.will_inline(i, site),
            _ => false,
        }
    }
    /// Without facts, nothing outlives an instruction.
    pub(super) fn forget(&mut self) {
        if !self.cx.opt.facts && !self.dead {
            let s = &mut self.st;
            s.ty.clear();
            s.truth.clear();
            s.maps.clear();
            s.loads.clear();
            s.addrs.clear();
            s.over.clear();
            s.arrays.clear();
            s.typed.clear();
            s.oks.clear();
            s.cells = false;
            s.ckpt = None;
            s.instances.clear();
            s.canon.clear();
            s.names.clear();
            s.ups.clear();
        }
    }
    pub(super) fn negate(&mut self, i: &Ins, site: &Site) {
        let v = self.reg(i.bx);
        if site.a == T_INT {
            let v = self.int(v);
            if self.dead {
                return;
            }
            self.push(v, Rep::Int);
            self.i32c(0x7FFF_FFFF);
            self.e(&[0x71, 0x45]);
            self.guard("-x leaves the integers");
            self.i32c(0);
            self.push(v, Rep::Int);
            self.e(&[0x6B]);
            let n = self.take(Rep::Int, T_INT);
            self.set_reg(i.a, n);
        } else if site.a & !T_NUM == 0 && site.a != 0 {
            let v = self.number(v);
            if self.dead {
                return;
            }
            self.push(v, Rep::F64);
            self.e(&[0x9A]);
            let n = self.take(Rep::F64, T_NUM);
            self.set_reg(i.a, n);
        } else {
            self.slow_op(i);
        }
    }
    pub(super) fn binary_const(&mut self, i: &Ins, f: usize, site: &Site) {
        let raw = i.c as u8;
        let k = self.constant(f, usize::from(i.payload as u16));
        let v = self.reg(i.b);
        let (l, r) = if raw & BINARY_CONST_LEFT != 0 {
            (k, v)
        } else {
            (v, k)
        };
        match BinaryConstOp::from_u8(raw & !BINARY_CONST_LEFT) {
            Some(BinaryConstOp::Add) => self.arith(i, Arith::Add, l, r, site),
            Some(BinaryConstOp::Sub) => self.arith(i, Arith::Sub, l, r, site),
            Some(BinaryConstOp::NumericSub) if (site.a | site.b) & !T_NUM == 0 => {
                self.arith(i, Arith::Sub, l, r, site)
            }
            Some(BinaryConstOp::Mul) => self.arith(i, Arith::Mul, l, r, site),
            Some(BinaryConstOp::Div) => self.arith(i, Arith::Div, l, r, site),
            Some(BinaryConstOp::Mod) => self.arith(i, Arith::Mod, l, r, site),
            Some(BinaryConstOp::BitAnd) => self.bits(i, Bit::And, l, r, site),
            Some(BinaryConstOp::BitOr) => self.bits(i, Bit::Or, l, r, site),
            Some(BinaryConstOp::BitXor) => self.bits(i, Bit::Xor, l, r, site),
            Some(BinaryConstOp::Shl) => self.bits(i, Bit::Shl, l, r, site),
            Some(BinaryConstOp::Shr) => self.bits(i, Bit::Shr, l, r, site),
            Some(BinaryConstOp::Ushr) => self.bits(i, Bit::Ushr, l, r, site),
            Some(BinaryConstOp::StrictEq) => {
                let v = self.same(l, r, false, site);
                self.set_reg(i.a, v);
            }
            Some(op @ (BinaryConstOp::Lt | BinaryConstOp::Le)) => {
                if self.less(l, r, op == BinaryConstOp::Le, site) {
                    let v = self.take(Rep::Bool, T_BOOL);
                    self.set_reg(i.a, v);
                } else if !self.dead {
                    self.slow_op(i);
                }
            }
            Some(BinaryConstOp::StrictNotEq) => {
                let v = self.same(l, r, true, site);
                self.set_reg(i.a, v);
            }
            Some(op @ (BinaryConstOp::Eq | BinaryConstOp::NotEq)) => {
                match self.loose(l, r, op == BinaryConstOp::NotEq, site) {
                    Some(v) => self.set_reg(i.a, v),
                    None => self.slow_op(i),
                }
            }
            Some(op @ (BinaryConstOp::Gt | BinaryConstOp::Ge)) => {
                if self.less(r, l, op == BinaryConstOp::Ge, &site.swapped()) {
                    let v = self.take(Rep::Bool, T_BOOL);
                    self.set_reg(i.a, v);
                } else if !self.dead {
                    self.slow_op(i);
                }
            }
            Some(BinaryConstOp::NumericSub) | None => self.slow_op(i),
        }
    }
    /// The sum of two integers without the bits above them.
    fn add_wrap(&mut self, i: &Ins, site: &Site) {
        let how = WrapOperand::from_word(i.payload);
        let ok = |t: u16| t != 0 && t & !T_NUM == 0;
        if !ok(site.a) || !ok(site.b) {
            return self.slow_op(i);
        }
        let (l, r) = (self.reg(i.b), self.reg(i.c));
        // A sum of doubles is cut only after it was rounded.
        let ints = site.a == T_INT && (site.b == T_INT || how.constant().is_some());
        let number = |b: &mut Self, v| if ints { b.int(v) } else { b.number(v) };
        let l = number(self, l);
        let r = match how.constant() {
            Some(k) => self.konst(Value::from_i32(k).to_bits()),
            None if self.dead => return,
            None => number(self, r),
        };
        if self.dead {
            return;
        }
        let rep = if ints { Rep::Int } else { Rep::F64 };
        self.push(l, rep);
        self.push(r, rep);
        self.e(&[match (ints, how.subtracts()) {
            (true, true) => 0x6B,
            (true, false) => 0x6A,
            (false, true) => 0xA1,
            (false, false) => 0xA0,
        }]);
        let mut v = self.take(rep, if ints { T_INT } else { T_NUM });
        if !ints {
            v = self.int32_of(v);
        }
        if let (Opcode::BitAnd, mask) = how.cutter() {
            self.push(v, Rep::Int);
            self.i32c(mask);
            self.e(&[0x71]);
            v = self.take(Rep::Int, T_INT);
        }
        self.set_reg(i.a, v);
    }
    /// The index that a `GetElemAt` or `SetElemAt` makes of its key, and what the key is
    /// afterwards.
    fn key_at(&mut self, key: V, at: ElemIndex, out: bool, site: &Site) -> Option<(V, Option<V>)> {
        if site.b != T_INT {
            return None;
        }
        let key = self.int(key);
        if self.dead {
            return None;
        }
        if out || at.shift() > 0 || at.steps() {
            // Far enough from the ends that adding the offset/step cannot wrap an `i32`.
            self.push(key, Rep::Int);
            self.i32c(0x3FFF_0000);
            self.e(&[0x6A]);
            self.i32c(0xBFFE_0000u32 as i32);
            self.e(&[0x4F]);
            self.guard("index past the array");
        }
        self.push(key, Rep::Int);
        self.i32c(at.offset());
        self.e(&[0x6A]);
        if at.shift() > 0 {
            self.i32c(at.shift() as i32);
            self.e(&[0x75]);
        }
        let index = self.take(Rep::Int, T_INT);
        if !out {
            self.push(index, Rep::Int);
            self.i32c(0x7FFF_0000);
            self.e(&[0x4F]);
            self.guard("index past the array");
        }
        if !at.steps() {
            return Some((index, None));
        }
        self.push(key, Rep::Int);
        self.i32c(at.step_by());
        self.e(&[0x6A]);
        let next = self.take(Rep::Int, T_INT);
        Some((index, Some(next)))
    }
    /// Pushes Wind's `type_of_value` slot (`0..=7`) for `v`.
    fn typeof_index(&mut self, v: V) {
        let t = self.ty(v);
        if t == T_UNDEF {
            return self.i32c(0);
        }
        if t == T_NULL {
            return self.i32c(1);
        }
        if t == T_BOOL {
            return self.i32c(2);
        }
        if t != 0 && t & !T_NUM == 0 {
            return self.i32c(3);
        }
        if t == T_STR {
            return self.i32c(4);
        }
        if t == T_SYM {
            return self.i32c(5);
        }
        if t == T_BIG {
            return self.i32c(6);
        }
        let (raw, hi, out) = (self.local(I64), self.local(I32), self.local(I32));
        self.tagged(v);
        self.tee(raw);
        self.i64c(0x0001_0000_0000_0000);
        self.e(&[0x7C]);
        self.i64c(0xFFFA_0000_0000_0000);
        self.e(&[0x54]);
        self.if_(VOID);
        self.i32c(3);
        self.set(out);
        self.else_();
        self.get(raw);
        self.e(&[0x42, 48, 0x88, 0xA7]);
        self.tee(hi);
        self.i32c(0xFFFA);
        self.e(&[0x46]);
        self.if_(VOID);
        self.i32c(4);
        self.set(out);
        self.else_();
        self.get(hi);
        self.i32c(0xFFFD);
        self.e(&[0x46]);
        self.if_(VOID);
        self.is_object(v);
        self.if_(VOID);
        self.is_callable(v);
        self.if_(VOID);
        self.i32c(7);
        self.set(out);
        self.else_();
        self.i32c(1);
        self.set(out);
        self.end();
        self.else_();
        self.i32c(0);
        self.set(out);
        self.end();
        self.else_();
        self.get(hi);
        self.i32c(0xFFFB);
        self.e(&[0x46]);
        self.if_(VOID);
        self.i32c(5);
        self.set(out);
        self.else_();
        self.get(hi);
        self.i32c(0xFFFC);
        self.e(&[0x46]);
        self.if_(VOID);
        self.i32c(6);
        self.set(out);
        self.else_();
        self.get(raw);
        self.i64c(Value::UNDEFINED.to_bits());
        self.e(&[0x51]);
        self.if_(VOID);
        self.i32c(0);
        self.set(out);
        self.else_();
        self.get(raw);
        self.i64c(Value::NULL.to_bits());
        self.e(&[0x51]);
        self.if_(VOID);
        self.i32c(1);
        self.set(out);
        self.else_();
        self.i32c(2);
        self.set(out);
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
        self.get(out);
    }
    /// Goes to the clause of a value. Only those that ran before get code.
    fn switch(
        &mut self,
        i: &Ins,
        f: usize,
        site: &Site,
        pending: &mut Waiting,
        headers: &Headers,
        rank: usize,
    ) {
        let v = self.reg(i.a);
        let to = self.frames.last().expect("a frame").code.tables[&i.pc].clone();
        let is_typeof = i.payload == TYPEOF_SWITCH_TABLE;
        let at = self.local(I32);
        let mut ways: BTreeMap<usize, Vec<i32>> = BTreeMap::new();
        let mut by_value = false;
        let mut miss = 0;
        if is_typeof {
            if to.len() != 8 {
                self.bail("typeof switch");
                return;
            }
            self.typeof_index(v);
            for (k, &target) in to.iter().enumerate() {
                ways.entry(target).or_default().push(k as i32);
            }
        } else {
            let (first, mask) = (i.payload as usize, i.bx);
            miss = to[mask + 1];
            let cases: Vec<(i32, usize)> = (0..=mask)
                .filter_map(|k| Some((self.cx.fun(f).body.consts[first + k].as_i32()?, to[k])))
                .collect();
            by_value = site.a == T_INT && cases.len() <= 12;
            if by_value {
                let v = self.int(v);
                if self.dead {
                    return;
                }
                self.push(v, Rep::Int);
                cases
                    .iter()
                    .for_each(|&(k, to)| ways.entry(to).or_default().push(k));
            } else {
                let m = self.cx.meta_of(f);
                for k in first..=first + mask {
                    self.constant_in_memory(f, k);
                }
                self.i32c((self.cx.meta.fns[m].consts + 8 * first as u32) as i32);
                self.i32c(mask as i32);
                self.tagged(v);
                self.call("h_clause");
                for (k, &to) in to.iter().enumerate() {
                    let free = k <= mask && self.cx.fun(f).body.consts[first + k].is_empty();
                    if !free {
                        ways.entry(to).or_default().push(k as i32);
                    }
                }
            }
        }
        self.set(at);
        let is_any = |b: &mut Self, keys: &[i32]| {
            for (n, &k) in keys.iter().enumerate() {
                b.get(at);
                b.i32c(k);
                b.e(&[0x46]);
                if n > 0 {
                    b.e(&[0x72]);
                }
            }
        };
        let (cold, mut warm): (Vec<_>, Vec<_>) =
            ways.into_iter().partition(|(to, _)| self.unreached(*to));
        if by_value {
            // Everything that is no case goes on at the last place, once the cases that never ran
            // are out of the way.
            warm.retain(|(to, _)| *to != miss);
            if self.unreached(miss) {
                // The value is one of the others, or the interpreter has to go on.
            } else {
                let keys: Vec<i32> = cold.iter().flat_map(|(_, keys)| keys.clone()).collect();
                if !keys.is_empty() {
                    is_any(self, &keys);
                    self.guard("path not seen");
                }
            }
        }
        for (to, keys) in warm {
            is_any(self, &keys);
            let (y, n) = (self.new_block(), self.new_block());
            let edge = |to| Edge { to, moves: vec![] };
            self.blocks[self.cur].term = Term::If(edge(y), edge(n));
            let base = self.st.clone();
            self.cur = y;
            if is_typeof {
                let mut mask = 0u16;
                for &k in &keys {
                    mask |= match k {
                        0 => T_UNDEF | T_OBJ,
                        1 => T_NULL | T_OBJ,
                        2 => T_BOOL,
                        3 => T_NUM,
                        4 => T_STR,
                        5 => T_SYM,
                        6 => T_BIG,
                        7 => T_OBJ,
                        _ => T_ANY,
                    };
                }
                let narrowed = self.ty(v) & mask;
                if narrowed != 0 {
                    self.st.ty.insert(v, narrowed);
                }
            }
            self.go(to, pending, headers, rank);
            self.pc = i.pc;
            self.cur = n;
            self.st = base;
            self.dead = false;
        }
        if by_value && !self.unreached(miss) {
            self.go(miss, pending, headers, rank);
        } else {
            self.bail("path not seen");
        }
    }
    /// Pushes 1 when `Array.prototype` and `Object.prototype` have no own indexed properties.
    fn array_proto_clean(&mut self, a: u32) {
        let abs = self.cx.abs;
        self.abs32(area() + AREA_ARRAY_PROTO_CLEAN);
        self.if_(I32);
        let ap = self.local(I32);
        self.get(a);
        self.load32(4);
        self.abs32(area() + AREA_ARRAY_PROTO);
        self.tee(ap);
        self.e(&[0x46]);
        let eid = self.local(I32);
        self.abs32(abs.cells_ptr);
        self.get(ap);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.load32(8);
        self.tee(eid);
        self.e(&[0x45]);
        self.if_(I32);
        self.i32c(1);
        self.else_();
        self.abs32(abs.elements_slots);
        self.get(eid);
        self.i32c(abs.elements_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.load8(self.cx.el.tag);
        self.e(&[0x45]);
        self.end();
        self.e(&[0x71]);
        self.abs32(abs.cells_ptr);
        self.abs32(area() + AREA_OBJECT_PROTO);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.load32(8);
        self.e(&[0x45]);
        self.e(&[0x71]);
        self.else_();
        self.i32c(0);
        self.end();
    }
    /// Stores a value in an array's elements at `at`, telling the collector first.
    fn store_elem_value(&mut self, a: u32, at: u32, key: V, v: V) {
        if self.needs_note(v) {
            let raw = self.local(I32);
            self.get(a);
            self.load32(8);
            self.set(raw);
            let clean = (self.cx.abs.elements_clean, self.cx.abs.elements_clean_len);
            self.note_slot(raw, clean, |b| {
                b.get(raw);
                b.push(key, Rep::Int);
                b.call("h_wrote_element");
            });
        }
        self.get(at);
        self.tagged(v);
        self.store64(0);
    }
    /// Whether `m` is an extensible dense array map whose flags allow inline element writes.
    fn dense_array_map(m: M) -> bool {
        let bad = IS_PROTO
            | 0b110
            | EXTENSIBLE
            | u32::from(wind::heap::FLAG_EXOTIC)
            | u32::from(wind::heap::FLAG_SHARED_ELEMENTS);
        meta_kind(m) == 2 && m.0 != 1 && m.1 & bad == EXTENSIBLE
    }
    /// Writes an element of a dense array, or a named property. False when the engine has to.
    pub(super) fn set_elem(&mut self, i: &Ins, key: V, site: &Site) -> bool {
        let (obj, v) = (self.reg(i.a), self.reg(i.c));
        let kind = match site.targets[..] {
            [t] => ArrayKind::from_target(&t),
            _ => None,
        };
        let fits = match kind {
            Some(ArrayKind::Int) => self.ty(v) & T_INT != 0,
            Some(ArrayKind::Float) => self.ty(v) & T_NUM != 0,
            Some(ArrayKind::Values) => true,
            None => false,
        };
        if site.a == T_OBJ
            && site.b == T_INT
            && site.r & R_OUT == 0
            && !site.many
            && fits
            && let Some(kind) = kind
            && self.cx.opt.alloc
        {
            let maps = self
                .maps_for(obj, site)
                .filter(|maps| maps.iter().all(|m| Self::dense_array_map(*m)));
            if let Some(maps) = maps {
                self.check_maps(obj, &maps);
                if self.dead {
                    return false;
                }
                self.not_proto_or_shared(obj);
                let key = self.int(key);
                if self.dead {
                    return false;
                }
                let v = match kind {
                    ArrayKind::Int => self.int(v),
                    ArrayKind::Float => self.number(v),
                    ArrayKind::Values => v,
                };
                if self.dead {
                    return false;
                }
                let (ptr, len) = self.array_data(obj, kind);
                if self.dead {
                    return false;
                }
                self.push(key, Rep::Int);
                self.get(len);
                self.e(&[0x4F]);
                self.guard("index past the array");
                match kind {
                    ArrayKind::Int => {
                        self.get(ptr);
                        self.push(key, Rep::Int);
                        self.e(&[0x41, 2, 0x74, 0x6A]);
                        self.push(v, Rep::Int);
                        self.store32(0);
                    }
                    ArrayKind::Float => {
                        self.get(ptr);
                        self.push(key, Rep::Int);
                        self.e(&[0x41, 3, 0x74, 0x6A]);
                        self.push(v, Rep::F64);
                        self.mem(0x39, 3, 0);
                    }
                    ArrayKind::Values => {
                        let a = self.addr(obj);
                        let at = self.local(I32);
                        self.get(ptr);
                        self.push(key, Rep::Int);
                        self.e(&[0x41, 3, 0x74, 0x6A]);
                        self.tee(at);
                        self.load64(0);
                        self.i64c(Value::EMPTY.to_bits());
                        self.e(&[0x51]);
                        self.if_(I32);
                        self.array_proto_clean(a);
                        self.else_();
                        self.i32c(1);
                        self.end();
                        self.e(&[0x45]);
                        self.guard("hole in the array");
                        self.store_elem_value(a, at, key, v);
                    }
                }
                self.effect();
                return true;
            }
        }
        let out_kind = match site.targets[..] {
            [t] => ArrayKind::from_target(&t),
            [Target::Native(9), t] | [t, Target::Native(9)] => ArrayKind::from_target(&t),
            _ if site.targets.contains(&Target::Native(1))
                && site.targets.iter().all(|t| {
                    matches!(t, Target::Native(9) | Target::Native(2) | Target::Native(1))
                }) =>
            {
                Some(ArrayKind::Float)
            }
            _ => None,
        };
        let out_fits = match out_kind {
            Some(ArrayKind::Int) => self.ty(v) & T_INT != 0,
            Some(ArrayKind::Float) => self.ty(v) & T_NUM != 0,
            Some(ArrayKind::Values) => true,
            None => false,
        };
        if site.a == T_OBJ
            && site.b == T_INT
            && site.r & R_OUT != 0
            && site.r & R_ENGINE == 0
            && !site.many
            && out_fits
            && let Some(kind) = out_kind
            && self.cx.opt.alloc
        {
            let maps = self
                .maps_for(obj, site)
                .filter(|maps| maps.iter().all(|m| Self::dense_array_map(*m)));
            if let Some(maps) = maps {
                self.check_maps(obj, &maps);
                if self.dead {
                    return false;
                }
                self.not_proto_or_shared(obj);
                if self.dead {
                    return false;
                }
                let key = self.int(key);
                if self.dead {
                    return false;
                }
                let v = match kind {
                    ArrayKind::Int => self.int(v),
                    ArrayKind::Float => self.number(v),
                    ArrayKind::Values => v,
                };
                if self.dead {
                    return false;
                }
                let el = self.cx.el;
                let a = self.addr(obj);
                let (e, tag, ptr, len, cap, done) = (
                    self.local(I32),
                    self.local(I32),
                    self.local(I32),
                    self.local(I32),
                    self.local(I32),
                    self.local(I32),
                );
                self.i32c(0);
                self.set(done);
                self.elements(obj, e);
                self.get(e);
                self.load8(el.tag);
                self.set(tag);
                self.get(tag);
                self.i32c(el.tag_of(kind) as i32);
                self.e(&[0x46]);
                self.if_(VOID);
                self.get(e);
                self.load32(el.ptr);
                self.set(ptr);
                self.get(e);
                self.load32(el.len);
                self.set(len);
                self.get(e);
                self.load32(el.cap);
                self.set(cap);
                self.push(key, Rep::Int);
                self.get(len);
                self.e(&[0x49]);
                self.if_(VOID);
                match kind {
                    ArrayKind::Int => {
                        self.get(ptr);
                        self.push(key, Rep::Int);
                        self.e(&[0x41, 2, 0x74, 0x6A]);
                        self.push(v, Rep::Int);
                        self.store32(0);
                        self.i32c(1);
                        self.set(done);
                    }
                    ArrayKind::Float => {
                        self.get(ptr);
                        self.push(key, Rep::Int);
                        self.e(&[0x41, 3, 0x74, 0x6A]);
                        self.push(v, Rep::F64);
                        self.mem(0x39, 3, 0);
                        self.i32c(1);
                        self.set(done);
                    }
                    ArrayKind::Values => {
                        let at = self.local(I32);
                        self.get(ptr);
                        self.push(key, Rep::Int);
                        self.e(&[0x41, 3, 0x74, 0x6A]);
                        self.tee(at);
                        self.load64(0);
                        self.i64c(Value::EMPTY.to_bits());
                        self.e(&[0x51]);
                        self.if_(I32);
                        self.array_proto_clean(a);
                        self.else_();
                        self.i32c(1);
                        self.end();
                        self.if_(VOID);
                        self.store_elem_value(a, at, key, v);
                        self.i32c(1);
                        self.set(done);
                        self.end();
                    }
                }
                self.else_();
                self.push(key, Rep::Int);
                self.get(len);
                self.e(&[0x46]);
                self.get(len);
                self.get(cap);
                self.e(&[0x49]);
                self.e(&[0x71]);
                self.get(len);
                self.i32c(1_048_576);
                self.e(&[0x49, 0x71]);
                self.array_proto_clean(a);
                self.e(&[0x71]);
                self.if_(VOID);
                match kind {
                    ArrayKind::Int => {
                        self.get(ptr);
                        self.get(len);
                        self.e(&[0x41, 2, 0x74, 0x6A]);
                        self.push(v, Rep::Int);
                        self.store32(0);
                    }
                    ArrayKind::Float => {
                        self.get(ptr);
                        self.get(len);
                        self.e(&[0x41, 3, 0x74, 0x6A]);
                        self.push(v, Rep::F64);
                        self.mem(0x39, 3, 0);
                    }
                    ArrayKind::Values => {
                        let at = self.local(I32);
                        self.get(ptr);
                        self.get(len);
                        self.e(&[0x41, 3, 0x74, 0x6A]);
                        self.set(at);
                        self.store_elem_value(a, at, key, v);
                    }
                }
                self.get(e);
                self.get(len);
                self.i32c(1);
                self.e(&[0x6A]);
                self.store32(el.len);
                self.i32c(1);
                self.set(done);
                self.end();
                self.end();
                self.end();
                self.end();
                self.get(done);
                self.e(&[0x45]);
                self.if_(VOID);
                if self.improve {
                    self.spoiled();
                }
                self.tagged(obj);
                self.push(key, Rep::Int);
                self.e(&[0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
                if kind == ArrayKind::Float {
                    let f = self.local(F64);
                    self.push(v, Rep::F64);
                    self.tee(f);
                    self.get(f);
                    self.e(&[0x61]);
                    self.if_(I64);
                    self.get(f);
                    self.e(&[0xBD]);
                    self.else_();
                    self.i64c(wind::value::CANON_NAN);
                    self.end();
                } else {
                    self.tagged(v);
                }
                self.call("h_set_elem");
                self.set(done);
                self.end();
                self.get(done);
                self.e(&[0x45]);
                self.guard("keyed write needs the interpreter");
                self.mark_impure();
                self.effect();
                self.st.arrays.remove(&obj);
                return true;
            }
        }
        // One dense array whose elements are packed integers or doubles.
        let poly_dense = matches!(
            site.targets[..],
            [Target::Native(0), Target::Native(1)] | [Target::Native(1), Target::Native(0)]
        );
        if site.a == T_OBJ
            && site.b == T_INT
            && site.r & R_OUT == 0
            && !site.many
            && self.cx.opt.alloc
            && self.ty(v) & T_NUM != 0
            && poly_dense
        {
            let maps = self
                .maps_for(obj, site)
                .filter(|maps| maps.iter().all(|m| Self::dense_array_map(*m)));
            if let Some(maps) = maps {
                self.check_maps(obj, &maps);
                if self.dead {
                    return false;
                }
                self.not_proto(obj);
                if self.dead {
                    return false;
                }
                let key = self.int(key);
                if self.dead {
                    return false;
                }
                let is_int = self.ty(v) == T_INT;
                let num = self.number(v);
                if self.dead {
                    return false;
                }
                let el = self.cx.el;
                let (e, tag, ptr, len) = (
                    self.local(I32),
                    self.local(I32),
                    self.local(I32),
                    self.local(I32),
                );
                self.i32c(0);
                self.set(len);
                self.elements(obj, e);
                self.get(e);
                self.load8(el.tag);
                self.set(tag);
                self.get(e);
                self.load32(el.ptr);
                self.set(ptr);
                self.get(e);
                self.load32(el.len);
                self.set(len);
                self.end();
                self.push(key, Rep::Int);
                self.get(len);
                self.e(&[0x4F]);
                self.guard("index past the array");
                self.get(tag);
                self.i32c(el.f64s as i32);
                self.e(&[0x46]);
                self.if_(VOID);
                self.get(ptr);
                self.push(key, Rep::Int);
                self.e(&[0x41, 3, 0x74, 0x6A]);
                self.push(num, Rep::F64);
                self.mem(0x39, 3, 0);
                self.else_();
                self.get(tag);
                self.i32c(el.i32s as i32);
                self.e(&[0x47]);
                self.guard("array of another kind");
                if is_int {
                    self.get(ptr);
                    self.push(key, Rep::Int);
                    self.e(&[0x41, 2, 0x74, 0x6A]);
                    self.push(v, Rep::Int);
                    self.store32(0);
                } else {
                    let n = self.local(I32);
                    self.push(num, Rep::F64);
                    self.e(&[0xFC, 0x02]);
                    self.tee(n);
                    self.e(&[0xB7, 0xBD]);
                    self.push(num, Rep::F64);
                    self.e(&[0xBD, 0x52]);
                    self.if_(VOID);
                    if self.improve {
                        self.spoiled();
                    }
                    self.tagged(obj);
                    self.push(key, Rep::Int);
                    self.e(&[0xAD]);
                    self.i64c(TAG_INT32);
                    self.e(&[0x84]);
                    self.tagged(num);
                    self.call("h_set_elem");
                    self.e(&[0x45]);
                    self.guard("keyed write needs the interpreter");
                    self.else_();
                    self.get(ptr);
                    self.push(key, Rep::Int);
                    self.e(&[0x41, 2, 0x74, 0x6A]);
                    self.get(n);
                    self.store32(0);
                    self.end();
                }
                self.end();
                if !is_int {
                    self.mark_impure();
                    self.st.arrays.remove(&obj);
                }
                self.effect();
                return true;
            }
        }
        let typed_kind = match site.targets[..] {
            [t] => TypedKind::from_target(&t),
            _ => None,
        };
        let typed_fits = match typed_kind {
            Some(TypedKind::Uint8Clamped) => self.ty(v) & T_INT != 0,
            Some(_) => self.ty(v) & T_NUM != 0,
            None => false,
        };
        if site.a == T_OBJ
            && site.b == T_INT
            && !site.many
            && typed_fits
            && let Some(tk) = typed_kind
            && self.cx.opt.alloc
        {
            let maps = self
                .maps_for(obj, site)
                .filter(|maps| maps.iter().all(|m| meta_kind(*m) == 19 && m.0 != 1));
            if let Some(maps) = maps {
                self.check_maps(obj, &maps);
                if self.dead {
                    return false;
                }
                let key = self.int(key);
                if self.dead {
                    return false;
                }
                let val = match tk {
                    TypedKind::Uint8Clamped => self.int(v),
                    TypedKind::Float32 | TypedKind::Float64 => self.number(v),
                    _ => self.bit_operand(v, self.ty(v)),
                };
                if self.dead {
                    return false;
                }
                let (ptr, len) = self.typed_data(obj, tk, true);
                if self.dead {
                    return false;
                }
                let out = site.r & R_OUT != 0;
                if out {
                    self.push(key, Rep::Int);
                    self.get(len);
                    self.e(&[0x49]);
                    self.if_(VOID);
                } else {
                    self.push(key, Rep::Int);
                    self.get(len);
                    self.e(&[0x4F]);
                    self.guard("index past the typed array");
                }
                self.typed_addr(ptr, key, tk);
                match tk {
                    TypedKind::Int8 | TypedKind::Uint8 => {
                        self.push(val, Rep::Int);
                        self.mem(0x3A, 0, 0);
                    }
                    TypedKind::Uint8Clamped => {
                        let cl = self.local(I32);
                        self.i32c(0);
                        self.push(val, Rep::Int);
                        self.push(val, Rep::Int);
                        self.i32c(0);
                        self.e(&[0x48, 0x1B]);
                        self.tee(cl);
                        self.i32c(255);
                        self.get(cl);
                        self.i32c(255);
                        self.e(&[0x4C, 0x1B]);
                        self.mem(0x3A, 0, 0);
                    }
                    TypedKind::Int16 | TypedKind::Uint16 => {
                        self.push(val, Rep::Int);
                        self.mem(0x3B, 1, 0);
                    }
                    TypedKind::Int32 | TypedKind::Uint32 => {
                        self.push(val, Rep::Int);
                        self.store32(0);
                    }
                    TypedKind::Float32 => {
                        self.push(val, Rep::F64);
                        self.e(&[0xB6]);
                        self.mem(0x38, 2, 0);
                    }
                    TypedKind::Float64 => {
                        self.push(val, Rep::F64);
                        self.mem(0x39, 3, 0);
                    }
                }
                if out {
                    self.end();
                }
                self.effect();
                return true;
            }
        }
        if !self.cx.opt.alloc || site.r & R_ENGINE != 0 {
            return false;
        }
        let helper = if site.maps.iter().all(|m| meta_kind(*m) == 1) {
            if site.b == T_STR {
                "h_set_named"
            } else if site.b == T_SYM || site.b == (T_STR | T_SYM) {
                "h_set_symbol"
            } else {
                "h_set_elem"
            }
        } else {
            "h_set_elem"
        };
        if site.a != T_OBJ {
            return false;
        }
        let dict_only = !site.maps.is_empty() && site.maps.iter().all(|m| m.0 == 1);
        self.object(obj);
        if self.dead {
            return false;
        }
        self.mark_impure();
        let mono_update = helper == "h_set_symbol"
            || (helper == "h_set_named"
                && !self.st.fresh.contains(&obj)
                && site.maps.len() == 1
                && site.maps[0].0 >= 6);
        if mono_update && !dict_only {
            self.set_keyed_inline(obj, key, v, self.cx.call_any + 13);
            return true;
        }
        self.tagged(obj);
        self.tagged(key);
        self.tagged(v);
        if (helper == "h_set_named" || helper == "h_set_symbol") && !dict_only {
            self.op1(0x10, self.cx.call_any + 3);
        } else {
            self.call(helper);
        }
        self.e(&[0x45]);
        self.guard("keyed write needs the interpreter");
        // The write may have given any object a new shape or storage.
        self.effect();
        let s = &mut self.st;
        s.maps.clear();
        s.loads.retain(|k, _| k.0 == CELL);
        s.moved();
        s.arrays.clear();
        s.typed.clear();
        true
    }
    pub(super) fn set_upval(&mut self, i: &Ins, f: usize) {
        let v = self.reg(i.a);
        self.effect();
        // Another function's slot can name the same cell, so every remembered upvalue goes.
        if self.cx.fun(f).profile.multi {
            let abs = self.cx.abs;
            let (_, ups) = self.closure_ups();
            let raw = self.local(I32);
            self.get(ups);
            self.load32(4 * i.bx as u32);
            self.set(raw);
            let cell = self.local(I32);
            self.abs32(abs.upvalues);
            self.get(raw);
            self.i32c(abs.upvalue_stride as i32);
            self.e(&[0x6C, 0x6A]);
            self.set(cell);
            let word = self.local(I64);
            self.get(cell);
            self.load64(0);
            self.set(word);
            self.get(word);
            self.i64c(1u64 << 48);
            self.e(&[0x54]);
            self.if_(VOID);
            self.abs32(abs.regs_ptr);
            self.get(word);
            self.e(&[0xA7, 0x41, 3, 0x74, 0x6A]);
            self.tagged(v);
            self.store64(0);
            self.else_();
            if self.needs_note(v) {
                let clean = (abs.upvalues_clean, abs.upvalues_clean_len);
                self.note_slot(raw, clean, |b| {
                    b.get(raw);
                    b.call("h_wrote_upvalue");
                });
            }
            self.get(cell);
            self.tagged(v);
            self.i64c(TAG_DEAD);
            self.e(&[0x85]);
            self.store64(0);
            let watched = (abs.watched, abs.watched_len);
            self.note_slot(raw, watched, |b| {
                b.get(raw);
                b.i32c(abs.upvalue_stride as i32);
                b.e(&[0x6C]);
                b.call("h_cell_written");
            });
            self.end();
            self.st.loads.retain(|k, _| k.0 != CELL);
            self.st.oks.clear();
            return;
        }
        let (slot, _) = self.cx.up_slot(f, i.bx);
        if self.needs_note(v) {
            let raw = self.local(I32);
            self.abs32(slot + UP_CELL);
            self.set(raw);
            let clean = (self.cx.abs.upvalues_clean, self.cx.abs.upvalues_clean_len);
            self.note_slot(raw, clean, |b| {
                b.get(raw);
                b.call("h_wrote_upvalue");
            });
        }
        self.up_address(slot);
        self.tagged(v);
        self.i64c(TAG_DEAD);
        self.e(&[0x85]);
        self.store64(0);
        self.abs32(slot + UP_WATCHED);
        self.if_(VOID);
        self.abs32(slot);
        self.call("h_cell_written");
        self.end();
        self.st.loads.retain(|k, _| k.0 != CELL);
        self.st.oks.clear();
        if self.cx.opt.facts {
            self.st.loads.insert((CELL, slot), v);
        }
    }

    /// Restores the engine's view of the stack before the function returns.
    pub(super) fn leave_frame(&mut self) {
        let f = self.frames.last().expect("a frame");
        if f.code.captured != Regs::default() {
            self.abs32(self.cx.abs.open_upvals_top);
            self.get(L_BASE);
            self.e(&[0x4F]);
            self.if_(VOID);
            self.get(L_BASE);
            self.call("h_close");
            self.end();
        }
        if self.st.flen != Some(0) {
            self.i32c(0);
            self.get(L_DEPTH);
            self.store32(self.cx.abs.frames_len);
        }
    }

    /// Has the link data put a constant where compiled code and its helpers read it.
    fn constant_in_memory(&mut self, f: usize, index: usize) {
        let c = self.cx.fun(f).body.consts[index];
        if c.is_gc_managed() {
            self.constant(f, index);
            return;
        }
        let m = self.cx.meta_of(f);
        let numbers = &mut self.cx.meta.fns[m].numbers;
        let entry = (index as u32, c.to_bits());
        if !numbers.contains(&entry) {
            numbers.push(entry);
        }
    }
    pub(super) fn constant(&mut self, f: usize, index: usize) -> V {
        let c = self.cx.fun(f).body.consts[index];
        if !c.is_gc_managed() {
            return self.konst(c.to_bits());
        }
        let m = self.cx.meta_of(f);
        let at = self.cx.meta.fns[m].consts + 8 * index as u32;
        let text = self.cx.fun(f).strings.get(&index).cloned();
        if let Some(text) = text {
            let name = self.cx.name_id(text.clone());
            let strings = &mut self.cx.meta.fns[m].strings;
            if !strings.contains(&(index as u32, name)) {
                strings.push((index as u32, name));
            }
            return self.lazy(T_STR, Def::Str(at, text));
        }
        self.cx.meta.fns[m].by_code = true;
        self.i32c(0);
        self.load64(at);
        self.take(Rep::Tagged, type_of(c))
    }
    /// Pushes the id of the running closure.
    pub(super) fn closure_id(&mut self) {
        self.closure_of(self.frames.len() - 1);
    }
    pub(super) fn closure_of(&mut self, k: usize) {
        if k == 0 {
            self.get(L_CLOSURE);
        } else if let Some(v) = self.frames[k].closure {
            self.push(v, Rep::Obj);
        } else {
            let m = self.cx.meta_of(self.frames[k].f);
            self.abs32(self.cx.meta.fns[m].env + 4);
        }
    }
    /// Resolves a small (`1..=5`) packed `UpvalListId` in `raw` to its `UpvalId` slice pointer.
    pub(super) fn upval_list_small(&mut self, raw: u32) -> u32 {
        let out = self.local(I32);
        self.abs32(self.cx.abs.upval_chunks);
        self.get(raw);
        self.i32c(9);
        self.e(&[0x76, 0x41, 2, 0x74, 0x6A]);
        self.load32(0);
        self.get(raw);
        self.i32c(3);
        self.e(&[0x76, 0x41, 63, 0x71, 0x41, 2, 0x74, 0x6A]);
        self.set(out);
        out
    }
    /// Resolves the `UpvalId` slice pointer of closure `ObjectId` in `obj`, inlining small slabs.
    pub(super) fn closure_ups_of_raw(&mut self, obj: u32) -> u32 {
        let abs = self.cx.abs;
        let (a, raw, out) = (self.local(I32), self.local(I32), self.local(I32));
        self.abs32(abs.cells_ptr);
        self.get(obj);
        self.i32c(4);
        self.e(&[0x74, 0x6A]);
        self.tee(a);
        self.load32(24);
        self.i32c(i32::from(wind::heap::FLAG_INLINE_UPVALS));
        self.e(&[0x71]);
        self.if_(I32);
        self.get(a);
        self.load32(16);
        self.else_();
        self.abs32(abs.closures);
        self.get(a);
        self.load32(16);
        self.i32c(abs.closure_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.load32(abs.closure_ups);
        self.end();
        self.tee(raw);
        self.i32c(7);
        self.e(&[0x71, 0x41, 1, 0x6B, 0x41, 5, 0x49]);
        self.if_(VOID);
        let small = self.upval_list_small(raw);
        self.get(small);
        self.set(out);
        self.else_();
        self.get(obj);
        self.call("h_closure_ups");
        self.set(out);
        self.end();
        out
    }
    /// The running closure's upvalue-number list, cached per frame.
    fn closure_ups(&mut self) -> (u32, u32) {
        let who = self
            .frames
            .last()
            .expect("a frame")
            .closure
            .map_or(0, |v| v + 1);
        let ups = match self.st.ups.get(&who) {
            Some(&l) => l,
            None => {
                let obj = self.local(I32);
                self.closure_id();
                self.set(obj);
                let l = self.closure_ups_of_raw(obj);
                self.st.ups.insert(who, l);
                l
            }
        };
        (who, ups)
    }
    /// Reads the value in the upvalue cell at `cell`: through its register when open, else XORed.
    pub(super) fn cell_read(&mut self, cell: u32, ty: u16) -> V {
        let abs = self.cx.abs;
        let word = self.local(I64);
        self.get(cell);
        self.load64(0);
        self.set(word);
        self.get(word);
        self.i64c(1u64 << 48);
        self.e(&[0x54]);
        self.if_(I64);
        self.abs32(abs.regs_ptr);
        self.get(word);
        self.e(&[0xA7, 0x41, 3, 0x74, 0x6A]);
        self.load64(0);
        self.else_();
        self.get(word);
        self.i64c(TAG_DEAD);
        self.e(&[0x85]);
        self.end();
        self.take(Rep::Tagged, ty)
    }
    /// Reads an upvalue through the closure, for functions that have several closures.
    pub(super) fn upval_of_many(&mut self, index: usize) -> V {
        let who = self
            .frames
            .last()
            .expect("a frame")
            .closure
            .map_or(0, |v| v + 1);
        let key = (CELL, 0x8000_0000 | who << 10 | index as u32);
        if let Some(&v) = self.st.loads.get(&key) {
            return v;
        }
        let abs = self.cx.abs;
        let (_, ups) = self.closure_ups();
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
    /// Pushes the address of the value in the cell that an upvalue slot names.
    pub(super) fn up_address(&mut self, slot: u32) {
        self.abs32(self.cx.abs.upvalues);
        self.abs32(slot);
        self.e(&[0x6A]);
    }
    /// Reads a top-level variable.
    pub(super) fn global(&mut self, name: &Rc<str>) -> Option<V> {
        let (index, at, changes) = self.cx.global(name);
        if let Some(&v) = self.st.loads.get(&(GLOBAL, at)) {
            return Some(v);
        }
        let abs = self.cx.abs;
        let v = self.val(Rep::Tagged, T_ANY & !T_EMPTY, Def::Plain);
        let out = self.vals[v as usize].local;
        let nothing = self.local(I32);
        let ask = self
            .improve
            .then(|| self.cx.question(Question::Global, at, 0));
        if let Some(q) = ask {
            self.i32c(0);
            self.set(nothing);
            self.unless_noted(q, nothing, out);
        }
        let slow = |b: &mut Self| {
            b.i32c(index as i32);
            b.call("h_global");
            b.tee(out);
            b.i64c(SENTINEL);
            b.e(&[0x51]);
            b.guard("global needs the interpreter");
        };
        if changes {
            let place = self.local(I32);
            self.abs32(at);
            self.tee(place);
            self.i32c(NO_PLACE as i32);
            self.e(&[0x46]);
            self.if_(VOID);
            slow(self);
            self.else_();
            self.abs32(abs.globals_ptr);
            self.get(place);
            self.e(&[0x6A]);
            self.load64(abs.global_value);
            self.tee(out);
            self.i64c(Value::EMPTY.to_bits());
            self.e(&[0x51]);
            self.guard("global needs the interpreter");
            self.end();
        } else {
            self.abs32(at);
            self.if_(VOID);
            self.i32c(0);
            self.load64(at + GLOBAL_VALUE);
            self.set(out);
            self.else_();
            slow(self);
            self.end();
        }
        if let Some(q) = ask {
            self.noted(q, nothing, out);
        }
        if self.dead {
            return None;
        }
        if self.cx.opt.facts {
            self.st.loads.insert((GLOBAL, at), v);
        }
        Some(v)
    }
    /// Writes a top-level variable. A cached binding that is a plain data slot is written
    /// directly; anything else calls `h_set_global_slot`.
    pub(super) fn set_global(&mut self, name: u32, v: V) {
        let abs = self.cx.abs;
        let may_gc = self.needs_note(v);
        let vbits = self.local(I64);
        self.tagged(v);
        self.set(vbits);
        let (mode, bind, entry) = (self.local(I32), self.local(I32), self.local(I32));
        for l in [mode, bind, entry] {
            self.i32c(0);
            self.set(l);
        }
        let probe = self.local(I32);
        self.abs32(abs.set_global_cache);
        self.i32c(((name & 63) << 3) as i32);
        self.e(&[0x6A]);
        self.tee(probe);
        self.load32(0);
        self.i32c(name as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        let slot = self.local(I32);
        self.get(probe);
        self.load32(4);
        self.set(slot);
        self.abs32(abs.globals_ptr);
        self.get(slot);
        self.e(&[0x6A]);
        self.tee(bind);
        self.load64(abs.global_value);
        self.i64c(Value::EMPTY.to_bits());
        self.e(&[0x52]);
        self.if_(VOID);
        let place = self.local(I32);
        self.get(bind);
        self.mem(0x2F, 1, abs.global_place);
        self.tee(place);
        self.i32c(GLOBAL_BARE as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.i32c(1);
        self.set(mode);
        self.else_();
        if !may_gc {
            self.dict_global_write(abs, bind, place, mode, entry);
        }
        self.end();
        self.end();
        self.end();
        self.get(mode);
        self.e(&[0x45]);
        self.if_(I32);
        self.i32c(name as i32);
        self.get(vbits);
        self.call("h_set_global_slot");
        self.else_();
        self.get(bind);
        self.get(vbits);
        self.store64(abs.global_value);
        self.get(mode);
        self.i32c(2);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(entry);
        self.get(vbits);
        self.store64(abs.entry_value);
        self.end();
        self.i32c(1);
        self.end();
        self.e(&[0x45]);
        self.guard("global write needs the interpreter");
        self.effect();
        self.st.loads.retain(|k, _| k.0 != GLOBAL);
    }
    /// Sets `mode` to 2 and `entry` to the dictionary entry when `place` can take a value.
    fn dict_global_write(&mut self, abs: Abs, bind: u32, place: u32, mode: u32, entry: u32) {
        let (g, hdr, dict, e) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        self.get(place);
        self.i32c(GLOBAL_WATCHED as i32);
        self.e(&[0x49]);
        self.if_(VOID);
        self.abs32(abs.global_object);
        self.set(g);
        self.get(g);
        self.i32c(0);
        self.e(&[0x47]);
        self.if_(VOID);
        self.abs32(abs.cells_ptr);
        self.get(g);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.tee(hdr);
        self.load32(24);
        self.i32c((0xFF << 16) | IS_PROTO as i32);
        self.e(&[0x71]);
        self.i32c((ObjectKind::Ordinary.as_u8() as i32) << 16);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(hdr);
        self.load32(0);
        self.i32c(ShapeId::DICT.0 as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.abs32(abs.dicts);
        self.get(hdr);
        self.load32(12);
        self.i32c(abs.dict_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.set(dict);
        self.get(place);
        self.get(dict);
        self.load32(abs.dict_count);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(dict);
        self.load32(abs.dict_entries);
        self.get(place);
        self.i32c(abs.entry_size as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(e);
        self.load32(abs.entry_atom);
        self.get(bind);
        self.load32(abs.global_atom);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(e);
        self.load8(abs.entry_flags);
        self.i32c((PropertyFlags::WRITABLE.0 | PropertyFlags::ACCESSOR.0) as i32);
        self.e(&[0x71]);
        self.i32c(PropertyFlags::WRITABLE.0 as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.i32c(2);
        self.set(mode);
        self.get(e);
        self.set(entry);
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
    }
    pub(super) fn upval(&mut self, f: usize, index: usize) -> V {
        if self.cx.fun(f).profile.multi {
            return self.upval_of_many(index);
        }
        let (slot, _) = self.cx.up_slot(f, index);
        if let Some(&v) = self.st.loads.get(&(CELL, slot)) {
            return v;
        }
        self.up_address(slot);
        self.load64(0);
        self.i64c(TAG_DEAD);
        self.e(&[0x85]);
        let v = self.take(Rep::Tagged, T_ANY);
        self.vals[v as usize].def = Def::Up(f, index);
        if self.cx.opt.facts {
            self.st.loads.insert((CELL, slot), v);
        }
        v
    }

    // ------------------------------------------------------------ one instruction in the engine
    /// Remembers loops whose code this fallback runs, so their back edges check the heap.
    fn mark_impure(&mut self) {
        let f = self.frames.last().expect("a frame");
        let (fnum, rank) = (f.f, f.rank);
        let mut hits = Vec::new();
        for (&h, l) in &f.code.loops {
            if (!l.allocs || !l.effects) && (f.code.rank[&h]..=l.last).contains(&rank) {
                hits.push(h);
            }
        }
        for h in hits {
            if self.cx.impure.insert((fnum, h)) {
                self.retry = true;
            }
        }
    }
    /// Runs the instruction in Rust on registers in memory. Leaves the next pc in a local.
    pub(super) fn run_op(&mut self, i: &Ins) -> u32 {
        self.mark_impure();
        let (uses, defs) = i.operands().unwrap_or_default();
        let win = self.win();
        let captured = self.frames.last().expect("a frame").code.captured;
        for r in uses {
            if !captured.has(r) && r < self.st.regs.len() {
                let v = self.st.regs[r];
                self.spill(win + r as u32, v);
            }
        }
        self.flush(i);
        self.push_frames(i.next);
        self.get(L_BASE);
        if win != 0 {
            self.i32c(win as i32);
            self.e(&[0x6A]);
        }
        self.get(L_DEPTH);
        self.i32c(i.pc as i32);
        self.call("h_op");
        let next = self.local(I32);
        self.tee(next);
        self.i32c(0);
        self.e(&[0x48]);
        let stub = self.stub(Stub::Finished);
        self.leave_if(stub);
        self.ran_code(i.clobbers_above().map(|r| win + r as u32));
        for d in defs {
            self.st.homes.remove(&(win + d as u32));
        }
        next
    }
    pub(super) fn slow_op(&mut self, i: &Ins) {
        self.run_op(i);
        for d in i.operands().unwrap_or_default().1 {
            self.reload(d);
        }
    }
    /// Takes a register from memory after the engine wrote it.
    pub(super) fn reload(&mut self, d: usize) {
        let f = self.frames.last().expect("a frame");
        if f.code.captured.has(d) {
            return;
        }
        let h = f.win + d as u32;
        let p = self.p();
        self.get(p);
        self.load64(8 * h);
        let v = self.take(Rep::Tagged, T_ANY);
        self.st.homes.insert(h, v);
        self.st.regs[d] = v;
    }

    // ------------------------------------------------------------ numbers and comparisons
    /// Whether `reg` feeds only sums and differences that end in a bitwise truncation.
    fn feeds_int32_trunc(&self, start_next: usize, reg: usize) -> bool {
        let code = &self.frames.last().expect("a frame").code;
        if code.has_handlers {
            return false;
        }
        let mut cur = reg;
        let mut pc = start_next;
        for _ in 0..16 {
            if code.captured.has(cur) || code.rank.contains_key(&pc) {
                return false;
            }
            let Some(ins) = code.ins.get(&pc) else {
                return false;
            };
            if ins.flow() != Flow::Next {
                return false;
            }
            let (uses, defs) = ins.operands().unwrap_or_default();
            if !uses.contains(&cur) {
                // Skip independent side-effect-free arithmetic/loads before the next use of `cur`.
                let pure = ins.is(ExtOp::BitNot)
                    || matches!(
                        ins.op,
                        Opcode::Mov
                            | Opcode::LoadPrim
                            | Opcode::LoadSmi
                            | Opcode::LoadConst
                            | Opcode::Add
                            | Opcode::Sub
                            | Opcode::Mul
                            | Opcode::Div
                            | Opcode::Mod
                            | Opcode::Neg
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
                            | Opcode::AddIntImm
                            | Opcode::UpdateNumeric
                            | Opcode::BinaryConst
                    );
                if pure && !defs.contains(&cur) {
                    let s = self.site(ins.pc);
                    let safe = matches!(
                        ins.op,
                        Opcode::Mov | Opcode::LoadPrim | Opcode::LoadSmi | Opcode::LoadConst
                    ) || (if ins.is(ExtOp::BitNot)
                        || matches!(
                            ins.op,
                            Opcode::Neg
                                | Opcode::BitAndImm
                                | Opcode::BitOrImm
                                | Opcode::BitXorImm
                                | Opcode::ShlImm
                                | Opcode::ShrImm
                                | Opcode::UshrImm
                                | Opcode::AddIntImm
                        ) {
                        s.a & !T_NUM == 0
                    } else {
                        s.a & !T_NUM == 0 && s.b & !T_NUM == 0
                    });
                    if safe {
                        pc = ins.next;
                        continue;
                    }
                }
                return false;
            }
            let dst = defs.first().copied();
            if dst != Some(cur) && code.live_at(ins.next).has(cur) {
                return false;
            }
            let site = self.site(ins.pc);
            let numeric = site.a != 0 && site.b != 0 && (site.a | site.b) & !T_NUM == 0;
            match ins.op {
                Opcode::Mov => {
                    cur = ins.a;
                    pc = ins.next;
                }
                Opcode::Add | Opcode::Sub => {
                    let ok = if ins.b == cur && ins.c == cur {
                        site.a != 0 && site.a & !T_NUM == 0
                    } else if ins.b == cur {
                        site.a != 0 && site.a & !T_NUM == 0 && site.b == T_INT
                    } else {
                        site.b != 0 && site.b & !T_NUM == 0 && site.a == T_INT
                    };
                    if !ok {
                        return false;
                    }
                    cur = ins.a;
                    pc = ins.next;
                }
                Opcode::AddIntImm => {
                    if site.a == 0 || site.a & !T_NUM != 0 {
                        return false;
                    }
                    cur = ins.a;
                    pc = ins.next;
                }
                Opcode::BinaryConst => {
                    let raw = ins.c as u8 & !BINARY_CONST_LEFT;
                    let left_const = ins.c as u8 & BINARY_CONST_LEFT != 0;
                    match BinaryConstOp::from_u8(raw) {
                        Some(
                            BinaryConstOp::Add | BinaryConstOp::Sub | BinaryConstOp::NumericSub,
                        ) => {
                            let ok = ins.b == cur
                                && if left_const {
                                    site.a == T_INT && site.b != 0 && site.b & !T_NUM == 0
                                } else {
                                    site.a != 0 && site.a & !T_NUM == 0 && site.b == T_INT
                                };
                            if !ok {
                                return false;
                            }
                            cur = ins.a;
                            pc = ins.next;
                        }
                        Some(
                            BinaryConstOp::BitAnd
                            | BinaryConstOp::BitOr
                            | BinaryConstOp::BitXor
                            | BinaryConstOp::Shl
                            | BinaryConstOp::Shr
                            | BinaryConstOp::Ushr,
                        ) => return numeric,
                        _ => return false,
                    }
                }
                Opcode::AddWrap => return numeric,
                Opcode::BitAnd
                | Opcode::BitOr
                | Opcode::BitXor
                | Opcode::Shl
                | Opcode::Shr
                | Opcode::Ushr => return numeric,
                // An unsampled site (a == 0) still truncates whatever the wrapped sum holds.
                Opcode::BitAndImm
                | Opcode::BitOrImm
                | Opcode::BitXorImm
                | Opcode::ShlImm
                | Opcode::ShrImm
                | Opcode::UshrImm => return site.a & !T_NUM == 0,
                Opcode::Ext if ins.is(ExtOp::BitNot) => {
                    return site.a != 0 && site.a & !T_NUM == 0;
                }
                _ => return false,
            }
        }
        false
    }
    /// Fuses a string `Add` with the next `Add` into one `h_concat3` call. The later instruction
    /// then only adds the result and an empty string, so no string is made in between.
    fn concat3(&mut self, i: &Ins, site: &Site) -> bool {
        if self.dead || !self.cx.opt.alloc || site.r & R_GENERAL != 0 || i.flow() != Flow::Next {
            return false;
        }
        let f = self.frames.last().expect("a frame").f;
        let code = self.frames.last().expect("a frame").code.clone();
        let next = i.next;
        if code.rank.contains_key(&next) {
            return false;
        }
        let Some(i2) = code.ins.get(&next).copied() else {
            return false;
        };
        if i2.op != Opcode::Add {
            return false;
        }
        let left = i2.b == i.a;
        let right = i2.c == i.a;
        if left == right {
            return false;
        }
        let caught = {
            let fun = self.cx.fun(f);
            let covers = |pc: usize| {
                let pc = pc as u32;
                fun.body
                    .handlers()
                    .iter()
                    .any(|h| (h.try_start..h.try_end).contains(&pc))
            };
            covers(i.pc) || covers(i2.pc)
        };
        if caught {
            return false;
        }
        let rc = if left { i2.c } else { i2.b };
        if code.captured.has(i.a) || code.captured.has(rc) {
            return false;
        }
        let live = self.frames.last().expect("a frame").live_at(i2.next);
        if (i2.a != i.a && live.has(i.a)) || (rc != i2.a && live.has(rc)) {
            return false;
        }
        let (tl, tr) = (self.reg_ty(i.b), self.reg_ty(i.c));
        let (sl, sr) = (
            if site.a == 0 { tl } else { site.a },
            if site.b == 0 { tr } else { site.b },
        );
        let prim = T_STR | T_INT | T_F64 | T_BOOL | T_NULL | T_UNDEF;
        if (sl | sr) & !prim != 0 || (sl != T_STR && sr != T_STR) {
            return false;
        }
        let s2 = self.site(next);
        if s2.r & R_GENERAL != 0 {
            return false;
        }
        let (r1_ty, c_ty) = if left { (s2.a, s2.b) } else { (s2.b, s2.a) };
        if r1_ty != 0 && r1_ty != T_STR {
            return false;
        }
        let tc = if c_ty == 0 { self.reg_ty(rc) } else { c_ty };
        if tc == 0 || tc & !prim != 0 {
            return false;
        }
        if right {
            let st = if sl == T_STR { tl } else { tr };
            if (tc != T_STR && sl != T_STR) || (st & T_STR) == 0 {
                return false;
            }
        }
        let (l, r) = (self.reg(i.b), self.reg(i.c));
        if matches!(&self.vals[l as usize].def, Def::Str(_, t) if t.is_empty())
            || matches!(&self.vals[r as usize].def, Def::Str(_, t) if t.is_empty())
        {
            return false;
        }
        let c = self.reg(rc);
        if right {
            // The helper joins `c + a + b`; this checks that `a + b` is a string join here.
            let sv = if sl == T_STR { l } else { r };
            if self.ty(sv) != T_STR && !self.is_string(sv) {
                return true;
            }
        }
        let (first, second, third) = if left { (l, r, c) } else { (c, l, r) };
        self.mark_impure();
        self.tagged(first);
        self.tagged(second);
        self.tagged(third);
        self.call("h_concat3");
        let v = self.take(Rep::Tagged, T_STR);
        self.tagged(v);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("not a plain concatenation");
        let empty = self.konst(Value::from_string(StringId::EMPTY).to_bits());
        self.vals[empty as usize].def = Def::Str(0, std::rc::Rc::from(""));
        self.set_reg(i.a, v);
        self.set_reg(rc, empty);
        true
    }
    pub(super) fn arith(&mut self, i: &Ins, op: Arith, l: V, r: V, site: &Site) {
        let (tl, tr) = (self.ty(l), self.ty(r));
        let (sl, sr) = (
            if site.a == 0 { tl } else { site.a },
            if site.b == 0 { tr } else { site.b },
        );
        if !self.dead
            && matches!(op, Arith::Add | Arith::Sub)
            && ((sl == T_INT && sr == T_INT) || (tl == T_INT && tr == T_INT))
            && self.feeds_int32_trunc(i.next, i.a)
        {
            let (l, r) = (self.int(l), self.int(r));
            if self.dead {
                return;
            }
            self.push(l, Rep::Int);
            self.push(r, Rep::Int);
            self.e(&[if op == Arith::Add { 0x6A } else { 0x6B }]);
            let v = self.take(Rep::Int, T_INT);
            self.set_reg(i.a, v);
            return;
        }
        let ints = sl == T_INT && sr == T_INT && site.r & R_OVERFLOW == 0;
        let step = match (op, self.cint(l), self.cint(r)) {
            (Arith::Add, None, Some(c)) => Some((l, c, false)),
            (Arith::Add, Some(c), None) => Some((r, c, false)),
            (Arith::Sub, None, Some(c)) => Some((l, c, true)),
            _ => None,
        };
        if ints && let Some((x, c, sub)) = step {
            let x = self.int(x);
            if self.dead {
                return;
            }
            if c == 0 {
                self.set_reg(i.a, x);
                return;
            }
            // One guard catches the boundary where the integer leaves `i32`.
            let (bound, cmp) = if sub {
                let bound = if c > 0 {
                    i32::MIN.checked_add(c)
                } else {
                    i32::MAX.checked_add(c)
                };
                (bound, if c > 0 { 0x48 } else { 0x4A })
            } else {
                let bound = if c > 0 {
                    i32::MAX.checked_sub(c)
                } else {
                    i32::MIN.checked_sub(c)
                };
                (bound, if c > 0 { 0x4A } else { 0x48 })
            };
            if let Some(bound) = bound {
                self.push(x, Rep::Int);
                self.i32c(bound);
                self.e(&[cmp]);
                self.guard("integer overflow");
            }
            self.push(x, Rep::Int);
            self.i32c(c);
            self.e(&[if sub { 0x6B } else { 0x6A }]);
            let v = self.take(Rep::Int, T_INT);
            self.set_reg(i.a, v);
            return;
        }
        if ints && matches!(op, Arith::Add | Arith::Sub | Arith::Mul) {
            let (l, r) = (self.int(l), self.int(r));
            if self.dead {
                return;
            }
            let wide = self.local(I64);
            self.push(l, Rep::Int);
            self.e(&[0xAC]);
            self.push(r, Rep::Int);
            self.e(&[
                0xAC,
                match op {
                    Arith::Add => 0x7C,
                    Arith::Sub => 0x7D,
                    Arith::Mul | Arith::Div | Arith::Mod => 0x7E,
                },
            ]);
            self.tee(wide);
            self.e(&[0xA7]);
            let v = self.take(Rep::Int, T_INT);
            self.push(v, Rep::Int);
            self.e(&[0xAC]);
            self.get(wide);
            self.e(&[0x52]);
            if op == Arith::Mul {
                self.push(v, Rep::Int);
                self.e(&[0x45]);
                self.push(l, Rep::Int);
                self.push(r, Rep::Int);
                self.e(&[0x72]);
                self.i32c(0);
                self.e(&[0x48, 0x71, 0x72]);
            }
            self.guard("integer overflow");
            self.set_reg(i.a, v);
            return;
        }
        if ints && op == Arith::Mod {
            let (l, r) = (self.int(l), self.int(r));
            if self.dead {
                return;
            }
            self.push(l, Rep::Int);
            self.i32c(0);
            self.e(&[0x48]);
            self.push(r, Rep::Int);
            self.i32c(0);
            self.e(&[0x4C, 0x72]);
            self.guard("remainder of a negative number");
            self.push(l, Rep::Int);
            self.push(r, Rep::Int);
            self.e(&[0x6F]);
            let v = self.take(Rep::Int, T_INT);
            self.set_reg(i.a, v);
            return;
        }
        if sl & !T_NUM == 0 && sr & !T_NUM == 0 && (sl | sr) != 0 {
            let (l, r) = (self.number(l), self.number(r));
            if self.dead {
                return;
            }
            self.push(l, Rep::F64);
            self.push(r, Rep::F64);
            if op == Arith::Mod {
                self.call("h_fmod");
            } else {
                self.e(&[match op {
                    Arith::Add => 0xA0,
                    Arith::Sub => 0xA1,
                    Arith::Mul => 0xA2,
                    Arith::Div | Arith::Mod => 0xA3,
                }]);
            }
            let v = self.take(Rep::F64, T_NUM);
            self.set_reg(i.a, v);
            return;
        }
        for (x, s, seen) in [(l, r, sl), (r, l, sr)] {
            if let Def::Str(_, text) = &self.vals[s as usize].def
                && op == Arith::Add
                && text.is_empty()
                && (seen == T_STR || self.ty(x) == T_STR)
            {
                if self.is_string(x) {
                    self.set_reg(i.a, x);
                }
                return;
            }
        }
        let concat = (sl | sr) & T_STR != 0
            && ((sl | sr) & !(T_STR | T_INT) == 0
                || (sl == T_STR || sr == T_STR)
                    && (sl | sr) & !(T_STR | T_INT | T_BOOL | T_NULL | T_UNDEF) == 0);
        if op == Arith::Add && self.cx.opt.alloc && concat {
            let empty = Value::from_string(StringId::EMPTY).to_bits();
            let (ka, kb) = (
                matches!(&self.vals[l as usize].def, Def::Str(_, t) if !t.is_empty()),
                matches!(&self.vals[r as usize].def, Def::Str(_, t) if !t.is_empty()),
            );
            let strings = tl == T_STR && tr == T_STR;
            self.mark_impure();
            // An empty string operand returns the other string, skipping the helper call.
            if strings && !(ka && kb) {
                let out = self.local(I64);
                if ka {
                    self.tagged(r);
                    self.tee(out);
                    self.i64c(empty);
                    self.e(&[0x51]);
                    self.if_(I64);
                    self.tagged(l);
                    self.else_();
                    self.tagged(l);
                    self.get(out);
                    self.call("h_concat");
                    self.end();
                } else {
                    self.tagged(l);
                    self.tee(out);
                    self.i64c(empty);
                    self.e(&[0x51]);
                    self.if_(I64);
                    self.tagged(r);
                    self.else_();
                    if kb {
                        self.get(out);
                        self.tagged(r);
                        self.call("h_concat");
                    } else {
                        self.tagged(r);
                        self.i64c(empty);
                        self.e(&[0x51]);
                        self.if_(I64);
                        self.get(out);
                        self.else_();
                        self.get(out);
                        self.tagged(r);
                        self.call("h_concat");
                        self.end();
                    }
                    self.end();
                }
            } else {
                self.tagged(l);
                self.tagged(r);
                self.call("h_concat");
            }
            let v = self.take(
                Rep::Tagged,
                if tl == T_STR || tr == T_STR {
                    T_STR
                } else {
                    T_STR | T_NUM
                },
            );
            self.tagged(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("not a plain concatenation");
            self.set_reg(i.a, v);
            return;
        }
        self.slow_op(i);
    }
}
