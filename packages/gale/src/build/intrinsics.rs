// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Builtins that compiled code does itself or through one helper.
use super::*;

/// Constant exponents of `x ** exp` or `Math.pow(x, exp)` that `emit_pow` shortcuts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PowExp {
    Zero,
    One,
    Two,
    Three,
    Four,
    Inv,
    Half,
}

/// The callback and call window that one compiled `each` has in common.
struct EachCb<'a> {
    virtual_cb: Option<&'a (usize, Box<[Option<V>]>)>,
    index: usize,
    env: u32,
    g_max_regs: u16,
    params: usize,
    multi: bool,
    strict: bool,
    arrow: bool,
    name: &'a str,
    win: u32,
    nframes: usize,
    above: u32,
    cwin: u32,
}

/// Replaces every register that holds `from` with `to`.
fn replace_held(regs: &mut [V], from: V, to: V) {
    for r in regs {
        if *r == from {
            *r = to;
        }
    }
}

impl B<'_, '_> {
    /// Writes the new length of an array that an inline push grew at `len`.
    fn push_grew(&mut self, e: u32, len: u32, out: u32, done: u32) {
        self.get(e);
        self.get(len);
        self.i32c(1);
        self.e(&[0x6A]);
        self.tee(out);
        self.store32(self.cx.el.len);
        self.i32c(1);
        self.set(done);
    }
    /// Materializes a virtual literal before the shared scratch buffer holds other values.
    fn real_arg(&mut self, v: V) -> V {
        if matches!(
            self.vals[v as usize].def,
            Def::VirtualArray(..)
                | Def::VirtualSplit { .. }
                | Def::VirtualObj { .. }
                | Def::VirtualRegExp { .. }
                | Def::VirtualClosure { .. }
                | Def::VirtualBoundFn { .. }
                | Def::Keys(_)
                | Def::ForIn { .. }
        ) {
            self.make_real(v)
        } else {
            v
        }
    }
    /// Stores `a0` in a packed-float array at `len`, or leaves `done` 0 when it is no number.
    fn push_f64(&mut self, e: u32, ptr: u32, len: u32, out: u32, done: u32, a0: V) {
        let t = self.ty(a0);
        if t == T_INT {
            self.get(ptr);
            self.get(len);
            self.e(&[0x41, 3, 0x74, 0x6A]);
            self.push(a0, Rep::Int);
            self.e(&[0xB7]);
            self.mem(0x39, 3, 0);
            self.push_grew(e, len, out, done);
        } else if t & !T_NUM == 0 {
            self.get(ptr);
            self.get(len);
            self.e(&[0x41, 3, 0x74, 0x6A]);
            self.push(a0, Rep::F64);
            self.mem(0x39, 3, 0);
            self.push_grew(e, len, out, done);
        } else {
            self.tag_is(a0, 0xFFFF);
            self.if_(VOID);
            self.get(ptr);
            self.get(len);
            self.e(&[0x41, 3, 0x74, 0x6A]);
            self.tagged(a0);
            self.e(&[0xA7, 0xB7]);
            self.mem(0x39, 3, 0);
            self.push_grew(e, len, out, done);
            self.else_();
            self.tagged(a0);
            self.i64c(TAG_SPECIAL);
            self.e(&[0x54]);
            self.if_(VOID);
            self.get(ptr);
            self.get(len);
            self.e(&[0x41, 3, 0x74, 0x6A]);
            self.tagged(a0);
            self.e(&[0xBF]);
            self.mem(0x39, 3, 0);
            self.push_grew(e, len, out, done);
            self.end();
            self.end();
        }
    }
    /// Lowers `Object.isExtensible` (0), `isFrozen` (1) or `isSealed` (2) of `x` inline.
    fn obj_state(&mut self, x: V, mode: u8) -> V {
        if self.ty(x) & (T_OBJ | T_EMPTY) == 0 {
            let bits = if mode == 0 { Value::FALSE } else { Value::TRUE };
            return self.konst(bits.to_bits());
        }
        let (res, a, kind) = (self.local(I32), self.local(I32), self.local(I32));
        self.tag_is(x, 0xFFFD);
        self.if_(VOID);
        self.abs32(self.cx.abs.cells_ptr);
        self.tagged(x);
        self.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
        self.set(a);
        self.get(a);
        self.load8(26);
        self.set(kind);
        self.get(a);
        self.load32(0);
        self.i32c(ShapeId::PROXY.0 as i32);
        self.e(&[0x46]);
        self.get(kind);
        self.i32c(ObjectKind::Proxy.as_u8() as i32);
        self.e(&[0x46, 0x72]);
        self.get(kind);
        self.i32c(ObjectKind::Host.as_u8() as i32);
        self.e(&[0x46, 0x72]);
        self.get(a);
        self.load32(24);
        self.i32c(i32::from(wind::heap::FLAG_EXOTIC));
        self.e(&[0x71, 0x72]);
        self.if_(I32);
        self.i32c(-1);
        self.else_();
        self.state_from_flags(a, mode);
        self.end();
        self.set(res);
        self.else_();
        self.i32c(i32::from(mode != 0));
        self.set(res);
        self.end();
        self.get(res);
        self.i32c(0);
        self.e(&[0x48]);
        self.guard("builtin needs the interpreter");
        self.get(res);
        self.take(Rep::Bool, T_BOOL)
    }
    /// Pushes 0 or 1 from a plain object's header flags, or -1 for the interpreter.
    fn state_from_flags(&mut self, a: u32, mode: u8) {
        let fl = self.local(I32);
        self.get(a);
        self.load32(24);
        self.i32c(0xFFFF);
        self.e(&[0x71]);
        self.set(fl);
        let ext = i32::from(wind::heap::FLAG_EXTENSIBLE);
        if mode == 0 {
            self.get(fl);
            self.i32c(ext);
            self.e(&[0x71, 0x45, 0x45]);
            return;
        }
        let done = match mode {
            1 => wind::heap::FLAG_FROZEN,
            _ => wind::heap::FLAG_FROZEN | wind::heap::FLAG_SEALED,
        };
        self.get(fl);
        self.i32c(i32::from(done));
        self.e(&[0x71]);
        self.if_(I32);
        self.i32c(1);
        self.else_();
        self.get(fl);
        self.i32c(ext);
        self.e(&[0x71]);
        self.if_(I32);
        self.i32c(0);
        self.else_();
        self.i32c(-1);
        self.end();
        self.end();
    }
    /// The shortcut for a constant exponent of `x ** exp` or `Math.pow(x, exp)`.
    fn const_pow_exp(&self, v: V) -> Option<PowExp> {
        let bits = self.cbits(v)?;
        let f = Value::from_bits(bits).as_f64()?;
        if f == 0.0 {
            Some(PowExp::Zero)
        } else if f == 1.0 {
            Some(PowExp::One)
        } else if f == 2.0 {
            Some(PowExp::Two)
        } else if f == 3.0 {
            Some(PowExp::Three)
        } else if f == 4.0 {
            Some(PowExp::Four)
        } else if f == -1.0 {
            Some(PowExp::Inv)
        } else if f == 0.5 {
            Some(PowExp::Half)
        } else {
            None
        }
    }
    /// Lowers `base ** exp` or `Math.pow(base, exp)` when both sides are numeric. Constant
    /// exponents with a shortcut stay inline; other exponents call `h_math_pow`. False when the
    /// caller must use the engine.
    pub(super) fn emit_pow(&mut self, dst: usize, base: V, exp: V, site: &Site) -> bool {
        let (sl, sr) = (
            if site.a == 0 { self.ty(base) } else { site.a },
            if site.b == 0 { self.ty(exp) } else { site.b },
        );
        // `Math.pow` passes no site types; `number` guards mixed static types there.
        let numbers = if site.a == 0 && site.b == 0 {
            sl & T_NUM != 0 && sr & T_NUM != 0
        } else {
            sl != 0 && sr != 0 && (sl | sr) & !T_NUM == 0
        };
        if !numbers {
            return false;
        }
        let x = self.number(base);
        if self.dead {
            return true;
        }
        if let Some(e) = self.const_pow_exp(exp) {
            let v = match e {
                PowExp::Zero => self.konst(Value::from_i32(1).to_bits()),
                PowExp::One => x,
                PowExp::Two => {
                    self.push(x, Rep::F64);
                    self.push(x, Rep::F64);
                    self.e(&[0xA2]);
                    self.take(Rep::F64, T_NUM)
                }
                PowExp::Three => {
                    let at = self.local(F64);
                    self.push(x, Rep::F64);
                    self.tee(at);
                    self.get(at);
                    self.e(&[0xA2]);
                    self.get(at);
                    self.e(&[0xA2]);
                    self.take(Rep::F64, T_NUM)
                }
                PowExp::Four => {
                    let sq = self.local(F64);
                    self.push(x, Rep::F64);
                    self.push(x, Rep::F64);
                    self.e(&[0xA2]);
                    self.tee(sq);
                    self.get(sq);
                    self.e(&[0xA2]);
                    self.take(Rep::F64, T_NUM)
                }
                PowExp::Inv => {
                    self.e(&[0x44]);
                    self.e(&1.0f64.to_le_bytes());
                    self.push(x, Rep::F64);
                    self.e(&[0xA3]);
                    self.take(Rep::F64, T_NUM)
                }
                PowExp::Half => {
                    // `x ** 0.5` is `sqrt(x)`, except at -0 (+0) and -Infinity (+Infinity).
                    let at = self.local(F64);
                    self.push(x, Rep::F64);
                    self.tee(at);
                    self.e(&[0x44]);
                    self.e(&0.0f64.to_le_bytes());
                    self.e(&[0x63]);
                    self.if_(F64);
                    self.get(at);
                    self.e(&[0x44]);
                    self.e(&f64::NEG_INFINITY.to_le_bytes());
                    self.e(&[0x61]);
                    self.if_(F64);
                    self.e(&[0x44]);
                    self.e(&f64::INFINITY.to_le_bytes());
                    self.else_();
                    self.e(&[0x44]);
                    self.e(&f64::NAN.to_le_bytes());
                    self.end();
                    self.else_();
                    self.get(at);
                    self.e(&[0x44]);
                    self.e(&0.0f64.to_le_bytes());
                    self.e(&[0xA0]);
                    self.e(&[0x9F]);
                    self.end();
                    self.take(Rep::F64, T_NUM)
                }
            };
            self.set_reg(dst, v);
            return true;
        }
        let y = self.number(exp);
        if self.dead {
            return true;
        }
        self.push(x, Rep::F64);
        self.push(y, Rep::F64);
        self.call("h_math_pow");
        let v = self.take(Rep::F64, T_NUM);
        self.set_reg(dst, v);
        true
    }
    /// Whether `intrinsic` can handle this call, so checking the callee is worth it.
    pub(super) fn will_intrinsic(&self, k: Intrinsic, this: V, args: &[V]) -> bool {
        let a0 = args.first().copied().unwrap_or(self.undef);
        match k {
            Intrinsic::ObjToString => true,
            Intrinsic::ObjValueOf => self.ty(this) & T_OBJ != 0,
            Intrinsic::ObjState(_) => true,
            Intrinsic::ObjectAssign => {
                (args.len() == 2 || args.len() == 3) && self.ty(a0) & T_OBJ != 0
            }
            Intrinsic::ObjectDefineProperty => {
                args.len() == 3 && self.ty(a0) & T_OBJ != 0 && self.ty(args[2]) & T_OBJ != 0
            }
            Intrinsic::ObjCollect(0) => args.len() == 1 && self.ty(a0) == T_OBJ,
            Intrinsic::OwnSymbols | Intrinsic::ObjCollect(_) => {
                args.len() == 1 && self.ty(args[0]) & T_OBJ != 0
            }
            Intrinsic::NumToString => {
                self.ty(this) & !T_NUM == 0
                    && self.ty(this) != 0
                    && (args.is_empty()
                        || (args.len() == 1 && self.ty(args[0]) & !(T_INT | T_UNDEF) == 0))
            }
            Intrinsic::ArrayJoin => {
                self.ty(this) & T_OBJ != 0
                    && (args.is_empty()
                        || (args.len() == 1 && self.ty(a0) & !(T_STR | T_UNDEF) == 0))
            }
            Intrinsic::MathPow => {
                args.len() == 2 && self.ty(a0) & T_NUM != 0 && self.ty(args[1]) & T_NUM != 0
            }
            Intrinsic::MathUnary(_) => args.len() == 1 && self.ty(a0) & T_NUM != 0,
            Intrinsic::MathAtan2 => {
                args.len() == 2 && self.ty(a0) & T_NUM != 0 && self.ty(args[1]) & T_NUM != 0
            }
            Intrinsic::Math(op) => {
                !matches!(op, MathOp::Min | MathOp::Max)
                    || ((2..=6).contains(&args.len())
                        && args.iter().all(|&a| self.ty(a) & T_NUM != 0))
            }
            Intrinsic::ParseFloat => {
                args.len() == 1
                    && self.ty(a0) != 0
                    && (self.ty(a0) & !T_NUM == 0 || self.ty(a0) & T_STR != 0)
            }
            Intrinsic::ParseInt => {
                if args.is_empty() || args.len() > 2 {
                    return false;
                }
                if args.len() == 2 {
                    let rt = self.ty(args[1]);
                    if rt != T_INT && rt != T_UNDEF {
                        return false;
                    }
                }
                let t = self.ty(a0);
                (t == T_INT
                    && (args.len() == 1
                        || self.ty(args[1]) == T_UNDEF
                        || matches!(self.cint(args[1]), Some(0 | 10))))
                    || t & T_STR != 0
            }
            Intrinsic::JsonParse => args.len() == 1,
            Intrinsic::StrReplace => {
                args.len() == 2
                    && self.ty(this) & T_STR != 0
                    && (self.ty(a0) == T_STR || self.ty(a0) & T_OBJ != 0)
                    && ((self.ty(args[1]) & T_STR != 0 && self.ty(args[1]) & T_OBJ == 0)
                        || (self.ty(args[1]) & T_OBJ != 0 && self.ty(a0) & T_OBJ != 0))
            }
            Intrinsic::StrSplit => {
                args.len() == 1 && self.ty(this) & T_STR != 0 && self.ty(a0) & (T_STR | T_OBJ) != 0
            }
            Intrinsic::StrMatch | Intrinsic::StrSearch => {
                args.len() == 1 && self.ty(this) & T_STR != 0 && self.ty(a0) & T_OBJ != 0
            }
            Intrinsic::RegExpTest | Intrinsic::RegExpExec => {
                args.len() == 1 && self.ty(this) & T_OBJ != 0 && self.ty(a0) & T_STR != 0
            }
            Intrinsic::ArrayIter(_) | Intrinsic::ArrayIterNext => {
                args.is_empty() && self.ty(this) & T_OBJ != 0
            }
            Intrinsic::ArraySlice => {
                args.len() <= 2
                    && self.ty(this) & T_OBJ != 0
                    && args.iter().all(|&a| self.ty(a) & !(T_INT | T_UNDEF) == 0)
            }
            Intrinsic::ArraySplice => {
                (args.len() == 2 || args.len() == 3)
                    && self.ty(this) & T_OBJ != 0
                    && self.ty(args[0]) & T_INT != 0
                    && self.ty(args[1]) & T_INT != 0
            }
            Intrinsic::ArrayShift => args.is_empty() && self.ty(this) & T_OBJ != 0,
            Intrinsic::ArrayUnshift => args.len() == 1 && self.ty(this) & T_OBJ != 0,
            Intrinsic::ArrayReverse => self.ty(this) & T_OBJ != 0,
            Intrinsic::ArrayFill => args.len() <= 3 && self.ty(this) & T_OBJ != 0,
            Intrinsic::Push => (1..=8).contains(&args.len()) && self.ty(this) & T_OBJ != 0,
            Intrinsic::ArrayIndexOf(_) => {
                (1..=2).contains(&args.len())
                    && self.ty(this) & T_OBJ != 0
                    && (args.len() == 1 || self.ty(args[1]) & !(T_INT | T_UNDEF) == 0)
            }
            Intrinsic::UriOp(_) => args.len() == 1 && self.ty(args[0]) & T_STR != 0,
            Intrinsic::BoolCtor => true,
            Intrinsic::StringCtor | Intrinsic::NumberCtor => {
                args.is_empty() || self.ty(a0) & !(T_OBJ | T_BIG | T_SYM | T_EMPTY) != 0
            }
            Intrinsic::StrTrim(_) => args.is_empty() && self.ty(this) & T_STR != 0,
            Intrinsic::StrIdentity => args.is_empty() && self.ty(this) & T_STR != 0,
            Intrinsic::BoolIdentity => args.is_empty() && self.ty(this) & T_BOOL != 0,
            Intrinsic::BoolToString => self.ty(this) & T_BOOL != 0,
            Intrinsic::NumIdentity => args.is_empty() && self.ty(this) & T_NUM != 0,
            Intrinsic::DateGetTime => self.ty(this) & T_OBJ != 0,
            Intrinsic::DateGet(_) => self.ty(this) & T_OBJ != 0,
            Intrinsic::DateSetTime => self.ty(this) & T_OBJ != 0 && args.len() <= 1,
            Intrinsic::DateToIso => self.ty(this) & T_OBJ != 0,
            Intrinsic::MapSet | Intrinsic::WeakMapSet => {
                args.len() <= 2 && self.ty(this) & T_OBJ != 0
            }
            Intrinsic::MapDelete
            | Intrinsic::SetHas
            | Intrinsic::SetAdd
            | Intrinsic::SetDelete
            | Intrinsic::WeakMapGet
            | Intrinsic::WeakMapHas => args.len() <= 1 && self.ty(this) & T_OBJ != 0,
            Intrinsic::StrLastIndexOf => {
                (args.len() == 1 || (args.len() == 2 && self.ty(args[1]) & !(T_INT | T_UNDEF) == 0))
                    && self.ty(this) & T_STR != 0
                    && self.ty(a0) & T_STR != 0
            }
            Intrinsic::CollIterNext(_) => args.is_empty() && self.ty(this) & T_OBJ != 0,
            Intrinsic::CollForEach(_) => {
                (args.len() == 1 || args.len() == 2) && self.ty(this) & T_OBJ != 0
            }
            Intrinsic::DataViewGet(_) => {
                self.cx.opt.alloc
                    && self.ty(this) & T_OBJ != 0
                    && (1..=2).contains(&args.len())
                    && self.ty(args[0]) & !(T_INT | T_UNDEF) == 0
                    && (args.len() == 1
                        || self.ty(args[1]) & !(T_BOOL | T_INT | T_UNDEF | T_NULL) == 0)
            }
            Intrinsic::DataViewSet(_) => {
                self.cx.opt.alloc
                    && self.ty(this) & T_OBJ != 0
                    && (2..=3).contains(&args.len())
                    && self.ty(args[0]) & !(T_INT | T_UNDEF) == 0
                    && self.ty(args[1]) & !T_NUM == 0
                    && self.ty(args[1]) != 0
                    && (args.len() == 2
                        || self.ty(args[2]) & !(T_BOOL | T_INT | T_UNDEF | T_NULL) == 0)
            }
            Intrinsic::Bind => self.cx.opt.alloc && self.ty(this) & T_OBJ != 0 && args.len() <= 5,
            Intrinsic::Apply => false,
            _ => true,
        }
    }
    /// Common builtins without a call through the engine. False when the arguments need the general
    /// path.
    pub(super) fn intrinsic(&mut self, i: &Ins, k: Intrinsic, this: V, args: &[V]) -> bool {
        let a0 = args.first().copied().unwrap_or(self.undef);
        let a1 = args.get(1).copied().unwrap_or(self.undef);
        match k {
            Intrinsic::ObjectIs => {
                let (tl, tr) = (self.ty(a0), self.ty(a1));
                let odd = |t: u16| t & (T_NUM | T_STR | T_BIG) != 0;
                if tl & tr == 0 && !(tl & T_NUM != 0 && tr & T_NUM != 0) {
                    let v = self.konst(Value::FALSE.to_bits());
                    self.set_reg(i.a, v);
                    return true;
                }
                if !odd(tl) || !odd(tr) || (tl == T_INT && tr == T_INT) {
                    self.tagged(a0);
                    self.tagged(a1);
                    self.e(&[0x51]);
                } else {
                    let (a, b) = (self.local(I64), self.local(I64));
                    self.tagged(a0);
                    self.tee(a);
                    self.tagged(a1);
                    self.tee(b);
                    self.e(&[0x51]);
                    self.if_(I32);
                    self.i32c(1);
                    self.else_();
                    // Two different objects need no closer look.
                    self.get(a);
                    self.get(b);
                    self.e(&[0x83, 0x42, 48, 0x88, 0xA7]);
                    self.i32c(0xFFFD);
                    self.e(&[0x46]);
                    self.if_(I32);
                    self.i32c(0);
                    self.else_();
                    self.get(a);
                    self.get(b);
                    self.call("h_same_value");
                    self.end();
                    self.end();
                }
                let v = self.take(Rep::Bool, T_BOOL);
                self.set_reg(i.a, v);
            }
            Intrinsic::ObjectAssign => {
                let three = args.len() == 3;
                if !(args.len() == 2 || three) || self.ty(a0) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(a0);
                self.tagged(a1);
                if three {
                    self.tagged(args[2]);
                    self.call("h_object_assign3");
                } else {
                    self.call("h_object_assign");
                }
                let v = self.take(Rep::Tagged, T_OBJ);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.effect();
                let s = &mut self.st;
                s.maps.clear();
                s.loads.retain(|k, _| k.0 == CELL);
                s.moved();
                self.set_reg(i.a, v);
            }
            Intrinsic::ObjectDefineProperty => {
                if args.len() != 3 || self.ty(a0) & T_OBJ == 0 || self.ty(args[2]) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(a0);
                self.tagged(a1);
                self.tagged(args[2]);
                self.call("h_define_property");
                let v = self.take(Rep::Tagged, T_OBJ);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.effect();
                let s = &mut self.st;
                s.maps.clear();
                s.loads.retain(|k, _| k.0 == CELL);
                s.moved();
                self.set_reg(i.a, v);
            }
            Intrinsic::ObjectKeys | Intrinsic::MapGet => {
                if k == Intrinsic::ObjectKeys {
                    if self.ty(a0) & T_OBJ == 0 {
                        return false;
                    }
                    if self.cx.opt.facts {
                        self.tagged(a0);
                        self.call("h_keys_of");
                        let rec = self.local(I32);
                        self.tee(rec);
                        self.e(&[0x45]);
                        self.guard("builtin needs the interpreter");
                        let v = self.lazy(T_OBJ, Def::Keys(rec));
                        self.st.maps.insert(
                            v,
                            vec![(5, EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16)],
                        );
                        self.set_reg(i.a, v);
                        return true;
                    }
                    self.tagged(a0);
                    self.call("h_keys");
                } else {
                    self.tagged(this);
                    self.tagged(a0);
                    self.call("h_map_get");
                }
                let v = self.take(
                    Rep::Tagged,
                    if k == Intrinsic::ObjectKeys {
                        T_OBJ
                    } else {
                        T_ANY
                    },
                );
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                if k == Intrinsic::ObjectKeys {
                    self.st.moved();
                }
                self.set_reg(i.a, v);
            }
            Intrinsic::ObjToString => {
                self.tagged(this);
                self.call("h_obj_to_string");
                let v = self.take(Rep::Tagged, T_STR);
                let t = self.ty(this);
                // `h_obj_to_string` has an answer for every undefined or null.
                if t == 0 || t & !(T_UNDEF | T_NULL) != 0 {
                    self.tagged(v);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("builtin needs the interpreter");
                }
                self.set_reg(i.a, v);
            }
            Intrinsic::ObjValueOf => {
                if self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.object(this);
                self.set_reg(i.a, this);
            }
            Intrinsic::ObjState(mode) => {
                let v = self.obj_state(a0, mode);
                self.set_reg(i.a, v);
            }
            Intrinsic::OwnSymbols => {
                if args.len() != 1 || self.ty(a0) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(a0);
                self.call("h_own_symbols");
                let v = self.take(Rep::Tagged, T_OBJ);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.st.moved();
                if self.cx.opt.facts {
                    self.st.maps.insert(
                        v,
                        vec![(5, EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16)],
                    );
                }
                self.set_reg(i.a, v);
            }
            Intrinsic::ObjCollect(0) => {
                // `Object(x)` returns an object `x` itself; other values fall back.
                if args.len() != 1 || self.ty(a0) != T_OBJ {
                    return false;
                }
                self.set_reg(i.a, a0);
            }
            Intrinsic::ObjCollect(mode) => {
                if args.len() != 1 || self.ty(a0) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(a0);
                self.i32c(i32::from(mode));
                self.call("h_obj_collect");
                let v = self.take(Rep::Tagged, T_OBJ);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.st.moved();
                if self.cx.opt.facts {
                    self.st.maps.insert(
                        v,
                        vec![(5, EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16)],
                    );
                }
                self.set_reg(i.a, v);
            }
            Intrinsic::NumToString => {
                let t = self.ty(this);
                if t & !T_NUM != 0
                    || t == 0
                    || !(args.is_empty()
                        || (args.len() == 1 && self.ty(a0) & !(T_INT | T_UNDEF) == 0))
                {
                    return false;
                }
                let radix = if args.len() == 1 && self.ty(a0) != T_UNDEF {
                    let r = self.int(a0);
                    if self.dead {
                        return true;
                    }
                    Some(r)
                } else {
                    None
                };
                self.tagged(this);
                match radix {
                    Some(r) => self.push(r, Rep::Int),
                    None => self.i32c(10),
                }
                self.call("h_num_to_string");
                let v = self.take(Rep::Tagged, T_STR);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.set_reg(i.a, v);
            }
            Intrinsic::NewArray => {
                if args.len() > 1 {
                    return false;
                }
                let length = match args.first() {
                    Some(&n) => self.int(n),
                    None => self.konst(Value::from_i32(0).to_bits()),
                };
                if self.dead {
                    return true;
                }
                if self.cint(length) == Some(0) {
                    let v = if self.cx.opt.alloc && self.cx.opt.facts {
                        let v = self.lazy(T_OBJ, Def::VirtualArray(Box::new([]), 0));
                        let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                        self.st.maps.insert(v, vec![(5, meta)]);
                        v
                    } else {
                        self.alloc_empty_array()
                    };
                    self.set_reg(i.a, v);
                    return true;
                }
                let out = self.local(I64);
                let before = self.st.clone();
                self.push(length, Rep::Int);
                self.e(&[0x45]);
                self.if_(VOID);
                let empty = self.alloc_empty_array();
                self.tagged(empty);
                self.set(out);
                self.st = before;
                self.else_();
                self.push(length, Rep::Int);
                self.call("h_new_array");
                self.tee(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.end();
                self.get(out);
                let v = self.take(Rep::Tagged, T_OBJ);
                self.st.moved();
                if self.cx.opt.facts {
                    let array = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                    self.st.maps.insert(v, vec![(5, array)]);
                }
                self.set_reg(i.a, v);
            }
            Intrinsic::Concat => {
                if args.len() != 1 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.call("h_concat_arrays");
                let v = self.take(Rep::Tagged, T_OBJ);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.st.moved();
                self.set_reg(i.a, v);
            }
            Intrinsic::ArrayJoin => {
                if self.ty(this) & T_OBJ == 0
                    || !(args.is_empty()
                        || (args.len() == 1 && self.ty(a0) & !(T_STR | T_UNDEF) == 0))
                {
                    return false;
                }
                let sep = if args.is_empty() { self.undef } else { a0 };
                let (el, abs) = (self.cx.el, self.cx.abs);
                let (is_empty, a, eid, rec, tag) = (
                    self.local(I32),
                    self.local(I32),
                    self.local(I32),
                    self.local(I32),
                    self.local(I32),
                );
                // An empty dense Array joins to "", with no helper call.
                self.i32c(0);
                self.set(is_empty);
                self.tag_is(this, 0xFFFD);
                self.if_(VOID);
                self.abs32(abs.cells_ptr);
                self.tagged(this);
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
                self.if_(VOID);
                self.get(a);
                self.load32(8);
                self.tee(eid);
                self.e(&[0x45]);
                self.if_(VOID);
                self.i32c(1);
                self.set(is_empty);
                self.else_();
                self.abs32(abs.elements_slots);
                self.get(eid);
                self.i32c(abs.elements_stride as i32);
                self.e(&[0x6C, 0x6A]);
                self.tee(rec);
                self.load8(el.tag);
                self.tee(tag);
                self.e(&[0x45]);
                self.if_(VOID);
                self.i32c(1);
                self.set(is_empty);
                self.else_();
                self.get(tag);
                self.i32c(i32::from(el.i32s));
                self.e(&[0x46]);
                self.get(tag);
                self.i32c(i32::from(el.f64s));
                self.e(&[0x46, 0x72]);
                self.get(tag);
                self.i32c(i32::from(el.values));
                self.e(&[0x46, 0x72]);
                self.if_(VOID);
                self.get(rec);
                self.load32(el.len);
                self.e(&[0x45]);
                self.if_(VOID);
                self.i32c(1);
                self.set(is_empty);
                self.end();
                self.end();
                self.end();
                self.end();
                self.end();
                self.end();
                self.get(is_empty);
                self.if_(I64);
                self.i64c(Value::from_string(StringId::EMPTY).to_bits());
                self.else_();
                self.tagged(this);
                self.tagged(sep);
                self.call("h_array_join");
                self.end();
                let v = self.take(Rep::Tagged, T_STR);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.set_reg(i.a, v);
            }
            Intrinsic::ArrayIter(kind) => {
                if !args.is_empty() || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.i32c(i32::from(kind));
                self.call("h_array_iter");
                let v = self.take(Rep::Tagged, T_OBJ);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.st.moved();
                self.set_reg(i.a, v);
            }
            Intrinsic::ArrayIterNext => {
                if !args.is_empty() || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.call("h_array_iter_next");
                let v = self.take(Rep::Tagged, T_OBJ);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("built-in with effects needs the interpreter");
                self.effect();
                self.wrote(&[0]);
                self.st.moved();
                self.set_reg(i.a, v);
            }
            Intrinsic::CollIterNext(is_map) => {
                if !args.is_empty() || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.i32c(i32::from(is_map));
                self.call("h_coll_iter_next");
                let v = self.take(Rep::Tagged, T_OBJ);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("built-in with effects needs the interpreter");
                self.effect();
                self.wrote(&[0]);
                self.st.moved();
                self.set_reg(i.a, v);
            }
            Intrinsic::CollForEach(is_map) => {
                if !(args.len() == 1 || args.len() == 2)
                    || i.op != Opcode::CallMethodIc
                    || i.b != args.len()
                    || self.ty(this) & T_OBJ == 0
                    || self.reg(i.a + 1) != this
                {
                    return false;
                }
                self.other_code_in_loop();
                let win = self.win();
                for r in i.a + 1..=i.a + 1 + i.b {
                    let v = self.reg(r);
                    self.spill(win + r as u32, v);
                }
                self.flush(i);
                self.push_frames(i.next);
                let this = self.reg(i.a + 1);
                let cb = self.reg(i.a + 2);
                let this_arg = if args.len() >= 2 {
                    self.reg(i.a + 3)
                } else {
                    self.undef
                };
                self.tagged(this);
                self.tagged(cb);
                self.tagged(this_arg);
                self.i32c(i32::from(is_map));
                self.call("h_coll_for_each");
                let above = win + i.a as u32;
                self.after_call_discard(above);
                self.st.homes.remove(&above);
                self.set_reg(i.a, self.undef);
            }
            Intrinsic::ArrayIndexOf(is_includes) => {
                if args.is_empty()
                    || args.len() > 2
                    || self.ty(this) & T_OBJ == 0
                    || (args.len() == 2 && self.ty(a1) & !(T_INT | T_UNDEF) != 0)
                {
                    return false;
                }
                if args.len() == 1
                    && self.nest == 0
                    && self.cx.opt.alloc
                    && self.array_index_of_fast(i, is_includes, this, a0)
                {
                    return true;
                }
                let from = if args.len() == 2 && self.ty(a1) != T_UNDEF {
                    let f = self.int(a1);
                    if self.dead {
                        return true;
                    }
                    Some(f)
                } else {
                    None
                };
                self.tagged(this);
                self.tagged(a0);
                match from {
                    Some(f) => self.push(f, Rep::Int),
                    None => self.i32c(0),
                }
                self.i32c(i32::from(is_includes));
                self.op1(0x10, self.cx.call_any + 12);
                let n = self.local(I32);
                self.tee(n);
                self.i32c(-2);
                self.e(&[0x46]);
                self.guard("builtin needs the interpreter");
                if is_includes {
                    self.get(n);
                    self.i32c(0);
                    self.e(&[0x4E]);
                    let v = self.take(Rep::Bool, T_BOOL);
                    self.set_reg(i.a, v);
                } else {
                    self.get(n);
                    let v = self.take(Rep::Int, T_INT);
                    self.set_reg(i.a, v);
                }
            }
            Intrinsic::ArraySlice => {
                if args.len() > 2
                    || self.ty(this) & T_OBJ == 0
                    || !args.iter().all(|&a| self.ty(a) & !(T_INT | T_UNDEF) == 0)
                {
                    return false;
                }
                let start = if args.is_empty() || self.ty(a0) == T_UNDEF {
                    None
                } else {
                    let s = self.int(a0);
                    if self.dead {
                        return true;
                    }
                    Some(s)
                };
                let (end, argc) = if args.len() < 2 || self.ty(a1) == T_UNDEF {
                    let argc = match args.len() {
                        0 => 0,
                        1 if self.ty(a0) == T_UNDEF => 0,
                        1 => 1,
                        _ => 1,
                    };
                    (None, argc)
                } else {
                    let e = self.int(a1);
                    if self.dead {
                        return true;
                    }
                    (Some(e), 2)
                };
                self.tagged(this);
                match start {
                    Some(s) => self.push(s, Rep::Int),
                    None => self.i32c(0),
                }
                match end {
                    Some(e) => self.push(e, Rep::Int),
                    None => self.i32c(0),
                }
                self.i32c(argc);
                self.call("h_array_slice");
                let v = self.take(Rep::Tagged, T_OBJ);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.st.moved();
                if self.cx.opt.facts {
                    self.st.maps.insert(
                        v,
                        vec![(5, EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16)],
                    );
                }
                self.set_reg(i.a, v);
            }
            Intrinsic::ArraySplice => {
                if !(args.len() == 2 || args.len() == 3)
                    || self.ty(this) & T_OBJ == 0
                    || self.ty(a0) & T_INT == 0
                    || self.ty(a1) & T_INT == 0
                {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.tagged(a1);
                if args.len() == 3 {
                    self.tagged(args[2]);
                    self.call("h_array_splice3");
                } else {
                    self.call("h_array_splice2");
                }
                let v = self.take(Rep::Tagged, T_OBJ);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                let why = "array needs the interpreter";
                self.guard(why);
                self.effect();
                self.st.arrays.clear();
                self.st.moved();
                if self.cx.opt.facts {
                    let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                    self.st.maps.insert(v, vec![(ShapeId::DENSE_ARRAY.0, meta)]);
                }
                self.set_reg(i.a, v);
            }
            Intrinsic::ArrayShift => {
                if !self.cx.opt.alloc || !args.is_empty() || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.call("h_array_shift");
                let out = self.local(I64);
                self.set(out);
                self.get(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("built-in with effects needs the interpreter");
                self.effect();
                self.st.arrays.clear();
                self.st.typed.clear();
                self.get(out);
                let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
                self.set_reg(i.a, v);
            }
            Intrinsic::ArrayUnshift => {
                if !self.cx.opt.alloc || args.len() != 1 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.call("h_array_unshift1");
                let out = self.local(I64);
                self.set(out);
                self.get(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("built-in with effects needs the interpreter");
                self.effect();
                self.st.arrays.clear();
                self.st.typed.clear();
                self.get(out);
                let v = self.take(Rep::Tagged, T_INT);
                self.set_reg(i.a, v);
            }
            Intrinsic::ArrayReverse => {
                if !self.cx.opt.alloc || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.call("h_array_reverse");
                let out = self.local(I64);
                self.tee(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("array needs the interpreter");
                self.effect();
                self.st.arrays.clear();
                self.st.typed.clear();
                self.set_reg(i.a, this);
            }
            Intrinsic::ArrayFill => {
                if !self.cx.opt.alloc || args.len() > 3 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                let a2 = args.get(2).copied().unwrap_or(self.undef);
                self.tagged(this);
                self.tagged(a0);
                self.tagged(a1);
                self.tagged(a2);
                self.i32c(args.len() as i32);
                self.call("h_array_fill");
                let out = self.local(I64);
                self.tee(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("array needs the interpreter");
                self.effect();
                self.st.arrays.clear();
                self.st.typed.clear();
                self.set_reg(i.a, this);
            }
            Intrinsic::Each(kind) => {
                // Only when the window already holds the receiver and arguments, as for
                // `list.map(f)`.
                let window = i.op == Opcode::CallMethodIc && self.reg(i.a + 1) == this;
                let Some((&native, _)) = self
                    .cx
                    .intrinsics
                    .iter()
                    .find(|(_, k)| **k == Intrinsic::Each(kind))
                    .filter(|_| window)
                else {
                    return false;
                };
                if !self.each_fast(i, kind, native, this, args) {
                    let win = self.win();
                    for r in i.a + 1..=i.a + 1 + i.b {
                        let v = self.reg(r);
                        self.spill(win + r as u32, v);
                    }
                    self.flush(i);
                    self.push_frames(i.next);
                    self.get(L_BASE);
                    self.i32c((win + i.a as u32) as i32);
                    self.e(&[0x6A]);
                    self.i32c(i.b as i32);
                    self.i32c(i32::from(kind));
                    self.i32c(native as i32);
                    self.call("h_each");
                    self.after_call(i.a);
                }
            }
            Intrinsic::HasOwn | Intrinsic::MapHas => {
                // A constant name on known shapes has its answer already.
                if let (Intrinsic::HasOwn, Def::Str(_, name), Some(maps)) = (
                    k,
                    self.vals[a0 as usize].def.clone(),
                    self.st.maps.get(&this).cloned(),
                ) && maps
                    .iter()
                    .all(|m| m.0 != 1 && !(2..5).contains(&m.0) && meta_kind(*m) == 1)
                    && !name.starts_with(|c: char| c.is_ascii_digit())
                {
                    let own: Vec<bool> = maps
                        .iter()
                        .map(|m| self.cx.slot(*m, &name).is_some())
                        .collect();
                    if own.iter().all(|o| *o == own[0]) {
                        let v =
                            self.konst(if own[0] { Value::TRUE } else { Value::FALSE }.to_bits());
                        self.set_reg(i.a, v);
                        return true;
                    }
                }
                if let (Intrinsic::HasOwn, Some(&(rec, _)), true) =
                    (k, self.st.names.get(&a0), self.ty(this) & T_OBJ != 0)
                {
                    self.object(this);
                    if self.dead {
                        return true;
                    }
                    let a = self.addr(this);
                    self.get(a);
                    self.load32(0);
                    self.get(rec);
                    self.load32(8);
                    self.e(&[0x46]);
                    self.if_(I32);
                    self.i32c(1);
                    self.else_();
                    self.tagged(this);
                    self.tagged(a0);
                    self.op1(0x10, self.cx.call_any + 1);
                    self.end();
                    self.maybe_bool(i.a, "builtin needs the interpreter");
                    return true;
                }
                // Primitives cannot own most string keys, and nullish throws.
                let key_text = match &self.vals[a0 as usize].def {
                    Def::Str(_, text) => Some(Some(text.clone())),
                    _ if self.ty(a0) == T_STR => Some(None),
                    _ => None,
                };
                if k == Intrinsic::HasOwn
                    && let Some(key_text) = key_text
                {
                    let t = self.ty(this);
                    let safe_str = match &key_text {
                        Some(text) => {
                            &**text != "length" && !text.starts_with(|c: char| c.is_ascii_digit())
                        }
                        None => false,
                    };
                    let allowed = T_OBJ
                        | T_NULL
                        | T_UNDEF
                        | T_BOOL
                        | T_INT
                        | T_F64
                        | T_SYM
                        | T_BIG
                        | (if safe_str { T_STR } else { 0 });
                    if t != 0 && t != T_OBJ && t & T_EMPTY == 0 && t & !allowed == 0 {
                        let out = self.local(I32);
                        self.i32c(0);
                        self.set(out);
                        self.is_object(this);
                        self.if_(VOID);
                        self.tagged(this);
                        self.tagged(a0);
                        self.op1(0x10, self.cx.call_any + 1);
                        self.set(out);
                        self.else_();
                        if t & (T_NULL | T_UNDEF) != 0 {
                            self.tagged(this);
                            self.i64c(Value::NULL.to_bits());
                            self.e(&[0x51]);
                            self.tagged(this);
                            self.i64c(Value::UNDEFINED.to_bits());
                            self.e(&[0x51, 0x72]);
                            self.if_(VOID);
                            self.i32c(-1);
                            self.set(out);
                            self.end();
                        }
                        self.end();
                        self.get(out);
                        self.i32c(0);
                        self.e(&[0x48]);
                        self.guard("builtin needs the interpreter");
                        self.get(out);
                        let v = self.take(Rep::Bool, T_BOOL);
                        self.set_reg(i.a, v);
                        return true;
                    }
                }
                self.tagged(this);
                self.tagged(a0);
                if k == Intrinsic::HasOwn {
                    self.op1(0x10, self.cx.call_any + 1);
                } else {
                    self.call("h_map_has");
                }
                self.maybe_bool(i.a, "builtin needs the interpreter");
            }
            Intrinsic::MapSet => {
                if args.len() > 2 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.tagged(a1);
                self.call("h_map_set");
                self.e(&[0x45]);
                self.guard("built-in with effects needs the interpreter");
                self.effect();
                self.set_reg(i.a, this);
            }
            Intrinsic::MapDelete => {
                if args.len() > 1 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.call("h_map_delete");
                self.maybe_bool(i.a, "built-in with effects needs the interpreter");
                self.effect();
            }
            Intrinsic::SetHas => {
                if args.len() > 1 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.call("h_set_has");
                self.maybe_bool(i.a, "builtin needs the interpreter");
            }
            Intrinsic::SetAdd => {
                if args.len() > 1 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.call("h_set_add");
                self.e(&[0x45]);
                self.guard("built-in with effects needs the interpreter");
                self.effect();
                self.set_reg(i.a, this);
            }
            Intrinsic::SetDelete => {
                if args.len() > 1 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.call("h_set_delete");
                self.maybe_bool(i.a, "built-in with effects needs the interpreter");
                self.effect();
            }
            Intrinsic::WeakMapGet => {
                if args.len() > 1 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.call("h_weakmap_get");
                let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.set_reg(i.a, v);
            }
            Intrinsic::WeakMapHas => {
                if args.len() > 1 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.call("h_weakmap_has");
                self.maybe_bool(i.a, "builtin needs the interpreter");
            }
            Intrinsic::WeakMapSet => {
                if args.len() > 2 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.tagged(a1);
                self.call("h_weakmap_set");
                self.e(&[0x45]);
                self.guard("built-in with effects needs the interpreter");
                self.effect();
                self.set_reg(i.a, this);
            }
            Intrinsic::IsArray => {
                if args.len() != 1 {
                    if args.is_empty() {
                        let v = self.konst(Value::FALSE.to_bits());
                        self.set_reg(i.a, v);
                        return true;
                    }
                    return false;
                }
                if self.ty(a0) & (T_OBJ | T_EMPTY) == 0 {
                    let v = self.konst(Value::FALSE.to_bits());
                    self.set_reg(i.a, v);
                    return true;
                }
                if let Some(maps) = self.st.maps.get(&a0).cloned()
                    && !maps.is_empty()
                    && maps
                        .iter()
                        .all(|m| meta_kind(*m) != 6 && meta_kind(*m) != 7 && m.0 != 4)
                {
                    let array = |m: &M| meta_kind(*m) == 2;
                    if maps.iter().all(|m| array(m) == array(&maps[0])) {
                        let v = self.konst(
                            if array(&maps[0]) {
                                Value::TRUE
                            } else {
                                Value::FALSE
                            }
                            .to_bits(),
                        );
                        self.set_reg(i.a, v);
                        return true;
                    }
                }
                // A proxy for an array counts too, and only the engine can tell.
                let known = self.ty(a0) == T_OBJ;
                if !known {
                    self.tagged(a0);
                    self.e(&[0x42, 47, 0x88, 0xA7]);
                    self.i32c(OBJECT_BITS);
                    self.e(&[0x47]);
                    self.if_(I32);
                    self.i32c(0);
                    self.else_();
                }
                let (cell, kind) = (self.local(I32), self.local(I32));
                self.abs32(self.cx.abs.cells_ptr);
                self.tagged(a0);
                self.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
                self.tee(cell);
                self.load32(0);
                self.i32c(ShapeId::PROXY.0 as i32);
                self.e(&[0x46]);
                self.get(cell);
                self.load8(26);
                self.tee(kind);
                self.i32c(6);
                self.e(&[0x46, 0x72]);
                self.get(kind);
                self.i32c(7);
                self.e(&[0x46, 0x72]);
                self.guard("built-in with effects needs the interpreter");
                self.get(kind);
                self.i32c(2);
                self.e(&[0x46]);
                if !known {
                    self.end();
                }
                let res = self.take(Rep::Bool, T_BOOL);
                self.set_reg(i.a, res);
            }
            Intrinsic::NumberIsFinite | Intrinsic::NumberIsNaN => {
                if args.is_empty() {
                    let v = self.konst(Value::FALSE.to_bits());
                    self.set_reg(i.a, v);
                    return true;
                }
                self.number_test(i, a0, k == Intrinsic::NumberIsFinite);
            }
            Intrinsic::IsFinite => {
                if args.len() != 1 {
                    return false;
                }
                let t = self.ty(a0);
                if t == T_INT {
                    let v = self.konst(Value::TRUE.to_bits());
                    self.set_reg(i.a, v);
                    return true;
                }
                if t & !T_NUM != 0 {
                    return false;
                }
                let x = self.number(a0);
                if self.dead {
                    return true;
                }
                self.finite_test(x, true);
                let v = self.take(Rep::Bool, T_BOOL);
                self.set_reg(i.a, v);
            }
            Intrinsic::ParseFloat => {
                if args.len() != 1 {
                    return false;
                }
                let t = self.ty(a0);
                if t == 0 {
                    return false;
                }
                if t & !T_NUM == 0 {
                    if t == T_INT {
                        self.set_reg(i.a, a0);
                        return true;
                    }
                    self.push(a0, Rep::F64);
                    self.e(&[0x44]);
                    self.e(&0.0f64.to_le_bytes());
                    self.e(&[0xA0]);
                    let v = self.take(Rep::F64, T_NUM);
                    self.set_reg(i.a, v);
                    return true;
                }
                if t & T_STR == 0 {
                    return false;
                }
                self.tagged(a0);
                self.call("h_parse_float");
                let v = self.take(Rep::Tagged, T_NUM);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.set_reg(i.a, v);
            }
            Intrinsic::ParseInt => {
                if args.is_empty() || args.len() > 2 {
                    return false;
                }
                let t = self.ty(a0);
                if t == 0 {
                    return false;
                }
                if args.len() == 2 {
                    let rt = self.ty(a1);
                    if rt != T_INT && rt != T_UNDEF {
                        return false;
                    }
                }
                if t == T_INT
                    && (args.len() == 1
                        || self.ty(a1) == T_UNDEF
                        || matches!(self.cint(a1), Some(0 | 10)))
                {
                    self.set_reg(i.a, a0);
                    return true;
                }
                if t & T_STR == 0 {
                    return false;
                }
                let radix = if args.len() == 2 && self.ty(a1) != T_UNDEF {
                    let r = self.int(a1);
                    if self.dead {
                        return true;
                    }
                    Some(r)
                } else {
                    None
                };
                self.tagged(a0);
                match radix {
                    Some(r) => self.push(r, Rep::Int),
                    None => self.i32c(0),
                }
                self.call("h_parse_int");
                let v = self.take(Rep::Tagged, T_NUM);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.set_reg(i.a, v);
            }
            Intrinsic::JsonParse => {
                let call = matches!(i.op, Opcode::Call | Opcode::CallMethodIc);
                if args.len() != 1 || i.b != args.len() || !call {
                    return false;
                }
                self.other_code_in_loop();
                let win = self.win();
                let first = if i.op == Opcode::Call { i.a } else { i.a + 1 };
                for r in first..=i.a + 1 + i.b {
                    let v = self.reg(r);
                    self.spill(win + r as u32, v);
                }
                self.flush(i);
                self.push_frames(i.next);
                let arg = self.reg(i.a + 2);
                self.tagged(arg);
                self.call("h_json_parse");
                self.after_call(i.a);
            }
            Intrinsic::Math(op) => {
                if matches!(op, MathOp::Max | MathOp::Min) && (3..=6).contains(&args.len()) {
                    self.math_many(i, op, args);
                    return true;
                }
                let two = matches!(op, MathOp::Max | MathOp::Min | MathOp::Imul);
                if args.len() != 1 + usize::from(two) {
                    return false;
                }
                if op == MathOp::IsNan {
                    let t = self.ty(a0);
                    if t == T_INT {
                        let v = self.konst(Value::FALSE.to_bits());
                        self.set_reg(i.a, v);
                        return true;
                    }
                    if t & !T_NUM != 0 {
                        return false;
                    }
                }
                self.math(i, op, a0, a1);
            }
            Intrinsic::MathPow => {
                if args.len() != 2 || !self.emit_pow(i.a, a0, a1, &Site::default()) {
                    return false;
                }
            }
            Intrinsic::MathUnary(op) => {
                if args.len() != 1 {
                    return false;
                }
                let x = self.number(a0);
                if self.dead {
                    return true;
                }
                self.i32c(i32::from(op));
                self.push(x, Rep::F64);
                self.call("h_math_unary");
                let out = self.take(Rep::F64, T_NUM);
                self.set_reg(i.a, out);
                return true;
            }
            Intrinsic::MathAtan2 => {
                if args.len() != 2 {
                    return false;
                }
                let y = self.number(a0);
                if self.dead {
                    return true;
                }
                let x = self.number(a1);
                if self.dead {
                    return true;
                }
                self.push(y, Rep::F64);
                self.push(x, Rep::F64);
                self.call("h_math_atan2");
                let out = self.take(Rep::F64, T_NUM);
                self.set_reg(i.a, out);
                return true;
            }
            Intrinsic::Pop => {
                if args.is_empty() && self.cx.opt.alloc && self.ty(this) & T_OBJ != 0 {
                    let (out, done, a, eid, e, tag, len, ptr) = (
                        self.local(I64),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                    );
                    self.i32c(0);
                    self.set(done);
                    self.is_object(this);
                    self.if_(VOID);
                    self.abs32(self.cx.abs.cells_ptr);
                    self.tagged(this);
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
                    self.i32c(
                        (EXTENSIBLE
                            | IS_PROTO
                            | 0b110
                            | u32::from(wind::heap::FLAG_SHARED_ELEMENTS))
                            as i32,
                    );
                    self.e(&[0x71]);
                    self.i32c(EXTENSIBLE as i32);
                    self.e(&[0x46, 0x71]);
                    self.if_(VOID);
                    self.get(a);
                    self.load32(8);
                    self.set(eid);
                    self.get(eid);
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.i64c(Value::UNDEFINED.to_bits());
                    self.set(out);
                    self.i32c(1);
                    self.set(done);
                    self.else_();
                    self.abs32(self.cx.abs.elements_slots);
                    self.get(eid);
                    self.i32c(self.cx.abs.elements_stride as i32);
                    self.e(&[0x6C, 0x6A]);
                    self.tee(e);
                    self.load8(self.cx.el.tag);
                    self.tee(tag);
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.i64c(Value::UNDEFINED.to_bits());
                    self.set(out);
                    self.i32c(1);
                    self.set(done);
                    self.else_();
                    self.get(tag);
                    self.i32c(self.cx.el.i32s as i32);
                    self.e(&[0x46]);
                    self.get(tag);
                    self.i32c(self.cx.el.f64s as i32);
                    self.e(&[0x46, 0x72]);
                    self.get(tag);
                    self.i32c(self.cx.el.values as i32);
                    self.e(&[0x46, 0x72]);
                    self.if_(VOID);
                    self.get(e);
                    self.load32(self.cx.el.len);
                    self.tee(len);
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.i64c(Value::UNDEFINED.to_bits());
                    self.set(out);
                    self.i32c(1);
                    self.set(done);
                    self.else_();
                    self.get(len);
                    self.i32c(1);
                    self.e(&[0x6B]);
                    self.set(len);
                    self.get(e);
                    self.load32(self.cx.el.ptr);
                    self.set(ptr);
                    self.get(tag);
                    self.i32c(self.cx.el.values as i32);
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(ptr);
                    self.get(len);
                    self.e(&[0x41, 3, 0x74, 0x6A]);
                    self.load64(0);
                    self.tee(out);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x52]);
                    self.if_(VOID);
                    self.get(e);
                    self.get(len);
                    self.store32(self.cx.el.len);
                    self.i32c(1);
                    self.set(done);
                    self.end();
                    self.else_();
                    self.get(tag);
                    self.i32c(self.cx.el.i32s as i32);
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(e);
                    self.get(len);
                    self.store32(self.cx.el.len);
                    self.get(ptr);
                    self.get(len);
                    self.e(&[0x41, 2, 0x74, 0x6A]);
                    self.load32(0);
                    self.e(&[0xAD]);
                    self.i64c(TAG_INT32);
                    self.e(&[0x84]);
                    self.set(out);
                    self.i32c(1);
                    self.set(done);
                    self.else_();
                    self.get(tag);
                    self.i32c(self.cx.el.f64s as i32);
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(e);
                    self.get(len);
                    self.store32(self.cx.el.len);
                    self.get(ptr);
                    self.get(len);
                    self.e(&[0x41, 3, 0x74, 0x6A]);
                    self.mem(0x2B, 3, 0);
                    let f = self.take(Rep::F64, T_NUM);
                    self.tagged(f);
                    self.set(out);
                    self.i32c(1);
                    self.set(done);
                    self.end();
                    self.end();
                    self.end();
                    self.end();
                    self.else_();
                    let el = self.cx.el;
                    self.get(tag);
                    self.i32c(el.inline_i32 as i32);
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(e);
                    self.load8(el.inline_i32_len);
                    self.tee(len);
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.i64c(Value::UNDEFINED.to_bits());
                    self.set(out);
                    self.i32c(1);
                    self.set(done);
                    self.else_();
                    self.get(len);
                    self.i32c(1);
                    self.e(&[0x6B]);
                    self.set(len);
                    self.get(e);
                    self.get(len);
                    self.mem(0x3A, 0, el.inline_i32_len);
                    self.get(e);
                    self.get(len);
                    self.e(&[0x41, 2, 0x74, 0x6A]);
                    self.load32(el.inline_i32_data);
                    self.e(&[0xAD]);
                    self.i64c(TAG_INT32);
                    self.e(&[0x84]);
                    self.set(out);
                    self.i32c(1);
                    self.set(done);
                    self.end();
                    self.else_();
                    self.get(tag);
                    self.i32c(el.inline_val as i32);
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(e);
                    self.load64(el.inline_val_data);
                    self.tee(out);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x52]);
                    self.if_(VOID);
                    self.get(e);
                    self.i32c(0);
                    self.mem(0x3A, 0, el.tag);
                    self.i32c(1);
                    self.set(done);
                    self.end();
                    self.end();
                    self.end();
                    self.end();
                    self.end();
                    self.end();
                    self.end();
                    self.end();
                    self.get(done);
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.tagged(this);
                    self.call("h_pop");
                    self.set(out);
                    self.end();
                    self.get(out);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("array needs the interpreter");
                    self.effect();
                    self.st.arrays.clear();
                    self.st.typed.clear();
                    self.get(out);
                    let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
                    self.set_reg(i.a, v);
                } else {
                    self.tagged(this);
                    self.call("h_pop");
                    let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
                    self.tagged(v);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("array needs the interpreter");
                    self.effect();
                    self.st.arrays.clear();
                    self.set_reg(i.a, v);
                }
            }
            Intrinsic::CharAt | Intrinsic::CharCodeAt => {
                if args.len() != 1 || !self.is_string(this) {
                    return self.dead;
                }
                let at = self.int(a0);
                if self.dead {
                    return true;
                }
                if k == Intrinsic::CharAt {
                    let out = self.local(I64);
                    self.i64c(TAG_STRING);
                    self.set(out);
                    self.char_at_flat(this, at, out, "h_char");
                    self.get(out);
                    let v = self.take(Rep::Tagged, T_STR);
                    self.set_reg(i.a, v);
                    return true;
                }
                // Flat strings read their code unit here; slice and rope go to the engine.
                let out = self.local(I64);
                self.i64c(Value::from_number(f64::NAN).to_bits());
                self.set(out);
                let id = self.local(I32);
                self.tagged(this);
                self.e(&[0xA7]);
                self.set(id);
                self.push(at, Rep::Int);
                self.i32c(0);
                self.e(&[0x4E]);
                self.if_(VOID);
                self.get(id);
                self.i32c(129);
                self.e(&[0x49]);
                self.if_(VOID);
                self.push(at, Rep::Int);
                self.e(&[0x45]);
                self.get(id);
                self.i32c(0);
                self.e(&[0x47, 0x71]);
                self.if_(VOID);
                self.get(id);
                self.i32c(1);
                self.e(&[0x6B, 0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
                self.set(out);
                self.end();
                self.else_();
                let (slot, tag) = (self.local(I32), self.local(I32));
                self.abs32(self.cx.abs.strings);
                self.get(id);
                self.i32c(128);
                self.e(&[0x6B]);
                self.i32c(self.cx.abs.string_stride as i32);
                self.e(&[0x6C, 0x6A]);
                self.set(slot);
                self.get(slot);
                self.load8(self.cx.abs.string_tag);
                self.set(tag);
                self.get(tag);
                self.i32c(i32::from(self.cx.abs.string_tag_short));
                self.e(&[0x46]);
                self.if_(VOID);
                self.push(at, Rep::Int);
                self.get(slot);
                self.load8(self.cx.abs.string_short_len);
                self.e(&[0x41, 4, 0x76, 0x49]);
                self.if_(VOID);
                self.get(slot);
                self.push(at, Rep::Int);
                self.e(&[0x6A]);
                self.load8(self.cx.abs.string_short_bytes);
                self.e(&[0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
                self.set(out);
                self.end();
                self.else_();
                self.get(tag);
                self.i32c(i32::from(self.cx.abs.string_tag_long));
                self.e(&[0x46]);
                self.get(tag);
                self.i32c(i32::from(self.cx.abs.string_tag_latin1));
                self.e(&[0x46, 0x72]);
                self.if_(VOID);
                self.push(at, Rep::Int);
                self.get(slot);
                self.load32(self.cx.abs.string_len);
                self.e(&[0x49]);
                self.if_(VOID);
                self.get(slot);
                self.load32(self.cx.abs.string_ptr);
                self.push(at, Rep::Int);
                self.e(&[0x6A]);
                self.load8(0);
                self.e(&[0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
                self.set(out);
                self.end();
                self.else_();
                self.get(tag);
                self.i32c(i32::from(self.cx.abs.string_tag_utf16));
                self.e(&[0x46]);
                self.if_(VOID);
                self.push(at, Rep::Int);
                self.get(slot);
                self.load32(self.cx.abs.string_len);
                self.e(&[0x49]);
                self.if_(VOID);
                self.get(slot);
                self.load32(self.cx.abs.string_ptr);
                self.push(at, Rep::Int);
                self.e(&[0x41, 1, 0x74, 0x6A]);
                self.mem(0x2F, 1, 0);
                self.e(&[0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
                self.set(out);
                self.end();
                self.else_();
                if self.improve {
                    self.spoiled();
                }
                self.tagged(this);
                self.push(at, Rep::Int);
                self.call("h_char_code");
                self.set(out);
                self.end();
                self.end();
                self.end();
                self.end();
                self.end();
                self.get(out);
                let v = self.take(Rep::Tagged, T_NUM);
                self.set_reg(i.a, v);
            }
            Intrinsic::StrIndexOf | Intrinsic::StrIncludes => {
                if args.is_empty() || args.len() > 2 {
                    return false;
                }
                if args.len() == 2 && self.ty(a1) != T_INT {
                    return false;
                }
                if self.ty(this) & T_STR == 0 || self.ty(a0) & T_STR == 0 {
                    return false;
                }
                if !self.is_string(this) || !self.is_string(a0) {
                    return self.dead;
                }
                let from = if args.len() == 2 {
                    self.int(a1)
                } else {
                    self.konst(Value::from_i32(0).to_bits())
                };
                if self.dead {
                    return true;
                }
                self.tagged(this);
                self.tagged(a0);
                self.push(from, Rep::Int);
                self.op1(0x10, self.cx.call_any + 11);
                let n = self.local(I32);
                self.tee(n);
                self.i32c(-1);
                self.e(&[0x48]);
                self.guard("string search needs the interpreter");
                self.get(n);
                if k == Intrinsic::StrIncludes {
                    self.i32c(0);
                    self.e(&[0x4E]);
                    let v = self.take(Rep::Bool, T_BOOL);
                    self.set_reg(i.a, v);
                } else {
                    let v = self.take(Rep::Int, T_INT);
                    self.set_reg(i.a, v);
                }
            }
            Intrinsic::StrStartsWith | Intrinsic::StrEndsWith => {
                if args.len() != 1 {
                    return false;
                }
                if self.ty(this) & T_STR == 0 || self.ty(a0) & T_STR == 0 {
                    return false;
                }
                if !self.is_string(this) || !self.is_string(a0) {
                    return self.dead;
                }
                self.tagged(this);
                self.tagged(a0);
                self.i32c(i32::from(k == Intrinsic::StrEndsWith));
                self.op1(0x10, self.cx.call_any + 10);
                self.maybe_bool(i.a, "string search needs the interpreter");
            }
            Intrinsic::StrSlice | Intrinsic::StrSubstring | Intrinsic::StrSubstr => {
                if args.is_empty() || args.len() > 2 {
                    return false;
                }
                if self.ty(this) & T_STR == 0 || self.ty(a0) & !T_NUM != 0 {
                    return false;
                }
                if args.len() == 2 && self.ty(a1) & !(T_INT | T_UNDEF) != 0 {
                    return false;
                }
                if !self.is_string(this) {
                    return self.dead;
                }
                let start = self.int(a0);
                if self.dead {
                    return true;
                }
                let base = match k {
                    Intrinsic::StrSlice => 0,
                    Intrinsic::StrSubstring => 2,
                    _ => 4,
                };
                let (end, mode) = if args.len() == 2 && self.ty(a1) != T_UNDEF {
                    let end = self.int(a1);
                    if self.dead {
                        return true;
                    }
                    (end, base + 1)
                } else {
                    (self.konst(Value::from_i32(0).to_bits()), base)
                };
                self.tagged(this);
                self.push(start, Rep::Int);
                self.push(end, Rep::Int);
                self.i32c(mode);
                self.call("h_str_slice");
                let out = self.local(I64);
                self.set(out);
                self.get(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("string needs the interpreter");
                self.get(out);
                let v = self.take(Rep::Tagged, T_STR);
                self.set_reg(i.a, v);
            }
            Intrinsic::StrToLower | Intrinsic::StrToUpper => {
                if !args.is_empty() || self.ty(this) & T_STR == 0 {
                    return false;
                }
                if !self.is_string(this) {
                    return self.dead;
                }
                self.tagged(this);
                self.i32c(i32::from(k == Intrinsic::StrToUpper));
                self.call("h_str_case");
                let out = self.local(I64);
                self.set(out);
                self.get(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("string needs the interpreter");
                self.get(out);
                let v = self.take(Rep::Tagged, T_STR);
                self.set_reg(i.a, v);
            }
            Intrinsic::UriOp(mode) => {
                if args.len() != 1 || self.ty(a0) & T_STR == 0 {
                    return false;
                }
                if !self.is_string(a0) {
                    return self.dead;
                }
                self.tagged(a0);
                self.i32c(i32::from(mode));
                self.call("h_uri_op");
                let out = self.local(I64);
                self.set(out);
                self.get(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.get(out);
                let v = self.take(Rep::Tagged, T_STR);
                self.set_reg(i.a, v);
            }
            Intrinsic::BoolCtor => {
                if i.op == Opcode::Construct {
                    return false;
                }
                if args.is_empty() {
                    let v = self.konst(Value::FALSE.to_bits());
                    self.set_reg(i.a, v);
                    return true;
                }
                self.truthy(a0);
                let v = self.take(Rep::Bool, T_BOOL);
                self.set_reg(i.a, v);
            }
            Intrinsic::NumberCtor => {
                if i.op == Opcode::Construct {
                    return false;
                }
                if args.is_empty() {
                    let v = self.konst(Value::from_i32(0).to_bits());
                    self.set_reg(i.a, v);
                    return true;
                }
                let t = self.ty(a0);
                if t & !T_NUM == 0 && t != 0 {
                    self.set_reg(i.a, a0);
                    return true;
                }
                if t == T_NULL {
                    let v = self.konst(Value::from_i32(0).to_bits());
                    self.set_reg(i.a, v);
                    return true;
                }
                if t == T_UNDEF {
                    let v = self.konst(Value::from_number(f64::NAN).to_bits());
                    self.set_reg(i.a, v);
                    return true;
                }
                if t == T_BOOL {
                    self.push(a0, Rep::Bool);
                    let v = self.take(Rep::Int, T_INT);
                    self.set_reg(i.a, v);
                    return true;
                }
                let odd = T_OBJ | T_BIG | T_SYM | T_EMPTY;
                if t & !odd == 0 {
                    return false;
                }
                self.tagged(a0);
                self.call("h_to_number");
                let v = self.take(Rep::Tagged, T_NUM);
                if t & odd != 0 {
                    self.tagged(v);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("number needs the interpreter");
                }
                self.set_reg(i.a, v);
            }
            Intrinsic::StringCtor => {
                if i.op == Opcode::Construct {
                    return false;
                }
                if args.is_empty() {
                    self.i64c(TAG_STRING);
                    let v = self.take(Rep::Tagged, T_STR);
                    self.set_reg(i.a, v);
                    return true;
                }
                let t = self.ty(a0);
                if t == T_STR {
                    self.set_reg(i.a, a0);
                    return true;
                }
                let odd = T_OBJ | T_BIG | T_SYM | T_EMPTY;
                if t & !odd == 0 {
                    return false;
                }
                if t & odd == 0 {
                    if t & !T_NUM == 0 {
                        self.tagged(a0);
                        self.i32c(10);
                        self.call("h_num_to_string");
                    } else {
                        self.i64c(TAG_STRING);
                        self.tagged(a0);
                        self.call("h_concat");
                    }
                    let v = self.take(Rep::Tagged, T_STR);
                    self.set_reg(i.a, v);
                    return true;
                }
                // Strings pass through; other primitives use h_concat, the rest the interpreter.
                let out = self.local(I64);
                let may_str = t & T_STR != 0;
                if may_str {
                    self.tag_is(a0, 0xFFFA);
                    self.if_(VOID);
                    self.tagged(a0);
                    self.set(out);
                    self.else_();
                }
                self.i64c(TAG_STRING);
                self.tagged(a0);
                self.call("h_concat");
                self.tee(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("string needs the interpreter");
                if may_str {
                    self.end();
                }
                self.get(out);
                let v = self.take(Rep::Tagged, T_STR);
                self.set_reg(i.a, v);
            }
            Intrinsic::StrTrim(mode) => {
                if !args.is_empty() || self.ty(this) & T_STR == 0 {
                    return false;
                }
                if !self.is_string(this) {
                    return self.dead;
                }
                self.tagged(this);
                self.i32c(i32::from(mode));
                self.call("h_str_trim");
                let out = self.local(I64);
                self.set(out);
                self.get(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("string needs the interpreter");
                self.get(out);
                let v = self.take(Rep::Tagged, T_STR);
                self.set_reg(i.a, v);
            }
            Intrinsic::StrIdentity => {
                if !args.is_empty() || self.ty(this) & T_STR == 0 {
                    return false;
                }
                if !self.is_string(this) {
                    return self.dead;
                }
                self.set_reg(i.a, this);
            }
            Intrinsic::BoolIdentity => {
                let t = self.ty(this);
                if !args.is_empty() || t & T_BOOL == 0 {
                    return false;
                }
                if t != T_BOOL {
                    self.tagged(this);
                    self.i64c(Value::TRUE.to_bits());
                    self.e(&[0x51]);
                    self.tagged(this);
                    self.i64c(Value::FALSE.to_bits());
                    self.e(&[0x51, 0x72, 0x45]);
                    self.guard("not a boolean");
                    self.narrow(this, T_BOOL);
                }
                self.set_reg(i.a, this);
            }
            Intrinsic::NumIdentity => {
                let t = self.ty(this);
                if !args.is_empty() || t & T_NUM == 0 {
                    return false;
                }
                if t & !T_NUM != 0 {
                    self.tagged(this);
                    self.i64c(0x0001_0000_0000_0000);
                    self.e(&[0x7C]);
                    self.i64c(0xFFFA_0000_0000_0000);
                    self.e(&[0x5A]);
                    self.guard("not a number");
                    self.narrow(this, T_NUM);
                }
                self.set_reg(i.a, this);
            }
            Intrinsic::DateGetTime => {
                if self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.call("h_date_get_time");
                let v = self.take(Rep::Tagged, T_NUM);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.set_reg(i.a, v);
            }
            Intrinsic::DateGet(field) => {
                if self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.i32c(i32::from(field));
                self.call("h_date_get");
                let v = self.take(Rep::Tagged, T_NUM);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.set_reg(i.a, v);
            }
            Intrinsic::DateSetTime => {
                if args.len() > 1 || self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.tagged(a0);
                self.call("h_date_set_time");
                let v = self.take(Rep::Tagged, T_NUM);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("built-in with effects needs the interpreter");
                self.effect();
                self.set_reg(i.a, v);
            }
            Intrinsic::DateToIso => {
                if self.ty(this) & T_OBJ == 0 {
                    return false;
                }
                self.tagged(this);
                self.call("h_date_to_iso");
                let v = self.take(Rep::Tagged, T_STR);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.effect();
                self.st.moved();
                self.set_reg(i.a, v);
            }
            Intrinsic::BoolToString => {
                if self.ty(this) & T_BOOL == 0 {
                    return false;
                }
                self.tagged(this);
                self.call("h_bool_to_string");
                let v = self.take(Rep::Tagged, T_STR);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("builtin needs the interpreter");
                self.set_reg(i.a, v);
            }
            Intrinsic::StrLastIndexOf => {
                if args.is_empty()
                    || args.len() > 2
                    || self.ty(this) & T_STR == 0
                    || self.ty(a0) & T_STR == 0
                    || (args.len() == 2 && self.ty(a1) & !(T_INT | T_UNDEF) != 0)
                {
                    return false;
                }
                if !self.is_string(this) || !self.is_string(a0) {
                    return self.dead;
                }
                let from = if args.len() == 2 && self.ty(a1) != T_UNDEF {
                    let f = self.int(a1);
                    if self.dead {
                        return true;
                    }
                    Some(f)
                } else {
                    None
                };
                self.tagged(this);
                self.tagged(a0);
                match from {
                    Some(f) => {
                        self.push(f, Rep::Int);
                        self.i32c(1);
                    }
                    None => {
                        self.i32c(0);
                        self.i32c(0);
                    }
                }
                self.call("h_str_last_index_of");
                let n = self.local(I32);
                self.tee(n);
                self.i32c(-2);
                self.e(&[0x46]);
                self.guard("string search needs the interpreter");
                self.get(n);
                let v = self.take(Rep::Int, T_INT);
                self.set_reg(i.a, v);
            }
            Intrinsic::StrSplit => {
                if args.len() != 1 || self.ty(this) & T_STR == 0 {
                    return false;
                }
                let sep = self.ty(a0);
                if sep & (T_STR | T_OBJ) == 0 {
                    return false;
                }
                if !self.is_string(this) {
                    return self.dead;
                }
                // Only a separator known or hinted to be a string stays lazy. Other types,
                // RegExps included, use the helper that handles both and never guards as a string.
                let string_sep = sep == T_STR || (self.hint_str.contains(&a0) && self.nest == 0);
                if string_sep {
                    if !self.is_string(a0) {
                        return self.dead;
                    }
                    if self.cx.opt.alloc && self.cx.opt.facts {
                        let v = self.lazy(
                            T_OBJ,
                            Def::VirtualSplit {
                                text: this,
                                sep: a0,
                            },
                        );
                        let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                        self.st.maps.insert(v, vec![(ShapeId::DENSE_ARRAY.0, meta)]);
                        self.set_reg(i.a, v);
                    } else {
                        self.tagged(this);
                        self.tagged(a0);
                        self.call("h_str_split");
                        let out = self.local(I64);
                        self.set(out);
                        self.get(out);
                        self.i64c(SENTINEL);
                        self.e(&[0x51]);
                        self.guard("builtin needs the interpreter");
                        self.get(out);
                        let v = self.take(Rep::Tagged, T_OBJ);
                        self.st.moved();
                        if self.cx.opt.facts {
                            let array = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                            self.st.maps.insert(v, vec![(5, array)]);
                        }
                        self.set_reg(i.a, v);
                    }
                } else if let Def::VirtualRegExp { pat, flags, .. } = &self.vals[a0 as usize].def {
                    let (pat, flags) = (*pat, *flags);
                    let cl = self.vals[a0 as usize].local;
                    self.tagged(this);
                    self.get(cl);
                    self.i32c(i32::from(pat));
                    self.i32c(i32::from(flags));
                    self.call("h_str_split_rx_lit");
                    let out = self.local(I64);
                    self.set(out);
                    self.get(out);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("built-in with effects needs the interpreter");
                    self.get(out);
                    let v = self.take(Rep::Tagged, T_OBJ);
                    self.effect();
                    self.wrote(&[0]);
                    self.st.moved();
                    self.st.arrays.clear();
                    if self.cx.opt.facts {
                        let array = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                        self.st.maps.insert(v, vec![(5, array)]);
                    }
                    self.set_reg(i.a, v);
                } else {
                    self.tagged(this);
                    self.tagged(a0);
                    self.call("h_str_split_rx");
                    let out = self.local(I64);
                    self.set(out);
                    self.get(out);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("built-in with effects needs the interpreter");
                    self.get(out);
                    let v = self.take(Rep::Tagged, T_OBJ);
                    self.effect();
                    self.wrote(&[0]);
                    self.st.moved();
                    self.st.arrays.clear();
                    if self.cx.opt.facts {
                        let array = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                        self.st.maps.insert(v, vec![(5, array)]);
                    }
                    self.set_reg(i.a, v);
                }
            }
            Intrinsic::StrMatch | Intrinsic::StrSearch => {
                if args.len() != 1 || self.ty(this) & T_STR == 0 || self.ty(a0) & T_OBJ == 0 {
                    return false;
                }
                let lit = match self.vals[a0 as usize].def {
                    Def::VirtualRegExp {
                        pat, flags, global, ..
                    } if k == Intrinsic::StrMatch || !global => {
                        Some((pat, flags, self.vals[a0 as usize].local, global))
                    }
                    _ => None,
                };
                if k == Intrinsic::StrMatch {
                    if let Some((pat, flags, cl, false)) = lit
                        && let Some(cap) = self.result_used_only_for_cap(i, i.a)
                    {
                        self.tagged(this);
                        self.get(cl);
                        self.i32c(i32::from(pat));
                        self.i32c(i32::from(flags));
                        self.i32c(cap as i32);
                        self.call("h_str_match_cap_lit");
                        let raw = self.take(Rep::Tagged, T_STR | T_UNDEF);
                        self.tagged(raw);
                        self.i64c(SENTINEL);
                        self.e(&[0x51]);
                        self.guard("builtin needs the interpreter");
                        self.effect();
                        self.wrote(&[0]);
                        self.st.moved();
                        self.st.arrays.clear();
                        let mv = self.lazy(
                            T_OBJ | T_NULL,
                            Def::VirtualMatchCap {
                                index: cap,
                                val: raw,
                            },
                        );
                        self.set_reg(i.a, mv);
                        return true;
                    }
                    if let Some((pat, flags, cl, _)) = lit {
                        self.tagged(this);
                        self.get(cl);
                        self.i32c(i32::from(pat));
                        self.i32c(i32::from(flags));
                        self.call("h_str_match_lit");
                    } else {
                        self.tagged(this);
                        self.tagged(a0);
                        self.call("h_str_match");
                    }
                    let v = self.take(Rep::Tagged, T_OBJ | T_NULL);
                    self.tagged(v);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("builtin needs the interpreter");
                    self.effect();
                    self.wrote(&[0]);
                    self.st.moved();
                    self.st.arrays.clear();
                    self.set_reg(i.a, v);
                } else {
                    if let Some((pat, flags, cl, _)) = lit {
                        self.tagged(this);
                        self.get(cl);
                        self.i32c(i32::from(pat));
                        self.i32c(i32::from(flags));
                        self.call("h_str_search_lit");
                    } else {
                        self.tagged(this);
                        self.tagged(a0);
                        self.call("h_str_search");
                    }
                    let n = self.local(I32);
                    self.tee(n);
                    self.i32c(-2);
                    self.e(&[0x46]);
                    self.guard("builtin needs the interpreter");
                    self.effect();
                    self.wrote(&[0]);
                    self.get(n);
                    let v = self.take(Rep::Int, T_INT);
                    self.set_reg(i.a, v);
                }
            }
            Intrinsic::RegExpTest => {
                if args.len() != 1 || self.ty(this) & T_OBJ == 0 || self.ty(a0) & T_STR == 0 {
                    return false;
                }
                if let Def::VirtualRegExp {
                    pat,
                    flags,
                    reject,
                    global: false,
                } = self.vals[this as usize].def
                {
                    let cl = self.vals[this as usize].local;
                    let v = self.regexp_test_lit(a0, cl, pat, flags, reject);
                    self.set_reg(i.a, v);
                    return true;
                }
                self.tagged(this);
                self.tagged(a0);
                self.op1(0x10, self.cx.call_any + 9);
                let n = self.local(I32);
                self.tee(n);
                self.i32c(0);
                self.e(&[0x48]);
                self.guard("built-in with effects needs the interpreter");
                self.get(n);
                let v = self.take(Rep::Bool, T_BOOL);
                self.effect();
                self.wrote(&[0]);
                self.set_reg(i.a, v);
            }
            Intrinsic::RegExpExec => {
                if args.len() != 1 || self.ty(this) & T_OBJ == 0 || self.ty(a0) & T_STR == 0 {
                    return false;
                }
                if self.result_used_as_bool_only(i, i.a) {
                    if let Def::VirtualRegExp {
                        pat,
                        flags,
                        global: false,
                        ..
                    } = self.vals[this as usize].def
                    {
                        let cl = self.vals[this as usize].local;
                        self.tagged(a0);
                        self.get(cl);
                        self.i32c(i32::from(pat));
                        self.i32c(i32::from(flags));
                        self.call("h_regexp_exec_bool_lit");
                    } else {
                        self.tagged(this);
                        self.tagged(a0);
                        self.call("h_regexp_exec_bool");
                    }
                    let n = self.local(I32);
                    self.tee(n);
                    self.i32c(0);
                    self.e(&[0x48]);
                    self.guard("built-in with effects needs the interpreter");
                    self.get(n);
                    let v = self.take(Rep::Bool, T_BOOL);
                    self.effect();
                    self.wrote(&[0]);
                    self.set_reg(i.a, v);
                    return true;
                }
                if let Some(cap) = self.result_used_only_for_cap(i, i.a) {
                    if let Def::VirtualRegExp {
                        pat,
                        flags,
                        global: false,
                        ..
                    } = self.vals[this as usize].def
                    {
                        let cl = self.vals[this as usize].local;
                        self.tagged(a0);
                        self.get(cl);
                        self.i32c(i32::from(pat));
                        self.i32c(i32::from(flags));
                        self.i32c(cap as i32);
                        self.call("h_str_match_cap_lit");
                    } else {
                        self.tagged(this);
                        self.tagged(a0);
                        self.i32c(cap as i32);
                        self.call("h_regexp_exec_cap");
                    }
                    let raw = self.take(Rep::Tagged, T_STR | T_UNDEF);
                    self.tagged(raw);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("built-in with effects needs the interpreter");
                    self.effect();
                    self.wrote(&[0]);
                    self.st.moved();
                    self.st.arrays.clear();
                    let mv = self.lazy(
                        T_OBJ | T_NULL,
                        Def::VirtualMatchCap {
                            index: cap,
                            val: raw,
                        },
                    );
                    self.set_reg(i.a, mv);
                    return true;
                }
                if let Def::VirtualRegExp {
                    pat,
                    flags,
                    global: false,
                    ..
                } = self.vals[this as usize].def
                {
                    let cl = self.vals[this as usize].local;
                    self.tagged(a0);
                    self.get(cl);
                    self.i32c(i32::from(pat));
                    self.i32c(i32::from(flags));
                    self.call("h_regexp_exec_lit");
                } else {
                    self.tagged(this);
                    self.tagged(a0);
                    self.call("h_regexp_exec");
                }
                let v = self.take(Rep::Tagged, T_OBJ | T_NULL);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("built-in with effects needs the interpreter");
                self.effect();
                self.wrote(&[0]);
                self.st.moved();
                self.st.arrays.clear();
                self.set_reg(i.a, v);
            }
            Intrinsic::StrReplace => {
                let pat = self.ty(a0);
                if args.len() != 2
                    || self.ty(this) & T_STR == 0
                    || !(pat == T_STR || pat & T_OBJ != 0)
                    || !((self.ty(a1) & T_STR != 0 && self.ty(a1) & T_OBJ == 0)
                        || (self.ty(a1) & T_OBJ != 0 && pat & T_OBJ != 0))
                {
                    return false;
                }
                if !self.is_string(this) {
                    return self.dead;
                }
                if pat & T_OBJ != 0 && self.ty(a1) & T_OBJ != 0 {
                    // The helper may run page code, so registers and frames go out first.
                    let win = self.win();
                    for r in i.a + 1..=i.a + 1 + args.len() {
                        let v = self.reg(r);
                        self.spill(win + r as u32, v);
                    }
                    self.flush(i);
                    self.push_frames(i.next);
                    self.get(L_BASE);
                    self.i32c((win + i.a as u32) as i32);
                    self.e(&[0x6A]);
                    self.call("h_str_replace_rx_fn");
                    let out = self.local(I64);
                    self.set(out);
                    self.get(out);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    let stub = self.stub(Stub::Unwind);
                    self.leave_if(stub);
                    self.get(out);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x51]);
                    self.guard("built-in with effects needs the interpreter");
                    self.get(out);
                    let v = self.take(Rep::Tagged, T_STR);
                    let above = win + i.a as u32;
                    self.ran_code(Some(above));
                    self.st.homes.remove(&above);
                    self.set_reg(i.a, v);
                } else if pat == T_STR {
                    self.tagged(this);
                    self.tagged(a0);
                    self.tagged(a1);
                    self.call("h_str_replace");
                    let out = self.local(I64);
                    self.set(out);
                    self.get(out);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("builtin needs the interpreter");
                    self.get(out);
                    let v = self.take(Rep::Tagged, T_STR);
                    self.set_reg(i.a, v);
                } else {
                    if let Def::VirtualRegExp {
                        pat: rpat, flags, ..
                    } = self.vals[a0 as usize].def
                    {
                        let cl = self.vals[a0 as usize].local;
                        self.tagged(this);
                        self.get(cl);
                        self.i32c(i32::from(rpat));
                        self.i32c(i32::from(flags));
                        self.tagged(a1);
                        self.call("h_str_replace_rx_lit");
                    } else {
                        self.tagged(this);
                        self.tagged(a0);
                        self.tagged(a1);
                        self.call("h_str_replace_rx");
                    }
                    let out = self.local(I64);
                    self.set(out);
                    self.get(out);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("built-in with effects needs the interpreter");
                    self.get(out);
                    let v = self.take(Rep::Tagged, T_STR);
                    self.effect();
                    self.wrote(&[0]);
                    self.st.moved();
                    self.st.arrays.clear();
                    self.set_reg(i.a, v);
                }
            }
            Intrinsic::FromCharCode => {
                if args.len() != 1 || self.ty(a0) & !T_NUM != 0 {
                    return false;
                }
                let code = self.int(a0);
                if self.dead {
                    return true;
                }
                // ASCII bytes are static strings; the rest ask the engine for its answer.
                let callee = self.reg(i.a);
                let (masked, out) = (self.local(I32), self.local(I64));
                self.push(code, Rep::Int);
                self.i32c(0xFFFF);
                self.e(&[0x71]);
                self.tee(masked);
                self.i32c(128);
                self.e(&[0x49]);
                self.if_(VOID);
                self.get(masked);
                self.i32c(1);
                self.e(&[0x6A, 0xAD]);
                self.i64c(TAG_STRING);
                self.e(&[0x84]);
                self.set(out);
                self.else_();
                self.tagged(callee);
                self.tagged(this);
                self.tagged(a0);
                self.tagged(self.undef);
                self.i32c(1);
                self.call("h_answer");
                self.set(out);
                self.end();
                self.get(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("built-in needs the interpreter");
                self.effect();
                self.st.arrays.clear();
                self.st.typed.clear();
                self.get(out);
                let v = self.take(Rep::Tagged, T_STR);
                self.set_reg(i.a, v);
            }
            Intrinsic::Push => {
                if (3..=8).contains(&args.len()) {
                    if !self.cx.opt.alloc || self.ty(this) & T_OBJ == 0 {
                        return false;
                    }
                    let this = self.real_arg(this);
                    let mut vals = Vec::with_capacity(args.len());
                    for &a in args {
                        vals.push(self.real_arg(a));
                    }
                    let buf = self.cx.array_scratch();
                    for (k, &v) in vals.iter().enumerate() {
                        self.i32c(buf as i32);
                        self.tagged(v);
                        self.store64(8 * k as u32);
                    }
                    self.tagged(this);
                    self.i32c(buf as i32);
                    self.i32c(args.len() as i32);
                    self.call("h_push_buf");
                    let out = self.local(I32);
                    self.tee(out);
                    self.i32c(0);
                    self.e(&[0x48]);
                    self.guard("array needs the interpreter");
                    self.effect();
                    self.st.arrays.clear();
                    self.st.typed.clear();
                    self.get(out);
                    let v = self.take(Rep::Int, T_INT);
                    self.set_reg(i.a, v);
                    return true;
                }
                if args.len() == 2 {
                    if !self.cx.opt.alloc || self.ty(this) & T_OBJ == 0 {
                        return false;
                    }
                    self.tagged(this);
                    self.tagged(args[0]);
                    self.tagged(args[1]);
                    self.call("h_push2");
                    let out = self.local(I32);
                    self.tee(out);
                    self.i32c(0);
                    self.e(&[0x48]);
                    self.guard("array needs the interpreter");
                    self.effect();
                    self.st.arrays.clear();
                    self.st.typed.clear();
                    self.get(out);
                    let v = self.take(Rep::Int, T_INT);
                    self.set_reg(i.a, v);
                    return true;
                }
                if args.len() != 1 {
                    return false;
                }
                if self.cx.opt.alloc && self.ty(this) & T_OBJ != 0 {
                    let (out, done, a, eid, e, tag, len, cap, ptr) = (
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                        self.local(I32),
                    );
                    self.i32c(0);
                    self.set(done);
                    self.is_object(this);
                    self.if_(VOID);
                    self.abs32(self.cx.abs.cells_ptr);
                    self.tagged(this);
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
                    self.i32c(
                        (EXTENSIBLE
                            | IS_PROTO
                            | 0b110
                            | u32::from(wind::heap::FLAG_SHARED_ELEMENTS))
                            as i32,
                    );
                    self.e(&[0x71]);
                    self.i32c(EXTENSIBLE as i32);
                    self.e(&[0x46, 0x71]);
                    self.get(a);
                    self.load32(8);
                    self.tee(eid);
                    self.i32c(0);
                    self.e(&[0x47, 0x71]);
                    self.if_(VOID);
                    self.abs32(self.cx.abs.elements_slots);
                    self.get(eid);
                    self.i32c(self.cx.abs.elements_stride as i32);
                    self.e(&[0x6C, 0x6A]);
                    self.tee(e);
                    self.load8(self.cx.el.tag);
                    self.tee(tag);
                    self.i32c(self.cx.el.i32s as i32);
                    self.e(&[0x46]);
                    self.get(tag);
                    self.i32c(self.cx.el.f64s as i32);
                    self.e(&[0x46, 0x72]);
                    self.get(tag);
                    self.i32c(self.cx.el.values as i32);
                    self.e(&[0x46, 0x72]);
                    self.if_(VOID);
                    self.get(e);
                    self.load32(self.cx.el.len);
                    self.set(len);
                    self.get(e);
                    self.load32(self.cx.el.cap);
                    self.set(cap);
                    self.get(len);
                    self.get(cap);
                    self.e(&[0x49]);
                    self.get(len);
                    self.i32c(60_000);
                    self.e(&[0x49, 0x71]);
                    self.if_(VOID);
                    self.get(e);
                    self.load32(self.cx.el.ptr);
                    self.set(ptr);
                    let int = self.ty(a0) & T_INT != 0;
                    let num = self.ty(a0) & T_NUM != 0;
                    self.get(tag);
                    self.i32c(self.cx.el.values as i32);
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(ptr);
                    self.get(len);
                    self.e(&[0x41, 3, 0x74, 0x6A]);
                    self.tagged(a0);
                    self.store64(0);
                    if self.needs_note(a0) {
                        let clean = (self.cx.abs.elements_clean, self.cx.abs.elements_clean_len);
                        self.note_slot(eid, clean, |b| {
                            b.get(eid);
                            b.get(len);
                            b.call("h_wrote_element");
                        });
                    }
                    self.push_grew(e, len, out, done);
                    self.else_();
                    if int {
                        self.get(tag);
                        self.i32c(self.cx.el.i32s as i32);
                        self.e(&[0x46]);
                        self.if_(VOID);
                        if self.ty(a0) == T_INT {
                            self.get(ptr);
                            self.get(len);
                            self.e(&[0x41, 2, 0x74, 0x6A]);
                            self.push(a0, Rep::Int);
                            self.store32(0);
                            self.push_grew(e, len, out, done);
                        } else {
                            self.tag_is(a0, 0xFFFF);
                            self.if_(VOID);
                            self.get(ptr);
                            self.get(len);
                            self.e(&[0x41, 2, 0x74, 0x6A]);
                            self.tagged(a0);
                            self.e(&[0xA7]);
                            self.store32(0);
                            self.push_grew(e, len, out, done);
                            self.end();
                        }
                        self.else_();
                        self.get(tag);
                        self.i32c(self.cx.el.f64s as i32);
                        self.e(&[0x46]);
                        self.if_(VOID);
                        self.push_f64(e, ptr, len, out, done, a0);
                        self.end();
                        self.end();
                    } else if num {
                        self.get(tag);
                        self.i32c(self.cx.el.f64s as i32);
                        self.e(&[0x46]);
                        self.if_(VOID);
                        self.push_f64(e, ptr, len, out, done, a0);
                        self.end();
                    }
                    self.end();
                    self.end();
                    if int {
                        self.else_();
                        let el = self.cx.el;
                        self.get(tag);
                        self.i32c(el.inline_i32 as i32);
                        self.e(&[0x46]);
                        self.if_(VOID);
                        self.get(e);
                        self.load8(el.inline_i32_len);
                        self.tee(len);
                        self.i32c(3);
                        self.e(&[0x49]);
                        self.if_(VOID);
                        if self.ty(a0) == T_INT {
                            self.get(e);
                            self.get(len);
                            self.e(&[0x41, 2, 0x74, 0x6A]);
                            self.push(a0, Rep::Int);
                            self.store32(el.inline_i32_data);
                            self.get(len);
                            self.i32c(1);
                            self.e(&[0x6A]);
                            self.tee(out);
                            self.set(len);
                            self.get(e);
                            self.get(len);
                            self.mem(0x3A, 0, el.inline_i32_len);
                            self.i32c(1);
                            self.set(done);
                        } else {
                            self.tag_is(a0, 0xFFFF);
                            self.if_(VOID);
                            self.get(e);
                            self.get(len);
                            self.e(&[0x41, 2, 0x74, 0x6A]);
                            self.tagged(a0);
                            self.e(&[0xA7]);
                            self.store32(el.inline_i32_data);
                            self.get(len);
                            self.i32c(1);
                            self.e(&[0x6A]);
                            self.tee(out);
                            self.set(len);
                            self.get(e);
                            self.get(len);
                            self.mem(0x3A, 0, el.inline_i32_len);
                            self.i32c(1);
                            self.set(done);
                            self.end();
                        }
                        self.end();
                        self.end();
                    }
                    self.end();
                    self.end();
                    self.end();
                    self.get(done);
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.tagged(this);
                    self.tagged(a0);
                    self.call("h_push");
                    self.set(out);
                    self.end();
                    self.get(out);
                    self.i32c(0);
                    self.e(&[0x48]);
                    self.guard("array needs the interpreter");
                    self.effect();
                    self.st.arrays.clear();
                    self.st.typed.clear();
                    self.get(out);
                    let v = self.take(Rep::Int, T_INT);
                    self.set_reg(i.a, v);
                } else {
                    self.tagged(this);
                    self.tagged(a0);
                    self.call("h_push");
                    let n = self.local(I32);
                    self.tee(n);
                    self.i32c(0);
                    self.e(&[0x48]);
                    self.guard("array needs the interpreter");
                    self.effect();
                    self.st.arrays.clear();
                    self.get(n);
                    let v = self.take(Rep::Int, T_INT);
                    self.set_reg(i.a, v);
                }
            }
            Intrinsic::DataViewGet(kind) => {
                if !self.cx.opt.alloc
                    || !(1..=2).contains(&args.len())
                    || self.ty(this) & T_OBJ == 0
                    || self.ty(args[0]) & !(T_INT | T_UNDEF) != 0
                    || (args.len() == 2
                        && self.ty(args[1]) & !(T_BOOL | T_INT | T_UNDEF | T_NULL) != 0)
                {
                    return false;
                }
                let (ptr, len) = self.dataview_data(this, false);
                if self.dead {
                    return true;
                }
                let idx = self.int(args[0]);
                if self.dead {
                    return true;
                }
                let addr = self.dv_addr(kind, ptr, len, idx);
                let le_arg = args.get(1).copied();
                let le = if kind.width() == 1 {
                    Some(true)
                } else {
                    self.dv_little(le_arg)
                };
                match le {
                    Some(le) => self.dv_load(kind, le, addr),
                    None => {
                        let arg = le_arg.expect("an endian argument");
                        self.truthy(arg);
                        self.if_(if kind.int() { I32 } else { F64 });
                        self.dv_load(kind, true, addr);
                        self.else_();
                        self.dv_load(kind, false, addr);
                        self.end();
                    }
                }
                let v = if kind.int() {
                    self.take(Rep::Int, T_INT)
                } else {
                    self.take(Rep::F64, T_NUM)
                };
                self.set_reg(i.a, v);
            }
            Intrinsic::DataViewSet(kind) => {
                if !self.cx.opt.alloc
                    || !(2..=3).contains(&args.len())
                    || self.ty(this) & T_OBJ == 0
                    || self.ty(args[0]) & !(T_INT | T_UNDEF) != 0
                    || self.ty(args[1]) & !T_NUM != 0
                    || self.ty(args[1]) == 0
                    || (args.len() == 3
                        && self.ty(args[2]) & !(T_BOOL | T_INT | T_UNDEF | T_NULL) != 0)
                {
                    return false;
                }
                let (ptr, len) = self.dataview_data(this, true);
                if self.dead {
                    return true;
                }
                let idx = self.int(args[0]);
                if self.dead {
                    return true;
                }
                let val = if kind.is_float() {
                    self.number(args[1])
                } else {
                    self.bit_operand(args[1], self.ty(args[1]))
                };
                if self.dead {
                    return true;
                }
                let addr = self.dv_addr(kind, ptr, len, idx);
                let le_arg = args.get(2).copied();
                let le = if kind.width() == 1 {
                    Some(true)
                } else {
                    self.dv_little(le_arg)
                };
                match le {
                    Some(le) => self.dv_store(kind, le, addr, val),
                    None => {
                        let arg = le_arg.expect("an endian argument");
                        self.truthy(arg);
                        self.if_(VOID);
                        self.dv_store(kind, true, addr, val);
                        self.else_();
                        self.dv_store(kind, false, addr, val);
                        self.end();
                    }
                }
                self.effect();
                self.set_reg(i.a, self.undef);
            }
            Intrinsic::Bind => {
                if !self.cx.opt.alloc || self.ty(this) & T_OBJ == 0 || args.len() > 5 {
                    return false;
                }
                let this_arg = args.first().copied().unwrap_or(self.undef);
                let bound_args: Vec<V> = args.get(1..).unwrap_or(&[]).to_vec();
                let nested = std::iter::once(this_arg)
                    .chain(bound_args.iter().copied())
                    .any(|v| matches!(self.vals[v as usize].def, Def::VirtualBoundFn { .. }));
                if nested {
                    return false;
                }
                let def = self.vals[this as usize].def.clone();
                if matches!(
                    &def,
                    Def::VirtualObj { .. }
                        | Def::VirtualArray(..)
                        | Def::VirtualSplit { .. }
                        | Def::VirtualRegExp { .. }
                        | Def::VirtualBoundFn { .. }
                        | Def::Keys(_)
                        | Def::ForIn { .. }
                ) {
                    return false;
                }
                if !matches!(&def, Def::VirtualClosure { .. }) {
                    self.object(this);
                    if self.dead {
                        return true;
                    }
                    let a = self.addr(this);
                    self.get(a);
                    self.load8(26);
                    self.i32c(ObjectKind::Closure.as_u8() as i32);
                    self.e(&[0x47]);
                    self.guard("bind needs the interpreter");
                    self.get(a);
                    self.load32(24);
                    self.i32c(BOUND_FLAG | i32::from(wind::heap::FLAG_CTOR));
                    self.e(&[0x71]);
                    self.guard("bind needs the interpreter");
                }
                let cell = self.cx.bind_scratch();
                let v = self.lazy(
                    T_OBJ,
                    Def::VirtualBoundFn {
                        target: this,
                        this_arg,
                        args: bound_args.into_boxed_slice(),
                    },
                );
                self.vals[v as usize].local = cell;
                self.set_reg(i.a, v);
            }
            Intrinsic::Call | Intrinsic::Apply => return false,
        }
        true
    }
    /// Whether register `d`, written by `i`, is only tested for truthiness and then dead.
    fn result_used_as_bool_only(&self, i: &Ins, d: usize) -> bool {
        let f = self.frames.last().expect("a frame");
        if f.code.captured.has(d) || f.code.rank.contains_key(&i.next) {
            return false;
        }
        let Some(next) = f.code.ins.get(&i.next) else {
            return false;
        };
        match next.op {
            Opcode::JmpIfFalse | Opcode::JmpIfTrue if next.a == d => {
                !f.code.live_at(next.next).has(d) && !f.code.live_at(next.to).has(d)
            }
            Opcode::Not if next.bx == d => next.a == d || !f.code.live_at(next.next).has(d),
            _ => false,
        }
    }
    /// Whether `reg` written at `i` is only consumed by a `TemplateConcat` in the same block.
    fn only_for_template_concat(&self, i: &Ins, reg: usize) -> bool {
        let Some(f) = self.frames.last() else {
            return false;
        };
        if f.code.captured.has(reg) {
            return false;
        }
        let mut pc = i.next;
        for _ in 0..32 {
            if f.code.rank.contains_key(&pc) {
                return false;
            }
            let Some(next) = f.code.ins.get(&pc) else {
                return false;
            };
            if next.is(ExtOp::TemplateConcat) || next.is(ExtOp::AddJoin) {
                let start = (next.payload & 0xff) as usize;
                let count = ((next.payload >> 8) & 0xff) as usize;
                let dest = next.b;
                return (start..start + count).contains(&reg)
                    && (dest == reg || !f.code.live_at(next.next).has(reg));
            }
            if next.flow() != crate::code::Flow::Next {
                return false;
            }
            let Some((reads, writes)) = next.operands() else {
                return false;
            };
            if reads.contains(&reg)
                || writes.contains(&reg)
                || next.clobbers_above().is_some_and(|cut| reg >= cut)
            {
                return false;
            }
            pc = next.next;
        }
        false
    }
    /// The small constant integer key that a `GetElem` reads from its key register.
    fn cap_elem_key(&self, code: &Code, f: usize, g: &Ins) -> Option<u32> {
        if g.op != Opcode::GetElem || g.c == g.b {
            return None;
        }
        let prev = code.ins.range(..g.pc).next_back().map(|(_, &i)| i)?;
        if prev.next != g.pc || prev.flow() != Flow::Next || prev.a != g.c {
            return None;
        }
        let key = match prev.op {
            Opcode::LoadSmi => i32::from(prev.bx as u16 as i16),
            Opcode::LoadConst => self.cx.fun(f).body.consts.get(prev.bx).copied()?.as_i32()?,
            _ => return None,
        };
        (0..=8).contains(&key).then_some(key as u32)
    }
    /// The capture index when `g` reads it from `reg` and the old value is dead after `g`.
    fn cap_get_elem(&self, code: &Code, f: usize, g: &Ins, reg: usize) -> Option<u32> {
        if g.op != Opcode::GetElem || g.b != reg || g.c == reg {
            return None;
        }
        if g.a != reg && code.live_at(g.next).has(reg) {
            return None;
        }
        self.cap_elem_key(code, f, g)
    }
    /// Whether the branch at `from` is the only predecessor of `target`.
    fn cap_only_pred(&self, code: &Code, from: usize, target: usize) -> bool {
        if target == 0 {
            return false;
        }
        for (&pc, ins) in &code.ins {
            if pc == from {
                continue;
            }
            let hits = match ins.flow() {
                Flow::Next => ins.next == target,
                Flow::Jump => ins.to == target,
                Flow::Branch => ins.to == target || ins.next == target,
                Flow::Table => code.tables.get(&pc).is_some_and(|to| to.contains(&target)),
                Flow::Stop | Flow::Unknown => false,
            };
            if hits {
                return false;
            }
        }
        true
    }
    /// The capture index a match result at register `reg` is read for, if it never escapes.
    pub(super) fn result_used_only_for_cap(&self, i: &Ins, reg: usize) -> Option<u32> {
        if self.cx.opt.stress || self.slow.as_ref().is_some_and(|s| !s.from.is_empty()) {
            return None;
        }
        let f = self.frames.last().expect("a frame");
        let code = &f.code;
        if code.captured.has(reg) || code.rank.contains_key(&i.next) {
            return None;
        }
        let first = *code.ins.get(&i.next)?;
        let (start, cur_reg) = match first.op {
            Opcode::Mov if first.bx == reg && first.a != reg => {
                if code.captured.has(first.a)
                    || code.live_at(first.next).has(reg)
                    || code.rank.contains_key(&first.next)
                {
                    return None;
                }
                (*code.ins.get(&first.next)?, first.a)
            }
            _ => (first, reg),
        };
        let g = match start.op {
            Opcode::LoadSmi | Opcode::LoadConst if start.a != cur_reg => {
                if code.rank.contains_key(&start.next) {
                    return None;
                }
                *code.ins.get(&start.next)?
            }
            _ => start,
        };
        if !self.unreached(g.pc)
            && let Some(k) = self.cap_get_elem(code, f.f, &g, cur_reg)
        {
            return Some(k);
        }
        let (truthy, falsy) = match start.op {
            Opcode::JmpIfFalse if start.a == cur_reg => (start.next, start.to),
            Opcode::JmpIfTrue if start.a == cur_reg => (start.to, start.next),
            _ => return None,
        };
        if code.live_at(falsy).has(cur_reg)
            || self.unreached(truthy)
            || code.loops.contains_key(&truthy)
            || !self.cap_only_pred(code, start.pc, truthy)
        {
            return None;
        }
        let mut pc = truthy;
        for _ in 0..12 {
            let ins = *code.ins.get(&pc)?;
            if let Some(k) = self.cap_get_elem(code, f.f, &ins, cur_reg) {
                return Some(k);
            }
            if !matches!(ins.op, Opcode::LoadSmi | Opcode::LoadConst) || ins.a == cur_reg {
                return None;
            }
            if ins.flow() != Flow::Next || code.rank.contains_key(&ins.next) {
                return None;
            }
            pc = ins.next;
        }
        None
    }
    /// Whether a DataView's byte order is true here, or `None` when only the runtime knows.
    fn dv_little(&self, arg: Option<V>) -> Option<bool> {
        Some(match arg {
            None => false,
            Some(v) => self.truth_of(&self.st, v)?,
        })
    }
    /// Bounds-checks `idx` and emits the byte address of the accessed element.
    fn dv_addr(&mut self, kind: DvKind, ptr: u32, len: u32, idx: V) -> u32 {
        let width = kind.width() as i32;
        self.get(len);
        self.i32c(width);
        self.e(&[0x48]);
        self.guard("dataview out of bounds");
        self.push(idx, Rep::Int);
        self.get(len);
        self.i32c(width);
        self.e(&[0x6B, 0x4B]);
        self.guard("dataview out of bounds");
        let addr = self.local(I32);
        self.get(ptr);
        self.push(idx, Rep::Int);
        self.e(&[0x6A]);
        self.set(addr);
        addr
    }
    /// Replaces the low 16 bits on the stack with their bytes swapped.
    fn swap16(&mut self) {
        let t = self.local(I32);
        self.tee(t);
        self.i32c(0xFF);
        self.e(&[0x71]);
        self.i32c(8);
        self.e(&[0x74]);
        self.get(t);
        self.i32c(8);
        self.e(&[0x76]);
        self.i32c(0xFF);
        self.e(&[0x71, 0x72]);
    }
    /// Replaces the 32-bit value on the stack with its bytes swapped.
    fn swap32(&mut self) {
        let t = self.local(I32);
        self.tee(t);
        self.i32c(0xFF);
        self.e(&[0x71]);
        self.i32c(24);
        self.e(&[0x74]);
        self.get(t);
        self.i32c(0xFF00);
        self.e(&[0x71]);
        self.i32c(8);
        self.e(&[0x74, 0x72]);
        self.get(t);
        self.i32c(8);
        self.e(&[0x76]);
        self.i32c(0xFF00);
        self.e(&[0x71, 0x72]);
        self.get(t);
        self.i32c(24);
        self.e(&[0x76, 0x72]);
    }
    /// Replaces the 64-bit value on the stack with its bytes swapped.
    fn swap64(&mut self) {
        let t = self.local(I64);
        for (mask, shift) in [
            (0x00FF_00FF_00FF_00FFu64, 8u64),
            (0x0000_FFFF_0000_FFFF, 16),
        ] {
            self.tee(t);
            self.i64c(mask);
            self.e(&[0x83]);
            self.i64c(shift);
            self.e(&[0x86]);
            self.get(t);
            self.i64c(shift);
            self.e(&[0x88]);
            self.i64c(mask);
            self.e(&[0x83, 0x84]);
        }
        self.i64c(32);
        self.e(&[0x89]);
    }
    /// Pushes the value of a DataView at `addr` as a JS number.
    fn dv_load(&mut self, kind: DvKind, le: bool, addr: u32) {
        match kind {
            DvKind::I8 | DvKind::U8 => {
                self.get(addr);
                let op = if kind == DvKind::I8 { 0x2C } else { 0x2D };
                self.mem(op, 0, 0);
            }
            DvKind::I16 | DvKind::U16 => {
                self.get(addr);
                self.mem(0x2F, 0, 0);
                if !le {
                    self.swap16();
                }
                if kind == DvKind::I16 {
                    self.i32c(16);
                    self.e(&[0x74]);
                    self.i32c(16);
                    self.e(&[0x75]);
                }
            }
            DvKind::I32 | DvKind::U32 => {
                self.get(addr);
                self.mem(0x28, 0, 0);
                if !le {
                    self.swap32();
                }
                if kind == DvKind::U32 {
                    self.e(&[0xB8]);
                }
            }
            DvKind::F32 => {
                if le {
                    self.get(addr);
                    self.mem(0x2A, 0, 0);
                } else {
                    let scratch = self.cx.dv_scratch();
                    self.i32c(scratch as i32);
                    self.get(addr);
                    self.mem(0x28, 0, 0);
                    self.swap32();
                    self.mem(0x36, 0, 0);
                    self.i32c(scratch as i32);
                    self.mem(0x2A, 0, 0);
                }
                self.e(&[0xBB]);
            }
            DvKind::F64 => {
                if le {
                    self.get(addr);
                    self.mem(0x2B, 0, 0);
                } else {
                    self.get(addr);
                    self.mem(0x29, 0, 0);
                    self.swap64();
                    self.e(&[0xBF]);
                }
            }
        }
    }
    /// Writes `val` into a DataView at `addr`.
    fn dv_store(&mut self, kind: DvKind, le: bool, addr: u32, val: V) {
        match kind {
            DvKind::I8 | DvKind::U8 => {
                self.get(addr);
                self.push(val, Rep::Int);
                self.mem(0x3A, 0, 0);
            }
            DvKind::I16 | DvKind::U16 => {
                self.get(addr);
                self.push(val, Rep::Int);
                if !le {
                    self.swap16();
                }
                self.mem(0x3B, 0, 0);
            }
            DvKind::I32 | DvKind::U32 => {
                self.get(addr);
                self.push(val, Rep::Int);
                if !le {
                    self.swap32();
                }
                self.mem(0x36, 0, 0);
            }
            DvKind::F32 => {
                if le {
                    self.get(addr);
                    self.push(val, Rep::F64);
                    self.e(&[0xB6]);
                    self.mem(0x38, 0, 0);
                } else {
                    let scratch = self.cx.dv_scratch();
                    self.i32c(scratch as i32);
                    self.push(val, Rep::F64);
                    self.e(&[0xB6]);
                    self.mem(0x38, 0, 0);
                    self.get(addr);
                    self.i32c(scratch as i32);
                    self.mem(0x28, 0, 0);
                    self.swap32();
                    self.mem(0x36, 0, 0);
                }
            }
            DvKind::F64 => {
                self.get(addr);
                self.push(val, Rep::F64);
                if le {
                    self.mem(0x39, 0, 0);
                } else {
                    self.e(&[0xBD]);
                    self.swap64();
                    self.mem(0x37, 0, 0);
                }
            }
        }
    }
    /// Inline `indexOf(x)` / `includes(x)` on a dense array when Wasm decides hits and misses.
    /// False when the target type needs the plain `h_array_index_of` call.
    fn array_index_of_fast(&mut self, i: &Ins, is_includes: bool, this: V, target: V) -> bool {
        let edge = |to| Edge { to, moves: vec![] };
        let tt = self.ty(target);
        let empty_str = matches!(&self.vals[target as usize].def, Def::Str(_, s) if s.is_empty());
        let allowed = T_INT | T_OBJ | T_SYM | T_BOOL | T_NULL | T_UNDEF;
        if !empty_str && tt & allowed == 0 {
            return false;
        }
        let (has_int, has_other) = (tt & T_INT != 0, tt & !T_INT != 0);
        let check_tag = !empty_str && tt & !allowed != 0;
        let (out, done, a, eid, e, tag, len, ptr, idx, want, t16) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        let (arr_l, target_l, elem_l) = (self.local(I64), self.local(I64), self.local(I64));
        let (join, empty, miss, hit) = (
            self.new_block(),
            self.new_block(),
            self.new_block(),
            self.new_block(),
        );
        self.i32c(0);
        self.set(done);
        self.tagged(this);
        self.set(arr_l);
        self.tagged(target);
        self.set(target_l);
        if check_tag {
            self.get(target_l);
            self.e(&[0x42, 48, 0x88, 0xA7]);
            self.tee(t16);
            self.i32c(0xFFFF);
            self.e(&[0x46]);
            self.get(t16);
            self.i32c(0xFFFD);
            self.e(&[0x46, 0x72]);
            self.get(t16);
            self.i32c(0xFFFB);
            self.e(&[0x46, 0x72]);
            self.get(t16);
            self.i32c(0xFFF9);
            self.e(&[0x46, 0x72]);
            self.get(target_l);
            self.i64c(TAG_STRING);
            self.e(&[0x51, 0x72]);
            let ok = self.new_block();
            self.blocks[self.cur].term = Term::If(edge(ok), edge(join));
            self.cur = ok;
            self.dead = false;
        }
        self.is_object(this);
        let fast1 = self.new_block();
        self.blocks[self.cur].term = Term::If(edge(fast1), edge(join));
        self.cur = fast1;
        self.dead = false;
        self.abs32(self.cx.abs.cells_ptr);
        self.get(arr_l);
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
        let fast2 = self.new_block();
        self.blocks[self.cur].term = Term::If(edge(fast2), edge(join));
        self.cur = fast2;
        self.dead = false;
        self.get(a);
        self.load32(8);
        self.tee(eid);
        self.e(&[0x45]);
        let fast2b = self.new_block();
        self.blocks[self.cur].term = Term::If(edge(empty), edge(fast2b));
        self.cur = fast2b;
        self.dead = false;
        self.abs32(self.cx.abs.elements_slots);
        self.get(eid);
        self.i32c(self.cx.abs.elements_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(e);
        self.load8(self.cx.el.tag);
        self.tee(tag);
        self.i32c(1);
        self.e(&[0x6B]);
        self.i32c(i32::from(self.cx.el.values));
        self.e(&[0x49]);
        self.get(tag);
        self.i32c(i32::from(self.cx.el.inline_i32));
        self.e(&[0x46, 0x72]);
        self.get(tag);
        self.i32c(i32::from(self.cx.el.inline_val));
        self.e(&[0x46, 0x72]);
        let fast3 = self.new_block();
        self.blocks[self.cur].term = Term::If(edge(fast3), edge(join));
        self.cur = fast3;
        self.dead = false;
        self.get(tag);
        self.i32c(i32::from(self.cx.el.inline_i32));
        self.e(&[0x46]);
        self.if_(I32);
        self.get(e);
        self.load8(self.cx.el.inline_i32_len);
        self.else_();
        self.get(tag);
        self.i32c(i32::from(self.cx.el.inline_val));
        self.e(&[0x46]);
        self.if_(I32);
        self.i32c(1);
        self.else_();
        self.get(e);
        self.load32(self.cx.el.len);
        self.end();
        self.end();
        self.tee(len);
        self.e(&[0x45]);
        let path = self.new_block();
        self.blocks[self.cur].term = Term::If(edge(empty), edge(path));
        self.cur = path;
        self.dead = false;
        self.get(tag);
        self.i32c(i32::from(self.cx.el.inline_i32));
        self.e(&[0x46]);
        self.if_(I32);
        self.get(e);
        self.i32c(self.cx.el.inline_i32_data as i32);
        self.e(&[0x6A]);
        self.else_();
        self.get(tag);
        self.i32c(i32::from(self.cx.el.inline_val));
        self.e(&[0x46]);
        self.if_(I32);
        self.get(e);
        self.i32c(self.cx.el.inline_val_data as i32);
        self.e(&[0x6A]);
        self.else_();
        self.get(e);
        self.load32(self.cx.el.ptr);
        self.end();
        self.end();
        self.set(ptr);
        // Packed i32 elements with an i32 target.
        let mut path_b = None;
        if has_int {
            let loop_a_init = self.new_block();
            let else_to = if has_other {
                let b = self.new_block();
                path_b = Some(b);
                b
            } else {
                join
            };
            self.get(tag);
            self.i32c(i32::from(self.cx.el.i32s));
            self.e(&[0x46]);
            self.get(tag);
            self.i32c(i32::from(self.cx.el.inline_i32));
            self.e(&[0x46, 0x72]);
            if has_other {
                self.get(target_l);
                self.i64c(TAG_INT32);
                self.e(&[0x5A, 0x71]);
            }
            self.blocks[self.cur].term = Term::If(edge(loop_a_init), edge(else_to));
            self.cur = loop_a_init;
            self.dead = false;
            self.i32c(0);
            self.set(idx);
            self.get(target_l);
            self.e(&[0xA7]);
            self.set(want);
            let header_a = self.new_block();
            self.blocks[self.cur].term = Term::Jump(edge(header_a));
            self.cur = header_a;
            self.dead = false;
            self.get(idx);
            self.get(len);
            self.e(&[0x49]);
            let body_a = self.new_block();
            self.blocks[self.cur].term = Term::If(edge(body_a), edge(miss));
            self.cur = body_a;
            self.dead = false;
            self.get(ptr);
            self.get(idx);
            self.e(&[0x41, 2, 0x74, 0x6A]);
            self.load32(0);
            self.get(want);
            self.e(&[0x46]);
            let next_a = self.new_block();
            self.blocks[self.cur].term = Term::If(edge(hit), edge(next_a));
            self.cur = next_a;
            self.dead = false;
            self.get(idx);
            self.i32c(1);
            self.e(&[0x6A]);
            self.set(idx);
            self.blocks[self.cur].term = Term::Jump(edge(header_a));
        }
        if has_other {
            if let Some(b) = path_b {
                self.cur = b;
                self.dead = false;
            }
            // Packed values with a bit-exact target: object, symbol, special or empty string.
            self.get(tag);
            self.i32c(i32::from(self.cx.el.values));
            self.e(&[0x46]);
            self.get(tag);
            self.i32c(i32::from(self.cx.el.inline_val));
            self.e(&[0x46, 0x72]);
            if has_int {
                if !check_tag {
                    self.get(target_l);
                    self.e(&[0x42, 48, 0x88, 0xA7]);
                    self.tee(t16);
                }
                self.get(t16);
                self.i32c(0xFFFF);
                self.e(&[0x47, 0x71]);
            }
            let loop_b_init = self.new_block();
            self.blocks[self.cur].term = Term::If(edge(loop_b_init), edge(join));
            self.cur = loop_b_init;
            self.dead = false;
            self.i32c(0);
            self.set(idx);
            let header_b = self.new_block();
            self.blocks[self.cur].term = Term::Jump(edge(header_b));
            self.cur = header_b;
            self.dead = false;
            self.get(idx);
            self.get(len);
            self.e(&[0x49]);
            let body_b = self.new_block();
            self.blocks[self.cur].term = Term::If(edge(body_b), edge(miss));
            self.cur = body_b;
            self.dead = false;
            self.get(ptr);
            self.get(idx);
            self.e(&[0x41, 3, 0x74, 0x6A]);
            self.load64(0);
            self.tee(elem_l);
            self.i64c(Value::EMPTY.to_bits());
            self.e(&[0x51]);
            let check_b = self.new_block();
            self.blocks[self.cur].term = Term::If(edge(join), edge(check_b));
            self.cur = check_b;
            self.dead = false;
            self.get(elem_l);
            self.get(target_l);
            self.e(&[0x51]);
            let next_b = self.new_block();
            self.blocks[self.cur].term = Term::If(edge(hit), edge(next_b));
            self.cur = next_b;
            self.dead = false;
            self.get(idx);
            self.i32c(1);
            self.e(&[0x6A]);
            self.set(idx);
            self.blocks[self.cur].term = Term::Jump(edge(header_b));
        }
        self.cur = empty;
        self.dead = false;
        self.i32c(-1);
        self.set(out);
        self.i32c(1);
        self.set(done);
        self.blocks[self.cur].term = Term::Jump(edge(join));
        self.cur = miss;
        self.dead = false;
        self.i32c(-1);
        self.set(out);
        self.i32c(1);
        self.set(done);
        self.blocks[self.cur].term = Term::Jump(edge(join));
        self.cur = hit;
        self.dead = false;
        self.get(idx);
        self.set(out);
        self.i32c(1);
        self.set(done);
        self.blocks[self.cur].term = Term::Jump(edge(join));
        self.cur = join;
        self.dead = false;
        self.get(done);
        self.e(&[0x45]);
        self.if_(VOID);
        self.tagged(this);
        self.tagged(target);
        self.i32c(0);
        self.i32c(i32::from(is_includes));
        self.op1(0x10, self.cx.call_any + 12);
        self.set(out);
        self.end();
        self.get(out);
        self.i32c(-2);
        self.e(&[0x46]);
        self.guard("builtin needs the interpreter");
        if is_includes {
            self.get(out);
            self.i32c(0);
            self.e(&[0x4E]);
            let v = self.take(Rep::Bool, T_BOOL);
            self.set_reg(i.a, v);
        } else {
            self.get(out);
            let v = self.take(Rep::Int, T_INT);
            self.set_reg(i.a, v);
        }
        true
    }
    /// Pushes whether `cb` is a closure that this compiled `each` can call.
    fn each_cb_ok(&mut self, cb: V, multi: bool, env: u32) {
        let (ok, a) = (self.local(I32), self.local(I32));
        let cb_l = self.local(I64);
        self.i32c(0);
        self.set(ok);
        self.tagged(cb);
        self.tee(cb_l);
        self.e(&[0x42, 47, 0x88, 0xA7]);
        self.i32c(OBJECT_BITS);
        self.e(&[0x46]);
        self.if_(VOID);
        self.abs32(self.cx.abs.cells_ptr);
        self.get(cb_l);
        self.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
        self.tee(a);
        self.load32(24);
        self.i32c(i32::from(wind::heap::FLAG_CTOR));
        self.e(&[0x71, 0x45]);
        if multi {
            self.get(a);
            self.load8(26);
            self.i32c(ObjectKind::Closure.as_u8() as i32);
            self.e(&[0x46, 0x71]);
            self.get(a);
            self.load32(20);
            self.abs32(env);
            self.e(&[0x46, 0x71]);
        } else {
            self.get(cb_l);
            self.i32c(0);
            self.mem(0x35, 2, env + 4);
            self.i64c(TAG_OBJECT);
            self.e(&[0x84, 0x51, 0x71]);
        }
        self.if_(VOID);
        self.i32c(1);
        self.set(ok);
        self.end();
        self.end();
        self.get(ok);
    }
    /// Whether `g` can be inlined in the loop with no guard or throw, as a virtual callback.
    fn each_cb_inline_safe(&self, i: &Ins, site: &Site, g: usize) -> bool {
        let fun = self.cx.fun(g);
        let Some(code) = fun.code.as_ref() else {
            return false;
        };
        if code.has_handlers
            || !code.loops.is_empty()
            || code.collects
            || code.counts
            || code.kept > 0
            || code.captured != crate::code::Regs::default()
        {
            return false;
        }
        let targets_ok = code.ins.values().all(|ins| match ins.flow() {
            Flow::Branch => code.ins.contains_key(&ins.to) && code.ins.contains_key(&ins.next),
            Flow::Jump => code.ins.contains_key(&ins.to),
            _ => true,
        });
        // Only instructions that cannot guard or throw: a guard inside `each` would skip the
        // remaining elements.
        let simple = targets_ok
            && code.ins.values().all(|ins| {
                fun.profile
                    .sites
                    .get(&(ins.pc as u32))
                    .is_some_and(|seen| each_ins_safe(ins, seen))
            });
        if !simple {
            return false;
        }
        let opt = &self.cx.opt;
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
        let times = f64::from(site.n) / site.targets.len().max(site.inner.len()).max(1) as f64;
        opt.inline
            && !covered
            && self.frames.len() < 8
            && !self.frames.iter().any(|f| f.f == g)
            && size > 0
            && size <= opt.inline_len
            && super::driver::pays_inlined(&fun.profile, times, opt)
            && (size <= 24 || self.inlined + size <= opt.inline_total)
    }
    /// Whether register `r` cannot be read on any path that starts at `from`.
    fn reg_dead_from(&self, from: usize, r: usize) -> bool {
        let f = self.frames.last().expect("a frame");
        let code = &f.code;
        let fun = self.cx.fun(f.f);
        let handlers = fun.body.handlers();
        let mut seen = std::collections::HashSet::new();
        let mut work = vec![from];
        while let Some(pc) = work.pop() {
            if !seen.insert(pc) {
                continue;
            }
            if handlers
                .iter()
                .any(|h| (h.try_start..h.try_end).contains(&(pc as u32)))
            {
                return false;
            }
            let Some(ins) = code.ins.get(&pc) else {
                return false;
            };
            let Some((uses, defs)) = ins.operands() else {
                return false;
            };
            if uses.contains(&r) {
                return false;
            }
            match ins.flow() {
                Flow::Next => {
                    if !defs.contains(&r) {
                        work.push(ins.next);
                    }
                }
                Flow::Jump => work.push(ins.to),
                Flow::Branch => {
                    work.push(ins.to);
                    work.push(ins.next);
                }
                Flow::Table => match code.tables.get(&pc) {
                    Some(to) => work.extend(to.iter().copied()),
                    None => return false,
                },
                Flow::Stop => {}
                Flow::Unknown => return false,
            }
        }
        true
    }
    /// Whether `v` holds or refers to `target`, directly or in a virtual container.
    fn mentions(&self, v: V, target: V) -> bool {
        if v == target {
            return true;
        }
        match &self.vals[v as usize].def {
            Def::VirtualArray(elems, _) => elems.iter().any(|&e| self.mentions(e, target)),
            Def::VirtualSplit { text, sep } => *text == target || *sep == target,
            Def::VirtualMatchCap { val, .. } => *val == target,
            Def::VirtualObj { props, .. } => props.iter().any(|&(_, e)| self.mentions(e, target)),
            Def::VirtualClosure { ups, .. } => {
                ups.iter().flatten().any(|&u| self.mentions(u, target))
            }
            Def::VirtualBoundFn {
                target: t,
                this_arg,
                args,
            } => {
                self.mentions(*t, target)
                    || self.mentions(*this_arg, target)
                    || args.iter().any(|&a| self.mentions(a, target))
            }
            _ => false,
        }
    }
    /// Sets `cthis_l` and `ok` for a direct call of the `each` callback.
    #[allow(clippy::too_many_arguments)]
    fn each_this_depth(
        &mut self,
        tin_v: V,
        tin_loc: u32,
        strict: bool,
        arrow: bool,
        ok: u32,
        cthis_l: u32,
        nframes: usize,
        cwin: u32,
        g_max_regs: u16,
        glob: u32,
        have_this: u32,
    ) {
        if strict || arrow {
            self.get(tin_loc);
            self.set(cthis_l);
            self.depth_and_regs_ok(ok, nframes, cwin, g_max_regs);
        } else {
            self.i32c(0);
            self.set(have_this);
            self.is_object(tin_v);
            self.if_(VOID);
            self.get(tin_loc);
            self.set(cthis_l);
            self.i32c(1);
            self.set(have_this);
            self.else_();
            self.get(tin_loc);
            self.i64c(Value::NULL.to_bits());
            self.e(&[0x51]);
            self.get(tin_loc);
            self.i64c(Value::UNDEFINED.to_bits());
            self.e(&[0x51, 0x72]);
            self.if_(VOID);
            self.abs32(self.cx.abs.global_object);
            self.tee(glob);
            self.if_(VOID);
            self.get(glob);
            self.e(&[0xAD]);
            self.i64c(TAG_OBJECT);
            self.e(&[0x84]);
            self.set(cthis_l);
            self.i32c(1);
            self.set(have_this);
            self.end();
            self.end();
            self.end();
            self.get(have_this);
            self.if_(VOID);
            self.depth_and_regs_ok(ok, nframes, cwin, g_max_regs);
            self.end();
        }
    }
    /// Checks the callback and `thisArg`, and sets `ok` when they and the stack fit.
    #[allow(clippy::too_many_arguments)]
    fn each_cb_this(
        &mut self,
        virtual_cb: bool,
        cb_v: V,
        cb_loc: u32,
        multi: bool,
        env: u32,
        ok: u32,
        cb_raw: u32,
        cb_cell: u32,
        tin_v: V,
        tin_loc: u32,
        strict: bool,
        arrow: bool,
        nframes: usize,
        cwin: u32,
        g_max_regs: u16,
        glob: u32,
        have_this: u32,
        cthis_l: u32,
    ) {
        if virtual_cb {
            self.each_this_depth(
                tin_v, tin_loc, strict, arrow, ok, cthis_l, nframes, cwin, g_max_regs, glob,
                have_this,
            );
        } else {
            self.is_object(cb_v);
            self.if_(VOID);
            self.get(cb_loc);
            self.e(&[0xA7]);
            self.set(cb_raw);
            self.abs32(self.cx.abs.cells_ptr);
            self.get(cb_raw);
            self.e(&[0x41, 4, 0x74, 0x6A]);
            self.set(cb_cell);
            self.get(cb_cell);
            self.load32(24);
            self.i32c(i32::from(wind::heap::FLAG_CTOR));
            self.e(&[0x71, 0x45]);
            if multi {
                self.get(cb_cell);
                self.load8(26);
                self.i32c(ObjectKind::Closure.as_u8() as i32);
                self.e(&[0x46, 0x71]);
                self.get(cb_cell);
                self.load32(20);
                self.abs32(env);
                self.e(&[0x46, 0x71]);
            } else {
                self.get(cb_loc);
                self.i32c(0);
                self.mem(0x35, 2, env + 4);
                self.i64c(TAG_OBJECT);
                self.e(&[0x84, 0x51, 0x71]);
            }
            self.if_(VOID);
            self.each_this_depth(
                tin_v, tin_loc, strict, arrow, ok, cthis_l, nframes, cwin, g_max_regs, glob,
                have_this,
            );
            self.end();
            self.end();
        }
    }
    /// Runs `array.<method>(callback, thisArg)` in Wasm when the callback is a compiled closure.
    /// False when the site needs the plain `h_each` call.
    fn each_fast(&mut self, i: &Ins, kind: u8, native: u32, this: V, args: &[V]) -> bool {
        if !matches!(kind, 0..=7)
            || !self.cx.opt.direct
            || !self.cx.opt.alloc
            || self.nest != 0
            || i.b < 1
            || self.frames.last().is_some_and(|f| f.code.captured.has(i.a))
        {
            return false;
        }
        let empty_fast = kind != 6 || i.b >= 2;
        let site = self.site(i.pc);
        let cb_in = args.first().copied().unwrap_or(self.undef);
        // A virtual closure that cannot inline still calls its compiled code directly.
        let mut virtual_cb: Option<(usize, Box<[Option<V>]>)> = None;
        let mut closure_cb: Option<usize> = None;
        if let Def::VirtualClosure { chunk, ups, .. } = &self.vals[cb_in as usize].def
            && let Some(g) = self.cx.compiled_chunk(*chunk)
        {
            if self.each_cb_inline_safe(i, &site, g) {
                virtual_cb = Some((g, ups.clone()));
            } else {
                closure_cb = Some(g);
            }
        }
        let g = match (&virtual_cb, closure_cb) {
            (Some((g, _)), _) => *g,
            (_, Some(g)) => g,
            (None, None) => match self.callee(&site.inner) {
                Some((Callee::Fn(g), _)) => g,
                _ => return false,
            },
        };
        let Some(index) = self.cx.fun(g).index else {
            return false;
        };
        let m = self.cx.meta_of(g);
        let env = self.cx.meta.fns[m].env;
        let g_max_regs = self.cx.meta.fns[m].max_regs;
        let (params, counts, collects, kept, most, multi, strict, arrow, name) = {
            let fun = self.cx.fun(g);
            let code = fun.code.as_ref();
            let p = &fun.profile;
            (
                usize::from(fun.body.param_count),
                code.is_some_and(|c| c.counts),
                code.is_some_and(|c| c.collects),
                code.map_or(0, |c| c.kept),
                code.map_or(u16::MAX, |c| c.most(&fun.body)),
                fun.profile.multi,
                self.cx.meta.fns[m].strict,
                self.cx.meta.fns[m].arrow,
                p.name.clone(),
            )
        };
        let n_args = if kind == 6 { 4 } else { 3 };
        if collects || n_args > usize::from(most) {
            return false;
        }
        let (win, nframes) = (self.win(), self.frames.len());
        let above = win + i.a as u32;
        let cwin = win + (i.a + 2 + i.b.max(2)) as u32;
        let (el, abs) = (self.cx.el, self.cx.abs);
        let arg2_in = args.get(1).copied().unwrap_or(self.undef);
        // A split array streams its pieces; the callback must not see the array.
        if let Def::VirtualSplit { text, sep } = self.vals[this as usize].def
            && matches!(kind, 2 | 3 | 4 | 5 | 7)
            && params <= 2
            && !counts
            && self.ty(text) == T_STR
            && self.ty(sep) == T_STR
            && cb_in != this
            && arg2_in != this
            && !self.mentions(cb_in, this)
            && !self.mentions(arg2_in, this)
        {
            let (live, captured, fnum) = {
                let f = self.frames.last().expect("a frame");
                let mut live = f.code.live_at(i.next);
                if f.construct {
                    live.add(0);
                }
                (live, f.code.captured, f.f)
            };
            // The call writes `i.a`, so the value it holds now cannot keep the split alive.
            let shared = live
                .iter()
                .filter(|&r| r != i.a)
                .any(|r| self.st.regs.get(r).is_some_and(|&v| self.mentions(v, this)))
                || captured
                    .iter()
                    .any(|r| self.st.regs.get(r).is_some_and(|&v| self.mentions(v, this)))
                || self.frames[1..]
                    .iter()
                    .any(|fr| fr.saved.iter().any(|&v| self.mentions(v, this)))
                || self.st.homes.values().any(|&v| self.mentions(v, this));
            let root_slot = if virtual_cb.is_some() {
                Some(None)
            } else {
                let m = self.cx.meta_of(fnum);
                let max = usize::from(self.cx.meta.fns[m].max_regs);
                let (start, end) = (i.a + 1, i.a + 1 + i.b);
                let cwin_rel = i.a + 2 + i.b.max(2);
                (0..max.min(cwin_rel))
                    .find(|&r| {
                        r != i.a && !(start..=end).contains(&r) && !live.has(r) && !captured.has(r)
                    })
                    .map(|r| Some(r as u32))
            };
            if !shared && let Some(root_slot) = root_slot {
                let info = EachCb {
                    virtual_cb: virtual_cb.as_ref(),
                    index,
                    env,
                    g_max_regs,
                    params,
                    multi,
                    strict,
                    arrow,
                    name: name.as_str(),
                    win,
                    nframes,
                    above,
                    cwin,
                };
                return self
                    .each_split_fast(i, kind, native, this, text, sep, args, root_slot, &info);
            }
        }
        // An empty `Object.keys` list needs no receiver array when the callback is callable.
        let keys_empty = match self.vals[this as usize].def {
            Def::Keys(rec) if empty_fast => {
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
                            | Def::TypeOf(_)
                    )
                };
                let f = self.frames.last().expect("a frame");
                let mut live = f.code.live_at(i.next);
                if f.construct {
                    live.add(0);
                }
                let shared = live.iter().any(|r| self.st.regs.get(r) == Some(&this))
                    || self.frames[1..].iter().any(|fr| fr.saved.contains(&this))
                    || self.st.homes.values().any(|&v| v == this);
                (!lazy(self, cb_in) && !lazy(self, arg2_in) && !shared).then_some(rec)
            }
            _ => None,
        };
        let mut early = Vec::new();
        if let Some(rec) = keys_empty {
            let entry = self.st.clone();
            self.get(rec);
            self.load32(0);
            self.e(&[0x45]);
            let (zero_blk, normal_blk) = (self.new_block(), self.new_block());
            let edge = |to| Edge { to, moves: vec![] };
            self.blocks[self.cur].term = Term::If(edge(zero_blk), edge(normal_blk));
            self.cur = zero_blk;
            self.dead = false;
            self.each_cb_ok(cb_in, multi, env);
            if kind == 0 || kind == 1 {
                self.array_species_intact();
                self.e(&[0x71]);
            }
            let (early_blk, miss_blk) = (self.new_block(), self.new_block());
            self.blocks[self.cur].term = Term::If(edge(early_blk), edge(miss_blk));
            self.cur = early_blk;
            self.dead = false;
            match kind {
                0 | 1 => {
                    let empty = self.alloc_empty_array();
                    self.tagged(empty);
                }
                2 | 5 => self.i64c(Value::UNDEFINED.to_bits()),
                3 => self.i64c(Value::FALSE.to_bits()),
                4 => self.i64c(Value::TRUE.to_bits()),
                6 => self.push(arg2_in, Rep::Tagged),
                _ => self.i64c(Value::from_i32(-1).to_bits()),
            }
            let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
            self.set_reg(i.a, v);
            self.st.homes.remove(&above);
            early.push((self.st.clone(), self.cur, 0));
            self.blocks[self.cur].term = Term::Jump(Edge::default());
            self.blocks[miss_blk].term = Term::Jump(edge(normal_blk));
            self.st = entry;
            self.cur = normal_blk;
            self.dead = false;
        }
        // Materialize the receiver, callback and arguments once for both paths.
        let mut seen = Vec::new();
        let arr_v = self.materialize(this, &mut seen);
        let cb_v = if virtual_cb.is_some() {
            cb_in
        } else {
            self.materialize(cb_in, &mut seen)
        };
        let arg2_v = self.materialize(arg2_in, &mut seen);
        let tin_v = if kind == 6 {
            let ty = self.ty(self.undef);
            self.tagged(self.undef);
            self.take(Rep::Tagged, ty)
        } else {
            arg2_v
        };
        // A lazy value must be the same object wherever its register is used.
        for &(from, to) in &seen {
            if matches!(
                self.vals[from as usize].def,
                Def::Keys(_)
                    | Def::ForIn { .. }
                    | Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualRegExp { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            ) {
                replace_held(&mut self.st.regs, from, to);
                for f in &mut self.frames[1..] {
                    replace_held(&mut f.saved, from, to);
                }
            }
        }
        self.st.moved();
        let before = self.st.clone();
        let (arr_loc, cb_loc, arg2_loc, tin_loc) = (
            self.vals[arr_v as usize].local,
            self.vals[cb_v as usize].local,
            self.vals[arg2_v as usize].local,
            self.vals[tin_v as usize].local,
        );
        let (ok, arr_raw, arr_cell, cb_cell, cb_raw, elem_id, len, tag_l, slot_l) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        let (glob, have_this, good, idx_l, all_num_l, stop_l, skip_l) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        let (cur_elem_l, cell_l, ptr_l, elen_l, out_elem_l, out_ptr_l, yes_l, word_l) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        let (cthis_l, ans_l, elem_l, got_l) = (
            self.local(I64),
            self.local(I64),
            self.local(I64),
            self.local(I64),
        );
        self.get(arr_loc);
        self.e(&[0xA7]);
        self.set(arr_raw);
        // Check receiver, callback, thisArg and stack room; any failure uses `h_each`.
        self.i32c(0);
        self.set(ok);
        self.is_object(arr_v);
        self.if_(VOID);
        self.abs32(abs.cells_ptr);
        self.get(arr_raw);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.tee(arr_cell);
        self.load32(0);
        self.i32c(ShapeId::DENSE_ARRAY.0 as i32);
        self.e(&[0x46]);
        self.get(arr_cell);
        self.load8(26);
        self.i32c(ObjectKind::Array.as_u8() as i32);
        self.e(&[0x46, 0x71]);
        self.get(arr_cell);
        self.load32(24);
        self.i32c(i32::from(wind::heap::FLAG_EXOTIC));
        self.e(&[0x71, 0x45, 0x71]);
        // Slot 0 is reserved; zero its tag and length when `elem_id` is 0, branchless.
        self.get(arr_cell);
        self.load32(8);
        self.tee(elem_id);
        self.i32c(abs.elements_stride as i32);
        self.e(&[0x6C]);
        self.abs32(abs.elements_slots);
        self.e(&[0x6A]);
        self.tee(slot_l);
        self.load8(el.tag);
        self.get(elem_id);
        self.e(&[0x45, 0x45, 0x6C]);
        self.tee(tag_l);
        self.i32c(i32::from(el.values));
        self.e(&[0x4D]);
        self.get(tag_l);
        self.i32c(i32::from(el.inline_i32));
        self.e(&[0x46, 0x72]);
        self.get(tag_l);
        self.i32c(i32::from(el.inline_val));
        self.e(&[0x46, 0x72, 0x71]);
        self.if_(VOID);
        self.get(tag_l);
        self.i32c(i32::from(el.inline_i32));
        self.e(&[0x46]);
        self.if_(I32);
        self.get(slot_l);
        self.load8(el.inline_i32_len);
        self.else_();
        self.get(tag_l);
        self.i32c(i32::from(el.inline_val));
        self.e(&[0x46]);
        self.if_(I32);
        self.i32c(1);
        self.else_();
        self.get(slot_l);
        self.load32(el.len);
        self.get(tag_l);
        self.e(&[0x45, 0x45, 0x6C]);
        self.end();
        self.end();
        self.set(len);
        self.each_cb_this(
            virtual_cb.is_some(),
            cb_v,
            cb_loc,
            multi,
            env,
            ok,
            cb_raw,
            cb_cell,
            tin_v,
            tin_loc,
            strict,
            arrow,
            nframes,
            cwin,
            g_max_regs,
            glob,
            have_this,
            cthis_l,
        );
        self.end();
        self.end();
        if !empty_fast {
            self.get(len);
            self.e(&[0x45]);
            self.if_(VOID);
            self.i32c(0);
            self.set(ok);
            self.end();
        }
        self.get(ok);
        let (setup, fallback) = (self.new_block(), self.new_block());
        self.blocks[self.cur].term = Term::If(
            Edge {
                to: setup,
                moves: vec![],
            },
            Edge {
                to: fallback,
                moves: vec![],
            },
        );
        self.cur = setup;
        self.dead = false;
        self.st = before.clone();
        if let Some((g_cb, _)) = &virtual_cb {
            let g_cb = *g_cb;
            if self
                .cx
                .fun(g_cb)
                .body
                .consts
                .iter()
                .any(|c| c.is_gc_managed())
            {
                let m = self.cx.meta_of(g_cb);
                let env = self.cx.meta.fns[m].env;
                self.abs32(env);
                self.i32c(-1);
                self.e(&[0x46]);
                self.guard("closure of another function");
            }
        }
        for r in i.a + 1..=i.a + 1 + i.b {
            if virtual_cb.is_some() && r == i.a + 2 {
                continue;
            }
            let v = match r {
                r if r == i.a + 1 => arr_v,
                r if r == i.a + 2 => cb_v,
                r if r == i.a + 3 => arg2_v,
                _ => self.reg(r),
            };
            self.spill(win + r as u32, v);
        }
        self.flush(i);
        self.spill(win + i.a as u32 + 1, arr_v);
        if virtual_cb.is_none() {
            self.spill(win + i.a as u32 + 2, cb_v);
        }
        if i.b >= 2 {
            self.spill(win + i.a as u32 + 3, arg2_v);
        }
        self.push_frames(i.next);
        self.i32c(1);
        self.set(good);
        match kind {
            0 => {
                let saved = self.st.clone();
                self.get(len);
                self.e(&[0x45]);
                self.if_(VOID);
                self.get(arr_cell);
                self.load32(4);
                self.abs32(area() + AREA_ARRAY_PROTO);
                self.e(&[0x46]);
                self.array_species_intact();
                self.e(&[0x71]);
                self.if_(VOID);
                let empty = self.alloc_empty_array();
                self.tagged(empty);
                self.set(ans_l);
                self.st = saved;
                self.else_();
                self.get(arr_loc);
                self.get(len);
                self.call("h_each_map_new");
                self.set(ans_l);
                self.end();
                self.else_();
                self.get(arr_loc);
                self.get(len);
                self.call("h_each_map_new");
                self.set(ans_l);
                self.end();
                self.get(ans_l);
                self.i64c(0);
                self.e(&[0x52]);
                self.set(good);
                self.get(good);
                self.if_(VOID);
                self.abs32(abs.cells_ptr);
                self.get(ans_l);
                self.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
                self.load32(8);
                self.set(out_elem_l);
                self.abs32(abs.elements_slots);
                self.get(out_elem_l);
                self.i32c(abs.elements_stride as i32);
                self.e(&[0x6C, 0x6A]);
                self.load32(el.ptr);
                self.set(out_ptr_l);
                self.end();
                self.st.moved();
            }
            1 => {
                let saved = self.st.clone();
                self.get(len);
                self.e(&[0x45]);
                self.if_(VOID);
                self.get(arr_cell);
                self.load32(4);
                self.abs32(area() + AREA_ARRAY_PROTO);
                self.e(&[0x46]);
                self.array_species_intact();
                self.e(&[0x71]);
                self.if_(VOID);
                let empty = self.alloc_empty_array();
                self.tagged(empty);
                self.set(ans_l);
                self.st = saved;
                self.else_();
                self.get(arr_loc);
                self.call("h_each_filter_new");
                self.set(ans_l);
                self.end();
                self.else_();
                self.get(arr_loc);
                self.call("h_each_filter_new");
                self.set(ans_l);
                self.end();
                self.get(ans_l);
                self.i64c(0);
                self.e(&[0x52]);
                self.set(good);
                self.st.moved();
            }
            6 => {
                if i.b >= 2 {
                    self.get(arg2_loc);
                    self.set(ans_l);
                } else {
                    self.i32c(0);
                    self.set(good);
                    self.abs32(abs.elements_slots);
                    self.get(elem_id);
                    self.i32c(abs.elements_stride as i32);
                    self.e(&[0x6C, 0x6A]);
                    self.tee(slot_l);
                    self.load8(el.tag);
                    self.set(tag_l);
                    self.get(tag_l);
                    self.i32c(i32::from(el.i32s));
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(slot_l);
                    self.load32(el.ptr);
                    self.load32(0);
                    self.e(&[0xAD]);
                    self.i64c(TAG_INT32);
                    self.e(&[0x84]);
                    self.set(ans_l);
                    self.i32c(1);
                    self.set(good);
                    self.else_();
                    self.get(tag_l);
                    self.i32c(i32::from(el.f64s));
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(slot_l);
                    self.load32(el.ptr);
                    self.mem(0x2B, 3, 0);
                    let f = self.take(Rep::F64, T_NUM);
                    self.tagged(f);
                    self.set(ans_l);
                    self.i32c(1);
                    self.set(good);
                    self.else_();
                    self.get(tag_l);
                    self.i32c(i32::from(el.inline_i32));
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(slot_l);
                    self.load32(el.inline_i32_data);
                    self.e(&[0xAD]);
                    self.i64c(TAG_INT32);
                    self.e(&[0x84]);
                    self.set(ans_l);
                    self.i32c(1);
                    self.set(good);
                    self.else_();
                    self.get(tag_l);
                    self.i32c(i32::from(el.inline_val));
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(slot_l);
                    self.load64(el.inline_val_data);
                    self.set(ans_l);
                    self.get(ans_l);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x52]);
                    self.set(good);
                    self.else_();
                    self.get(slot_l);
                    self.load32(el.ptr);
                    self.load64(0);
                    self.set(ans_l);
                    self.get(ans_l);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x52]);
                    self.set(good);
                    self.end();
                    self.end();
                    self.end();
                    self.end();
                }
            }
            2 | 5 => {
                self.i64c(Value::UNDEFINED.to_bits());
                self.set(ans_l);
            }
            3 => {
                self.i64c(Value::FALSE.to_bits());
                self.set(ans_l);
            }
            4 => {
                self.i64c(Value::TRUE.to_bits());
                self.set(ans_l);
            }
            7 => {
                self.i64c(Value::from_i32(-1).to_bits());
                self.set(ans_l);
            }
            _ => {}
        }
        let start = self.new_block();
        self.get(good);
        self.blocks[self.cur].term = Term::If(
            Edge {
                to: start,
                moves: vec![],
            },
            Edge {
                to: fallback,
                moves: vec![],
            },
        );
        self.cur = start;
        self.dead = false;
        if kind == 0 || kind == 1 || kind == 6 {
            self.max_reg_written = self.max_reg_written.max(above + 1);
            let p = self.p();
            self.get(p);
            self.get(ans_l);
            self.store64(8 * above);
        }
        self.i32c(if kind == 6 && i.b < 2 { 1 } else { 0 });
        self.set(idx_l);
        if kind == 0 || kind == 1 {
            self.get(len);
            self.e(&[0x45, 0x45]);
            self.set(all_num_l);
        }
        if matches!(kind, 3 | 4 | 5 | 7) {
            self.i32c(0);
            self.set(stop_l);
        }
        let (header, body, done) = (self.new_block(), self.new_block(), self.new_block());
        self.blocks[self.cur].term = Term::Jump(Edge {
            to: header,
            moves: vec![],
        });
        self.cur = header;
        self.get(idx_l);
        self.get(len);
        self.e(&[0x49]);
        self.blocks[self.cur].term = Term::If(
            Edge {
                to: body,
                moves: vec![],
            },
            Edge {
                to: done,
                moves: vec![],
            },
        );
        self.cur = body;
        self.dead = false;
        self.abs32(abs.cells_ptr);
        self.get(arr_raw);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.set(cell_l);
        self.get(cell_l);
        self.load32(8);
        self.tee(cur_elem_l);
        self.get(elem_id);
        self.e(&[0x46]);
        self.if_(VOID);
        self.abs32(abs.elements_slots);
        self.get(cur_elem_l);
        self.i32c(abs.elements_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(slot_l);
        self.load8(el.tag);
        self.set(tag_l);
        self.i64c(Value::EMPTY.to_bits());
        self.set(elem_l);
        self.get(tag_l);
        self.i32c(el.i32s as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(slot_l);
        self.load32(el.ptr);
        self.set(ptr_l);
        self.get(slot_l);
        self.load32(el.len);
        self.set(elen_l);
        self.get(idx_l);
        self.get(elen_l);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(ptr_l);
        self.get(idx_l);
        self.e(&[0x41, 2, 0x74, 0x6A]);
        self.load32(0);
        self.e(&[0xAD]);
        self.i64c(TAG_INT32);
        self.e(&[0x84]);
        self.set(elem_l);
        self.end();
        self.end();
        self.get(tag_l);
        self.i32c(el.f64s as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(slot_l);
        self.load32(el.ptr);
        self.set(ptr_l);
        self.get(slot_l);
        self.load32(el.len);
        self.set(elen_l);
        self.get(idx_l);
        self.get(elen_l);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(ptr_l);
        self.get(idx_l);
        self.e(&[0x41, 3, 0x74, 0x6A]);
        self.mem(0x2B, 3, 0);
        let f = self.take(Rep::F64, T_NUM);
        self.tagged(f);
        self.set(elem_l);
        self.end();
        self.end();
        self.get(tag_l);
        self.i32c(i32::from(el.values));
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(slot_l);
        self.load32(el.ptr);
        self.set(ptr_l);
        self.get(slot_l);
        self.load32(el.len);
        self.set(elen_l);
        self.get(idx_l);
        self.get(elen_l);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(ptr_l);
        self.get(idx_l);
        self.e(&[0x41, 3, 0x74, 0x6A]);
        self.load64(0);
        self.set(elem_l);
        self.end();
        self.end();
        self.get(tag_l);
        self.i32c(i32::from(el.inline_i32));
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(slot_l);
        self.load8(el.inline_i32_len);
        self.set(elen_l);
        self.get(idx_l);
        self.get(elen_l);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(slot_l);
        self.get(idx_l);
        self.e(&[0x41, 2, 0x74, 0x6A]);
        self.load32(el.inline_i32_data);
        self.e(&[0xAD]);
        self.i64c(TAG_INT32);
        self.e(&[0x84]);
        self.set(elem_l);
        self.end();
        self.end();
        self.get(tag_l);
        self.i32c(i32::from(el.inline_val));
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(idx_l);
        self.i32c(1);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(slot_l);
        self.load64(el.inline_val_data);
        self.set(elem_l);
        self.end();
        self.end();
        self.else_();
        self.get(arr_loc);
        self.get(idx_l);
        self.call("h_each_get");
        self.set(elem_l);
        self.end();
        self.i32c(0);
        self.set(skip_l);
        self.get(elem_l);
        self.i64c(Value::EMPTY.to_bits());
        self.e(&[0x51]);
        self.if_(VOID);
        if kind == 5 || kind == 7 {
            self.i64c(Value::UNDEFINED.to_bits());
            self.set(elem_l);
        } else {
            if kind == 0 {
                self.i32c(0);
                self.set(all_num_l);
            }
            self.i32c(1);
            self.set(skip_l);
        }
        self.end();
        let mut advance = None;
        if virtual_cb.is_some() {
            let call_blk = self.new_block();
            let next_blk = self.new_block();
            self.get(skip_l);
            self.blocks[self.cur].term = Term::If(
                Edge {
                    to: next_blk,
                    moves: vec![],
                },
                Edge {
                    to: call_blk,
                    moves: vec![],
                },
            );
            self.cur = call_blk;
            self.dead = false;
            advance = Some(next_blk);
        } else {
            self.get(skip_l);
            self.e(&[0x45]);
            self.if_(VOID);
        }
        if let Some((g_cb, ups)) = &virtual_cb {
            let g_cb = *g_cb;
            let this_v = {
                self.get(cthis_l);
                self.take(Rep::Tagged, T_ANY)
            };
            let mut cb_args: Vec<V> = Vec::with_capacity(params);
            for r in 0..params {
                self.push_each_arg(kind, r, ans_l, elem_l, idx_l, arr_loc);
                let v = self.take(Rep::Tagged, T_ANY);
                cb_args.push(v);
            }
            let ok = self
                .call_known_to_virtual(
                    i,
                    g_cb,
                    cb_v,
                    this_v,
                    &cb_args,
                    cwin,
                    false,
                    Some(i.a),
                    Some(ups.clone()),
                )
                .expect("virtual callback inlines");
            assert!(ok, "virtual callback inlines");
            let rv = self.reg(i.a);
            self.tagged(rv);
            self.set(got_l);
        } else {
            if kept > 0 && params < n_args {
                self.max_reg_written = self.max_reg_written.max(cwin + 1 + n_args as u32);
                let p = self.p();
                for r in params..n_args {
                    self.get(p);
                    self.push_each_arg(kind, r, ans_l, elem_l, idx_l, arr_loc);
                    self.store64(8 * (cwin + 1 + r as u32));
                }
            }
            self.get(L_BASE);
            self.i32c(cwin as i32);
            self.e(&[0x6A]);
            self.get(L_DEPTH);
            self.i32c(nframes as i32);
            self.e(&[0x6A]);
            self.get(cb_raw);
            self.get(cthis_l);
            for r in 0..params {
                self.push_each_arg(kind, r, ans_l, elem_l, idx_l, arr_loc);
            }
            if counts {
                self.i32c(n_args as i32);
            }
            *self
                .made
                .entry(format!("call {name}[{start}]"))
                .or_default() += 1;
            self.op1(0x10, HELPERS.len() as u32 + index as u32);
            self.set(got_l);
            self.get(got_l);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            let stub = self.stub(Stub::Unwind);
            self.leave_if(stub);
        }
        match kind {
            0 => {
                self.get(got_l);
                self.i64c(48);
                self.e(&[0x88, 0xA7]);
                self.i32c(0xFFFA);
                self.e(&[0x6B]);
                self.i32c(4);
                self.e(&[0x49]);
                self.if_(VOID);
                self.get(out_elem_l);
                self.e(&[0x41, 6, 0x76]);
                self.tee(word_l);
                self.abs32(abs.elements_clean_len);
                self.e(&[0x49]);
                self.if_(VOID);
                self.abs32(abs.elements_clean);
                self.get(word_l);
                self.e(&[0x41, 3, 0x74, 0x6A]);
                self.load64(0);
                self.get(out_elem_l);
                self.e(&[0xAD, 0x88, 0xA7, 0x41, 1, 0x71]);
                self.if_(VOID);
                self.get(out_elem_l);
                self.get(idx_l);
                self.call("h_wrote_element");
                self.end();
                self.end();
                self.end();
                self.get(out_ptr_l);
                self.get(idx_l);
                self.e(&[0x41, 3, 0x74, 0x6A]);
                self.get(got_l);
                self.store64(0);
                self.get(all_num_l);
                self.e(&[0x45]);
                self.if_(VOID);
                self.get(got_l);
                self.i64c(0x0001_0000_0000_0000);
                self.e(&[0x7C]);
                self.i64c(0xFFFA_0000_0000_0000);
                self.e(&[0x54]);
                self.set(all_num_l);
                self.end();
            }
            6 => {
                self.get(got_l);
                self.set(ans_l);
                self.max_reg_written = self.max_reg_written.max(above + 1);
                let p = self.p();
                self.get(p);
                self.get(ans_l);
                self.store64(8 * above);
            }
            2 => {}
            1 | 3 | 4 | 5 | 7 => {
                self.i32c(0);
                self.set(yes_l);
                self.get(got_l);
                self.i64c(Value::TRUE.to_bits());
                self.e(&[0x51]);
                self.if_(VOID);
                self.i32c(1);
                self.set(yes_l);
                self.else_();
                self.get(got_l);
                self.i64c(Value::FALSE.to_bits());
                self.e(&[0x51]);
                self.get(got_l);
                self.i64c(Value::NULL.to_bits());
                self.e(&[0x51, 0x72]);
                self.get(got_l);
                self.i64c(Value::UNDEFINED.to_bits());
                self.e(&[0x51, 0x72]);
                self.e(&[0x45]);
                self.if_(VOID);
                self.get(got_l);
                self.i64c(TAG_INT32);
                self.e(&[0x5A]);
                self.if_(VOID);
                self.get(got_l);
                self.e(&[0xA7, 0x45, 0x45]);
                self.set(yes_l);
                self.else_();
                self.get(got_l);
                self.i64c(47);
                self.e(&[0x88, 0xA7]);
                self.i32c(0x1FFFA);
                self.e(&[0x46]);
                self.if_(VOID);
                self.i32c(1);
                self.set(yes_l);
                self.else_();
                self.get(got_l);
                self.call("h_truthy");
                self.set(yes_l);
                self.end();
                self.end();
                self.end();
                self.end();
                if kind == 1 {
                    self.get(yes_l);
                    self.if_(VOID);
                    self.get(ans_l);
                    self.get(elem_l);
                    self.call("h_each_filter_push");
                    self.get(all_num_l);
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.get(elem_l);
                    self.i64c(0x0001_0000_0000_0000);
                    self.e(&[0x7C]);
                    self.i64c(0xFFFA_0000_0000_0000);
                    self.e(&[0x54]);
                    self.set(all_num_l);
                    self.end();
                    self.end();
                } else {
                    match kind {
                        3 => {
                            self.get(yes_l);
                            self.if_(VOID);
                            self.i64c(Value::TRUE.to_bits());
                            self.set(ans_l);
                            self.i32c(1);
                            self.set(stop_l);
                            self.end();
                        }
                        4 => {
                            self.get(yes_l);
                            self.e(&[0x45]);
                            self.if_(VOID);
                            self.i64c(Value::FALSE.to_bits());
                            self.set(ans_l);
                            self.i32c(1);
                            self.set(stop_l);
                            self.end();
                        }
                        5 => {
                            self.get(yes_l);
                            self.if_(VOID);
                            self.get(elem_l);
                            self.set(ans_l);
                            self.i32c(1);
                            self.set(stop_l);
                            self.end();
                        }
                        _ => {
                            self.get(yes_l);
                            self.if_(VOID);
                            self.get(idx_l);
                            self.e(&[0xAD]);
                            self.i64c(TAG_INT32);
                            self.e(&[0x84]);
                            self.set(ans_l);
                            self.i32c(1);
                            self.set(stop_l);
                            self.end();
                        }
                    }
                }
            }
            _ => {}
        }
        if let Some(next_blk) = advance {
            self.blocks[self.cur].term = Term::Jump(Edge {
                to: next_blk,
                moves: vec![],
            });
            self.cur = next_blk;
            self.dead = false;
        } else {
            self.end();
        }
        self.get(idx_l);
        self.i32c(1);
        self.e(&[0x6A]);
        self.set(idx_l);
        if matches!(kind, 3 | 4 | 5 | 7) {
            self.get(stop_l);
            self.e(&[0x45]);
            self.blocks[self.cur].term = Term::If(
                Edge {
                    to: header,
                    moves: vec![],
                },
                Edge {
                    to: done,
                    moves: vec![],
                },
            );
        } else {
            self.blocks[self.cur].term = Term::Jump(Edge {
                to: header,
                moves: vec![],
            });
        }
        self.cur = done;
        self.dead = false;
        if kind == 0 || kind == 1 {
            self.get(all_num_l);
            self.if_(VOID);
            self.get(ans_l);
            self.call("h_each_pack");
            self.end();
        }
        self.ran_code(Some(above));
        self.st.homes.remove(&above);
        self.get(ans_l);
        let ans_v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        self.set_reg(i.a, ans_v);
        let mut ends = early;
        ends.push((self.st.clone(), self.cur, 0));
        self.blocks[self.cur].term = Term::Jump(Edge::default());
        self.cur = fallback;
        self.dead = false;
        self.st = before.clone();
        for r in i.a + 1..=i.a + 1 + i.b {
            let v = self.reg(r);
            self.spill(win + r as u32, v);
        }
        self.flush(i);
        self.push_frames(i.next);
        self.get(L_BASE);
        self.i32c((win + i.a as u32) as i32);
        self.e(&[0x6A]);
        self.i32c(i.b as i32);
        self.i32c(i32::from(kind));
        self.i32c(native as i32);
        self.call("h_each");
        self.after_call(i.a);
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
        true
    }
    /// Runs the approved `each` kinds over the pieces of a split without its array.
    #[allow(clippy::too_many_arguments)]
    fn each_split_fast(
        &mut self,
        i: &Ins,
        kind: u8,
        native: u32,
        this: V,
        text: V,
        sep: V,
        args: &[V],
        root_slot: Option<u32>,
        info: &EachCb<'_>,
    ) -> bool {
        let cb_in = args.first().copied().unwrap_or(self.undef);
        let arg2_in = args.get(1).copied().unwrap_or(self.undef);
        let mut seen = Vec::new();
        let cb_v = if info.virtual_cb.is_some() {
            cb_in
        } else {
            self.materialize(cb_in, &mut seen)
        };
        let arg2_v = self.materialize(arg2_in, &mut seen);
        for &(from, to) in &seen {
            if matches!(
                self.vals[from as usize].def,
                Def::Keys(_)
                    | Def::ForIn { .. }
                    | Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualRegExp { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            ) {
                replace_held(&mut self.st.regs, from, to);
                for f in &mut self.frames[1..] {
                    replace_held(&mut f.saved, from, to);
                }
            }
        }
        self.st.moved();
        let before = self.st.clone();
        let (cb_loc, arg2_loc) = (
            self.vals[cb_v as usize].local,
            self.vals[arg2_v as usize].local,
        );
        let (ok, cb_raw, cb_cell, glob, have_this) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        let (idx_l, next_l, res_l, yes_l, stop_l) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        let (cthis_l, ans_l, got_l) = (self.local(I64), self.local(I64), self.local(I64));
        let win = info.win;
        self.i32c(0);
        self.set(ok);
        self.each_cb_this(
            info.virtual_cb.is_some(),
            cb_v,
            cb_loc,
            info.multi,
            info.env,
            ok,
            cb_raw,
            cb_cell,
            arg2_v,
            arg2_loc,
            info.strict,
            info.arrow,
            info.nframes,
            info.cwin,
            info.g_max_regs,
            glob,
            have_this,
            cthis_l,
        );
        let (setup, fallback) = (self.new_block(), self.new_block());
        self.get(ok);
        self.blocks[self.cur].term = Term::If(
            Edge {
                to: setup,
                moves: vec![],
            },
            Edge {
                to: fallback,
                moves: vec![],
            },
        );
        self.cur = setup;
        self.dead = false;
        self.st = before.clone();
        if let Some((g_cb, _)) = info.virtual_cb {
            let g_cb = *g_cb;
            if self
                .cx
                .fun(g_cb)
                .body
                .consts
                .iter()
                .any(|c| c.is_gc_managed())
            {
                let m = self.cx.meta_of(g_cb);
                let env = self.cx.meta.fns[m].env;
                self.abs32(env);
                self.i32c(-1);
                self.e(&[0x46]);
                self.guard("closure of another function");
            }
        }
        // Keep the split text alive and the pieces from a dead register.
        self.spill(win + i.a as u32, sep);
        self.spill(win + i.a as u32 + 1, text);
        for r in i.a + 1..=i.a + 1 + i.b {
            if r == i.a + 1 {
                continue;
            }
            if info.virtual_cb.is_some() && r == i.a + 2 {
                continue;
            }
            let v = match r {
                r if r == i.a + 2 => cb_v,
                r if r == i.a + 3 => arg2_v,
                _ => self.reg(r),
            };
            self.spill(win + r as u32, v);
        }
        // The old split in the result register is dead; keep `flush` from making it real.
        self.set_reg(i.a, sep);
        self.flush(i);
        if info.virtual_cb.is_none() {
            self.spill(win + i.a as u32 + 2, cb_v);
        }
        if i.b >= 2 {
            self.spill(win + i.a as u32 + 3, arg2_v);
        }
        let after_flush = self.st.clone();
        let buf = self.cx.array_scratch();
        match kind {
            2 | 5 => self.i64c(Value::UNDEFINED.to_bits()),
            3 => self.i64c(Value::FALSE.to_bits()),
            4 => self.i64c(Value::TRUE.to_bits()),
            _ => self.i64c(Value::from_i32(-1).to_bits()),
        }
        self.set(ans_l);
        self.i32c(0);
        self.set(idx_l);
        self.tagged(text);
        self.tagged(sep);
        self.i32c(0);
        self.i32c(buf as i32);
        self.call("h_str_split_next");
        self.set(res_l);
        let first = self.new_block();
        let body = self.new_block();
        let done = self.new_block();
        self.get(res_l);
        self.i32c(0);
        self.e(&[0x48]);
        self.blocks[self.cur].term = Term::If(
            Edge {
                to: fallback,
                moves: vec![],
            },
            Edge {
                to: first,
                moves: vec![],
            },
        );
        self.cur = first;
        self.dead = false;
        self.push_frames(i.next);
        self.get(res_l);
        self.e(&[0x45]);
        self.blocks[self.cur].term = Term::If(
            Edge {
                to: done,
                moves: vec![],
            },
            Edge {
                to: body,
                moves: vec![],
            },
        );
        self.cur = body;
        self.dead = false;
        let piece = {
            self.i32c(buf as i32);
            self.load64(0);
            self.take(Rep::Tagged, T_STR)
        };
        let piece_loc = self.vals[piece as usize].local;
        self.i32c(buf as i32);
        self.load32(8);
        self.set(next_l);
        if let Some(r) = root_slot {
            self.spill(win + r, piece);
        }
        if let Some((g_cb, ups)) = info.virtual_cb {
            let g_cb = *g_cb;
            let this_v = {
                self.get(cthis_l);
                self.take(Rep::Tagged, T_ANY)
            };
            let mut cb_args: Vec<V> = Vec::with_capacity(info.params);
            for r in 0..info.params {
                self.push_each_arg(kind, r, ans_l, piece_loc, idx_l, 0);
                let v = self.take(Rep::Tagged, T_ANY);
                cb_args.push(v);
            }
            let ok = self
                .call_known_to_virtual(
                    i,
                    g_cb,
                    cb_v,
                    this_v,
                    &cb_args,
                    info.cwin,
                    false,
                    Some(i.a),
                    Some((*ups).clone()),
                )
                .expect("virtual callback inlines");
            assert!(ok, "virtual callback inlines");
            let rv = self.reg(i.a);
            self.tagged(rv);
            self.set(got_l);
        } else {
            self.get(L_BASE);
            self.i32c(info.cwin as i32);
            self.e(&[0x6A]);
            self.get(L_DEPTH);
            self.i32c(info.nframes as i32);
            self.e(&[0x6A]);
            self.get(cb_raw);
            self.get(cthis_l);
            for r in 0..info.params {
                self.push_each_arg(kind, r, ans_l, piece_loc, idx_l, 0);
            }
            *self
                .made
                .entry(format!("call {}[{}]", info.name, i.pc))
                .or_default() += 1;
            self.op1(0x10, HELPERS.len() as u32 + info.index as u32);
            self.set(got_l);
            self.get(got_l);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            let stub = self.stub(Stub::Unwind);
            self.leave_if(stub);
        }
        self.i32c(0);
        self.set(stop_l);
        if kind != 2 {
            self.i32c(0);
            self.set(yes_l);
            self.get(got_l);
            self.i64c(Value::TRUE.to_bits());
            self.e(&[0x51]);
            self.if_(VOID);
            self.i32c(1);
            self.set(yes_l);
            self.else_();
            self.get(got_l);
            self.i64c(Value::FALSE.to_bits());
            self.e(&[0x51]);
            self.get(got_l);
            self.i64c(Value::NULL.to_bits());
            self.e(&[0x51, 0x72]);
            self.get(got_l);
            self.i64c(Value::UNDEFINED.to_bits());
            self.e(&[0x51, 0x72]);
            self.e(&[0x45]);
            self.if_(VOID);
            self.get(got_l);
            self.i64c(TAG_INT32);
            self.e(&[0x5A]);
            self.if_(VOID);
            self.get(got_l);
            self.e(&[0xA7, 0x45, 0x45]);
            self.set(yes_l);
            self.else_();
            self.get(got_l);
            self.i64c(47);
            self.e(&[0x88, 0xA7]);
            self.i32c(0x1FFFA);
            self.e(&[0x46]);
            self.if_(VOID);
            self.i32c(1);
            self.set(yes_l);
            self.else_();
            self.get(got_l);
            self.call("h_truthy");
            self.set(yes_l);
            self.end();
            self.end();
            self.end();
            self.end();
            match kind {
                3 => {
                    self.get(yes_l);
                    self.if_(VOID);
                    self.i64c(Value::TRUE.to_bits());
                    self.set(ans_l);
                    self.i32c(1);
                    self.set(stop_l);
                    self.end();
                }
                4 => {
                    self.get(yes_l);
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.i64c(Value::FALSE.to_bits());
                    self.set(ans_l);
                    self.i32c(1);
                    self.set(stop_l);
                    self.end();
                }
                5 => {
                    self.get(yes_l);
                    self.if_(VOID);
                    self.get(piece_loc);
                    self.set(ans_l);
                    self.i32c(1);
                    self.set(stop_l);
                    self.end();
                }
                7 => {
                    self.get(yes_l);
                    self.if_(VOID);
                    self.get(idx_l);
                    self.e(&[0xAD]);
                    self.i64c(TAG_INT32);
                    self.e(&[0x84]);
                    self.set(ans_l);
                    self.i32c(1);
                    self.set(stop_l);
                    self.end();
                }
                _ => {}
            }
        }
        let advance = self.new_block();
        self.get(stop_l);
        self.e(&[0x45]);
        self.blocks[self.cur].term = Term::If(
            Edge {
                to: advance,
                moves: vec![],
            },
            Edge {
                to: done,
                moves: vec![],
            },
        );
        self.cur = advance;
        self.dead = false;
        self.get(idx_l);
        self.i32c(1);
        self.e(&[0x6A]);
        self.set(idx_l);
        self.tagged(text);
        self.tagged(sep);
        self.get(next_l);
        self.i32c(buf as i32);
        self.call("h_str_split_next");
        self.i32c(1);
        self.e(&[0x46]);
        self.blocks[self.cur].term = Term::If(
            Edge {
                to: body,
                moves: vec![],
            },
            Edge {
                to: done,
                moves: vec![],
            },
        );
        self.cur = done;
        self.dead = false;
        self.st = after_flush;
        self.ran_code(Some(info.above));
        self.st.homes.remove(&info.above);
        if let Some(r) = root_slot {
            self.st.homes.remove(&(win + r));
        }
        self.get(ans_l);
        let ans_v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        self.set_reg(i.a, ans_v);
        let mut ends = Vec::new();
        ends.push((self.st.clone(), self.cur, 0));
        self.blocks[self.cur].term = Term::Jump(Edge::default());
        self.cur = fallback;
        self.dead = false;
        self.st = before.clone();
        let arr_v = self.make_real(this);
        let cb_real = self.make_real(cb_v);
        self.set_reg(i.a, arr_v);
        for r in i.a + 1..=i.a + 1 + i.b {
            let v = match r {
                r if r == i.a + 1 => arr_v,
                r if r == i.a + 2 => cb_real,
                r if r == i.a + 3 => arg2_v,
                _ => self.reg(r),
            };
            self.spill(win + r as u32, v);
        }
        self.flush(i);
        self.push_frames(i.next);
        self.get(L_BASE);
        self.i32c((win + i.a as u32) as i32);
        self.e(&[0x6A]);
        self.i32c(i.b as i32);
        self.i32c(i32::from(kind));
        self.i32c(native as i32);
        self.call("h_each");
        self.after_call(i.a);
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
        true
    }
    /// Copies `n` registers from `start` into the shared scratch, for a spread helper.
    fn spread_args(&mut self, start: usize, n: usize) -> u32 {
        let buf = if n == 0 { 0 } else { self.cx.array_scratch() };
        for k in 0..n {
            let v = self.reg(start + k);
            self.i32c(buf as i32);
            self.tagged(v);
            self.store64(8 * k as u32);
        }
        buf
    }
    /// Materializes lazy objects in these registers so each is one array.
    fn real_elems(&mut self, from: usize, n: usize) -> Box<[V]> {
        let mut elems = Vec::with_capacity(n);
        for r in from..from + n {
            let v = self.reg(r);
            let v = if matches!(
                self.vals[v as usize].def,
                Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualRegExp { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
                    | Def::Keys(_)
                    | Def::ForIn { .. }
            ) {
                self.make_real(v)
            } else {
                v
            };
            elems.push(v);
        }
        elems.into_boxed_slice()
    }
    /// Materializes a value once, so repeated uses share one array or string.
    fn materialize(&mut self, v: V, seen: &mut Vec<(V, V)>) -> V {
        if let Some(&(_, w)) = seen.iter().find(|&&(x, _)| x == v) {
            return w;
        }
        let ty = match &self.vals[v as usize].def {
            Def::Keys(_)
            | Def::ForIn { .. }
            | Def::VirtualArray(..)
            | Def::VirtualSplit { .. }
            | Def::VirtualObj { .. }
            | Def::VirtualRegExp { .. }
            | Def::VirtualClosure { .. }
            | Def::VirtualBoundFn { .. } => T_OBJ,
            Def::TypeOf(_) => T_STR,
            _ => self.ty(v),
        };
        self.tagged(v);
        let w = self.take(Rep::Tagged, ty);
        seen.push((v, w));
        w
    }
    /// Checks that a direct callback call stays within the depth and register limits.
    fn depth_and_regs_ok(&mut self, ok: u32, nframes: usize, cwin: u32, g_max_regs: u16) {
        self.get(L_DEPTH);
        self.i32c(nframes as i32);
        self.e(&[0x6A]);
        self.i32c(DEPTH_LIMIT as i32);
        self.e(&[0x49]);
        self.get(L_BASE);
        self.i32c((cwin + u32::from(g_max_regs) + 300) as i32);
        self.e(&[0x6A]);
        self.i32c(REGS_CAP as i32);
        self.e(&[0x49, 0x71]);
        self.get(L_BASE);
        self.i32c(cwin as i32);
        self.e(&[0x6A]);
        self.i32c((REGS_CAP - super::driver::REGS_SLACK) as i32);
        self.e(&[0x49, 0x71]);
        self.if_(VOID);
        self.i32c(1);
        self.set(ok);
        self.end();
    }
    /// Pushes argument `r` of an `each` callback call.
    fn push_each_arg(&mut self, kind: u8, r: usize, ans_l: u32, elem_l: u32, idx_l: u32, arr: u32) {
        if kind == 6 {
            match r {
                0 => return self.get(ans_l),
                1 => return self.get(elem_l),
                2 => {
                    self.get(idx_l);
                    self.e(&[0xAD]);
                    self.i64c(TAG_INT32);
                    self.e(&[0x84]);
                    return;
                }
                3 => return self.get(arr),
                _ => return self.i64c(Value::UNDEFINED.to_bits()),
            }
        }
        match r {
            0 => self.get(elem_l),
            1 => {
                self.get(idx_l);
                self.e(&[0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
            }
            2 => self.get(arr),
            _ => self.i64c(Value::UNDEFINED.to_bits()),
        }
    }
    /// Makes the array for a rest parameter.
    fn rest(&mut self, i: &Ins) {
        let (win, first) = (self.win(), i.payload as usize);
        let Some(given) = self.frames.last().and_then(|f| f.given) else {
            return;
        };
        for r in first + 1..=i.kept {
            if !self.frames.last().is_some_and(|f| f.code.captured.has(r)) {
                let v = self.reg(r);
                self.spill(win + r as u32, v);
            }
        }
        if self.cx.opt.alloc
            && self.cx.opt.facts
            && self.frames.len() > 1
            && let Some(argc) = self.cint(given)
            && argc >= 0
        {
            let count = (argc as usize).saturating_sub(first);
            if count <= 8 {
                let mut elems: Vec<V> = Vec::with_capacity(count);
                for k in 0..count {
                    let r = first + 1 + k;
                    let v = if r <= i.kept {
                        self.reg(r)
                    } else {
                        let p = self.p();
                        self.get(p);
                        self.load64(8 * (win + r as u32));
                        self.take(Rep::Tagged, T_ANY)
                    };
                    let v = if described(&self.vals[v as usize].def) {
                        self.make_real(v)
                    } else {
                        v
                    };
                    elems.push(v);
                }
                let cell = if count == 0 {
                    0
                } else {
                    self.cx.array_scratch()
                };
                let v = self.lazy(T_OBJ, Def::VirtualArray(elems.into_boxed_slice(), cell));
                let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                self.st.maps.insert(v, vec![(5, meta)]);
                self.set_reg(i.bx & 255, v);
                return;
            }
        }
        let n = self.local(I32);
        self.get(L_BASE);
        self.i32c((win as usize + 1 + first) as i32);
        self.e(&[0x6A]);
        self.push(given, Rep::Int);
        self.i32c(first as i32);
        self.e(&[0x6B]);
        self.tee(n);
        self.i32c(0);
        self.get(n);
        self.i32c(0);
        self.e(&[0x4A, 0x1B]);
        self.call("h_array");
        let v = self.take(Rep::Tagged, T_OBJ);
        self.st.moved();
        if self.cx.opt.facts {
            let array = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
            self.st.maps.insert(v, vec![(5, array)]);
        }
        self.set_reg(i.bx & 255, v);
    }
    /// Reads `arguments[i]`. The object for `arguments` never exists here. What needs one goes on
    /// in the interpreter.
    fn argument(&mut self, i: &Ins, site: &Site) {
        let win = self.win();
        let Some(given) = self.frames.last().and_then(|f| f.given) else {
            return;
        };
        let constant = i.payload & engine::ARGUMENT_CONSTANT != 0;
        let is_rest = i.payload & engine::ARGUMENT_REST != 0;
        let leading = if is_rest {
            ((i.payload >> 23) & 0xFF) as usize
        } else {
            0
        };
        if is_rest && (site.r & (R_OUT | R_GENERAL) != 0 || (!constant && site.b != T_INT)) {
            return self.slow_op(i);
        }
        if site.r & R_GENERAL != 0 || (!constant && site.b != T_INT) {
            return self.bail("instruction left to the interpreter");
        }
        if is_rest {
            let list = self.reg(i.bx >> 8);
            if self.ty(list) != T_UNDEF {
                self.tagged(list);
                self.i64c(Value::UNDEFINED.to_bits());
                self.e(&[0x52]);
                self.guard("arguments object");
                if self.dead {
                    return;
                }
            }
        }
        let at = if constant {
            self.konst(Value::from_i32((i.payload & 0xFFFF) as i32).to_bits())
        } else {
            let at = self.reg((i.payload & 255) as usize);
            self.int(at)
        };
        if self.dead {
            return;
        }
        let known = self.cint(at).and_then(|at| usize::try_from(at).ok());
        if let (Some(at), Some(n)) = (known, self.cint(given))
            && at < (n as usize).saturating_sub(leading)
        {
            let v = self.reg(1 + leading + at);
            return self.set_reg(i.bx & 255, v);
        }
        let in_memory =
            |b: &Self, r: usize| b.frames.last().is_some_and(|f| f.code.captured.has(r));
        let direct = known
            .map(|at| 1 + leading + at)
            .filter(|&r| r <= i.kept && !in_memory(self, r));
        if known.is_none()
            && site.r & R_OUT == 0
            && let Some(n) = self.cint(given).and_then(|n| usize::try_from(n).ok())
        {
            let avail = n.saturating_sub(leading);
            if avail > 0
                && avail <= 8
                && (0..avail).all(|k| {
                    let r = 1 + leading + k;
                    r <= i.kept && !in_memory(self, r)
                })
            {
                self.push(at, Rep::Int);
                self.i32c(avail as i32);
                self.e(&[0x4F]);
                self.guard("no such argument");
                if self.dead {
                    return;
                }
                let regs: Vec<V> = (0..avail).map(|k| self.st.regs[1 + leading + k]).collect();
                let all_int = regs.iter().all(|&v| self.ty(v) == T_INT);
                let v = if all_int {
                    self.push(regs[0], Rep::Int);
                    for (k, &rv) in regs.iter().enumerate().skip(1) {
                        let cur = self.take(Rep::Int, T_INT);
                        self.push(rv, Rep::Int);
                        self.push(cur, Rep::Int);
                        self.push(at, Rep::Int);
                        self.i32c(k as i32);
                        self.e(&[0x46, 0x1B]);
                    }
                    self.take(Rep::Int, T_INT)
                } else {
                    let mut ty = 0u16;
                    for &rv in &regs {
                        ty |= self.ty(rv);
                    }
                    self.tagged(regs[0]);
                    for (k, &rv) in regs.iter().enumerate().skip(1) {
                        let cur = self.take(Rep::Tagged, ty);
                        self.tagged(rv);
                        self.tagged(cur);
                        self.push(at, Rep::Int);
                        self.i32c(k as i32);
                        self.e(&[0x46, 0x1B]);
                    }
                    self.take(Rep::Tagged, ty & !T_EMPTY)
                };
                return self.set_reg(i.bx & 255, v);
            }
        }
        if known.is_none() {
            // Which of them it is only shows when this runs, so all have to be in memory.
            let upper = self
                .cint(given)
                .and_then(|n| usize::try_from(n).ok())
                .map_or(i.kept, |n| i.kept.min(n));
            for r in (1 + leading..=upper)
                .filter(|&r| !in_memory(self, r))
                .collect::<Vec<_>>()
            {
                let v = self.st.regs[r];
                self.spill(win + r as u32, v);
            }
        }
        let avail = if leading == 0 {
            given
        } else {
            let n = self.local(I32);
            self.push(given, Rep::Int);
            self.i32c(leading as i32);
            self.e(&[0x6B]);
            self.tee(n);
            self.i32c(0);
            self.get(n);
            self.i32c(0);
            self.e(&[0x4A, 0x1B]);
            self.take(Rep::Int, T_INT)
        };
        let p = self.p();
        let load = |b: &mut Self| {
            if let Some(r) = direct {
                let v = b.st.regs[r];
                return b.tagged(v);
            }
            b.get(p);
            b.push(at, Rep::Int);
            b.e(&[0x41, 3, 0x74, 0x6A]);
            b.load64(8 * (win + 1 + leading as u32));
        };
        self.push(at, Rep::Int);
        self.push(avail, Rep::Int);
        let v = if site.r & R_OUT == 0 {
            self.e(&[0x4F]);
            self.guard("no such argument");
            load(self);
            self.take(Rep::Tagged, T_ANY & !T_EMPTY)
        } else {
            self.e(&[0x49]);
            self.if_(I64);
            load(self);
            self.else_();
            self.call("h_no_argument");
            self.end();
            let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
            self.tagged(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("argument needs the interpreter");
            v
        };
        self.set_reg(i.bx & 255, v);
    }
    /// Names a helper's answer: 1, 0, or -1 for "ask the interpreter".
    pub(super) fn maybe_bool(&mut self, d: usize, why: &'static str) {
        let n = self.local(I32);
        self.tee(n);
        self.i32c(0);
        self.e(&[0x48]);
        self.guard(why);
        self.get(n);
        let v = self.take(Rep::Bool, T_BOOL);
        self.set_reg(d, v);
    }
    /// Reads the character at `at` of flat ASCII `s` into `out`; others call `fallback`.
    pub(super) fn char_at_flat(&mut self, s: V, at: V, out: u32, fallback: &str) {
        let abs = self.cx.abs;
        let id = self.local(I32);
        self.tagged(s);
        self.e(&[0xA7]);
        self.set(id);
        self.push(at, Rep::Int);
        self.i32c(0);
        self.e(&[0x4E]);
        self.if_(VOID);
        self.get(id);
        self.i32c(129);
        self.e(&[0x49]);
        self.if_(VOID);
        self.push(at, Rep::Int);
        self.e(&[0x45]);
        self.get(id);
        self.i32c(0);
        self.e(&[0x47, 0x71]);
        self.if_(VOID);
        self.tagged(s);
        self.set(out);
        self.end();
        self.else_();
        let (slot, tag) = (self.local(I32), self.local(I32));
        self.abs32(abs.strings);
        self.get(id);
        self.i32c(128);
        self.e(&[0x6B]);
        self.i32c(abs.string_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(slot);
        self.load8(abs.string_tag);
        self.set(tag);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_short));
        self.e(&[0x46]);
        self.if_(VOID);
        self.push(at, Rep::Int);
        self.get(slot);
        self.load8(abs.string_short_len);
        self.e(&[0x41, 4, 0x76, 0x49]);
        self.if_(VOID);
        self.get(slot);
        self.push(at, Rep::Int);
        self.e(&[0x6A]);
        self.load8(abs.string_short_bytes);
        self.e(&[0xAD]);
        self.i64c(TAG_STRING + 1);
        self.e(&[0x7C]);
        self.set(out);
        self.end();
        self.else_();
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_long));
        self.e(&[0x46]);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_latin1));
        self.e(&[0x46, 0x72]);
        self.if_(VOID);
        self.push(at, Rep::Int);
        self.get(slot);
        self.load32(abs.string_len);
        self.e(&[0x49]);
        self.if_(VOID);
        let b = self.local(I32);
        self.get(slot);
        self.load32(abs.string_ptr);
        self.push(at, Rep::Int);
        self.e(&[0x6A]);
        self.load8(0);
        self.set(b);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_latin1));
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(b);
        self.i32c(128);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(b);
        self.e(&[0xAD]);
        self.i64c(TAG_STRING + 1);
        self.e(&[0x7C]);
        self.set(out);
        self.else_();
        if self.improve {
            self.spoiled();
        }
        self.tagged(s);
        self.push(at, Rep::Int);
        self.call(fallback);
        self.set(out);
        self.end();
        self.else_();
        self.get(b);
        self.e(&[0xAD]);
        self.i64c(TAG_STRING + 1);
        self.e(&[0x7C]);
        self.set(out);
        self.end();
        self.end();
        self.else_();
        if self.improve {
            self.spoiled();
        }
        self.tagged(s);
        self.push(at, Rep::Int);
        self.call(fallback);
        self.set(out);
        self.end();
        self.end();
        self.end();
        self.end();
    }
    /// Pushes whether the `f64` `x` is finite, or is NaN when `finite` is false.
    fn finite_test(&mut self, x: V, finite: bool) {
        self.push(x, Rep::F64);
        self.push(x, Rep::F64);
        if finite {
            self.e(&[0xA1, 0x44, 0, 0, 0, 0, 0, 0, 0, 0, 0x61]);
        } else {
            self.e(&[0x62]);
        }
    }
    /// `Number.isFinite(x)` or `Number.isNaN(x)`: values that are not numbers give false.
    fn number_test(&mut self, i: &Ins, a0: V, finite: bool) {
        let t = self.ty(a0);
        if t == T_INT {
            let v = self.konst(if finite { Value::TRUE } else { Value::FALSE }.to_bits());
            return self.set_reg(i.a, v);
        }
        if t & T_NUM == 0 {
            let v = self.konst(Value::FALSE.to_bits());
            return self.set_reg(i.a, v);
        }
        if t & !T_NUM == 0 {
            let x = self.number(a0);
            if self.dead {
                return;
            }
            self.finite_test(x, finite);
            let v = self.take(Rep::Bool, T_BOOL);
            return self.set_reg(i.a, v);
        }
        let out = self.local(I32);
        self.i32c(0);
        self.set(out);
        self.tagged(a0);
        self.i64c(0x0001_0000_0000_0000);
        self.e(&[0x7C]);
        self.i64c(0xFFFA_0000_0000_0000);
        self.e(&[0x5A]);
        self.if_(VOID);
        self.else_();
        self.tagged(a0);
        self.i64c(TAG_INT32);
        self.e(&[0x5A]);
        self.if_(VOID);
        self.i32c(if finite { 1 } else { 0 });
        self.set(out);
        self.else_();
        self.tagged(a0);
        self.e(&[0xBF]);
        self.tagged(a0);
        self.e(&[0xBF]);
        if finite {
            self.e(&[0xA1, 0x44, 0, 0, 0, 0, 0, 0, 0, 0, 0x61]);
        } else {
            self.e(&[0x62]);
        }
        self.set(out);
        self.end();
        self.end();
        self.get(out);
        let v = self.take(Rep::Bool, T_BOOL);
        self.set_reg(i.a, v);
    }

    // ------------------------------------------------------------ extended instructions
    /// Folds three or more `Math.min` or `Math.max` arguments left to right.
    fn math_many(&mut self, i: &Ins, op: MathOp, args: &[V]) {
        let min = op == MathOp::Min;
        if args.iter().all(|&a| self.ty(a) == T_INT) {
            let mut acc = self.int(args[0]);
            for &a in &args[1..] {
                let rhs = self.int(a);
                self.push(acc, Rep::Int);
                self.push(rhs, Rep::Int);
                self.push(acc, Rep::Int);
                self.push(rhs, Rep::Int);
                self.e(&[if min { 0x48 } else { 0x4A }, 0x1B]);
                acc = self.take(Rep::Int, T_INT);
            }
            self.set_reg(i.a, acc);
            return;
        }
        let mut vals = Vec::with_capacity(args.len());
        for &a in args {
            let x = self.number(a);
            if self.dead {
                return;
            }
            vals.push(x);
        }
        let mut acc = vals[0];
        for &x in &vals[1..] {
            self.push(acc, Rep::F64);
            self.push(x, Rep::F64);
            self.e(&[if min { 0xA4 } else { 0xA5 }]);
            acc = self.take(Rep::F64, T_NUM);
        }
        self.set_reg(i.a, acc);
    }
    fn math(&mut self, i: &Ins, op: MathOp, a: V, b: V) {
        let ints = self.ty(a) == T_INT;
        if op == MathOp::Imul {
            let (a, b) = (self.bit_operand(a, 0), self.bit_operand(b, 0));
            if self.dead {
                return;
            }
            self.push(a, Rep::Int);
            self.push(b, Rep::Int);
            self.e(&[0x6C]);
            let v = self.take(Rep::Int, T_INT);
            return self.set_reg(i.a, v);
        }
        if ints && op == MathOp::Abs {
            self.push(a, Rep::Int);
            self.i32c(i32::MIN);
            self.e(&[0x46]);
            self.guard("abs of min integer");
            let mask = self.local(I32);
            self.push(a, Rep::Int);
            self.i32c(31);
            self.e(&[0x75]);
            self.tee(mask);
            self.push(a, Rep::Int);
            self.e(&[0x6A]);
            self.get(mask);
            self.e(&[0x73]);
            let v = self.take(Rep::Int, T_INT);
            return self.set_reg(i.a, v);
        }
        if ints
            && matches!(
                op,
                MathOp::Floor | MathOp::Ceil | MathOp::Trunc | MathOp::Round
            )
        {
            return self.set_reg(i.a, a);
        }
        if op == MathOp::Clz32 {
            let a = self.bit_operand(a, 0);
            if self.dead {
                return;
            }
            self.push(a, Rep::Int);
            self.e(&[0x67]);
            let v = self.take(Rep::Int, T_INT);
            return self.set_reg(i.a, v);
        }
        if op == MathOp::Round {
            let a = self.number(a);
            if self.dead {
                return;
            }
            let (x, t) = (self.local(F64), self.local(F64));
            self.push(a, Rep::F64);
            self.tee(x);
            self.e(&[0x9B]);
            self.tee(t);
            self.get(t);
            self.e(&[0x44]);
            self.e(&1.0f64.to_le_bytes());
            self.e(&[0xA1]);
            self.get(t);
            self.get(x);
            self.e(&[0xA1, 0x44]);
            self.e(&0.5f64.to_le_bytes());
            self.e(&[0x65, 0x1B]);
            let v = self.take(Rep::F64, T_NUM);
            return self.set_reg(i.a, v);
        }
        if op == MathOp::Fround {
            let a = self.number(a);
            if self.dead {
                return;
            }
            self.push(a, Rep::F64);
            self.e(&[0xB6, 0xBB]);
            let v = self.take(Rep::F64, T_NUM);
            return self.set_reg(i.a, v);
        }
        if op == MathOp::Sign {
            if ints {
                self.push(a, Rep::Int);
                self.i32c(0);
                self.e(&[0x4A]);
                self.push(a, Rep::Int);
                self.i32c(0);
                self.e(&[0x48, 0x6B]);
                let v = self.take(Rep::Int, T_INT);
                return self.set_reg(i.a, v);
            }
            let a = self.number(a);
            if self.dead {
                return;
            }
            let (x, out) = (self.local(F64), self.local(F64));
            self.push(a, Rep::F64);
            self.set(x);
            self.get(x);
            self.e(&[0x44]);
            self.e(&0.0f64.to_le_bytes());
            self.e(&[0x64]);
            self.if_(VOID);
            self.e(&[0x44]);
            self.e(&1.0f64.to_le_bytes());
            self.set(out);
            self.else_();
            self.get(x);
            self.e(&[0x44]);
            self.e(&0.0f64.to_le_bytes());
            self.e(&[0x63]);
            self.if_(VOID);
            self.e(&[0x44]);
            self.e(&(-1.0f64).to_le_bytes());
            self.set(out);
            self.else_();
            self.get(x);
            self.set(out);
            self.end();
            self.end();
            self.get(out);
            let v = self.take(Rep::F64, T_NUM);
            return self.set_reg(i.a, v);
        }
        if ints && self.ty(b) == T_INT && matches!(op, MathOp::Max | MathOp::Min) {
            for v in [a, b, a, b] {
                self.push(v, Rep::Int);
            }
            self.e(&[if op == MathOp::Max { 0x4A } else { 0x48 }, 0x1B]);
            let v = self.take(Rep::Int, T_INT);
            return self.set_reg(i.a, v);
        }
        let a = self.number(a);
        if self.dead {
            return;
        }
        let b = match op {
            MathOp::Max | MathOp::Min => self.number(b),
            _ => a,
        };
        if self.dead {
            return;
        }
        self.push(a, Rep::F64);
        if matches!(op, MathOp::Max | MathOp::Min | MathOp::IsNan) {
            self.push(b, Rep::F64);
        }
        self.e(&[match op {
            MathOp::Floor => 0x9C,
            MathOp::Ceil => 0x9B,
            MathOp::Trunc => 0x9D,
            MathOp::Abs => 0x99,
            MathOp::Sqrt => 0x9F,
            MathOp::Max => 0xA5,
            MathOp::Min => 0xA4,
            MathOp::IsNan => 0x62,
            MathOp::Imul => 0x6C,
            MathOp::Round | MathOp::Fround | MathOp::Clz32 | MathOp::Sign => 0,
        }]);
        let v = if op == MathOp::IsNan {
            self.take(Rep::Bool, T_BOOL)
        } else {
            self.take(Rep::F64, T_NUM)
        };
        self.set_reg(i.a, v);
    }
    /// Remembers loops whose code this helper runs, so their back edges check the heap.
    fn mark_impure_loop(&mut self) {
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
    /// Pushes whether the array iteration prototypes are still unchanged.
    fn array_iter_intact(&mut self) {
        let abs = self.cx.abs;
        self.i32c(0);
        self.load64(abs.proto_epoch);
        self.i32c(0);
        self.load64(abs.array_iter_epoch);
        self.e(&[0x51]);
    }
    /// Pushes whether `v` is a negative Map or Set cursor: negative i32 or negative f64.
    fn cursor_negative(&mut self, v: V) {
        let t = self.ty(v);
        if t == T_INT {
            if self.vals[v as usize].rep == Rep::Int {
                self.push(v, Rep::Int);
            } else {
                self.tagged(v);
                self.e(&[0xA7]);
            }
            self.i32c(0);
            self.e(&[0x48]);
            return;
        }
        if t == T_F64 {
            self.push(v, Rep::F64);
            self.e(&[0x44]);
            self.e(&0.0f64.to_le_bytes());
            self.e(&[0x63]);
            return;
        }
        // Raw bits: negative i32 payload, or negative f64 below the tag range.
        let raw = self.local(I64);
        self.tagged(v);
        self.tee(raw);
        self.i64c(0xFFFF_0000_8000_0000);
        self.e(&[0x5A]);
        self.get(raw);
        self.i64c(TAG_SPECIAL);
        self.e(&[0x54]);
        self.get(raw);
        self.i64c(0);
        self.e(&[0x53]);
        self.e(&[0x71, 0x72]);
    }
    /// Jumps to the call of `next` when the iterator is an object and `next` is a page closure.
    fn iter_step_closure_noop(
        &mut self,
        i: &Ins,
        pos_v: V,
        next_v: V,
        pending: &mut Waiting,
        headers: &Headers,
        rank: usize,
    ) -> bool {
        if self.ty(pos_v) & T_OBJ == 0 || self.ty(next_v) & T_OBJ == 0 {
            return false;
        }
        if matches!(
            self.vals[next_v as usize].def,
            Def::Keys(_)
                | Def::ForIn { .. }
                | Def::VirtualArray(..)
                | Def::VirtualSplit { .. }
                | Def::VirtualObj { .. }
                | Def::VirtualRegExp { .. }
                | Def::VirtualMatchCap { .. }
        ) {
            return false;
        }
        let kind = ObjectKind::Closure.as_u8();
        let virtual_next = matches!(
            self.vals[next_v as usize].def,
            Def::VirtualClosure { .. } | Def::VirtualBoundFn { .. }
        );
        let virtual_pos = matches!(
            self.vals[pos_v as usize].def,
            Def::Keys(_)
                | Def::ForIn { .. }
                | Def::VirtualArray(..)
                | Def::VirtualSplit { .. }
                | Def::VirtualObj { .. }
                | Def::VirtualRegExp { .. }
                | Def::VirtualClosure { .. }
                | Def::VirtualBoundFn { .. }
        );
        let mut closure = virtual_next;
        if !closure && let Some(ms) = self.st.maps.get(&next_v) {
            closure = !ms.is_empty() && ms.iter().all(|m| meta_kind(*m) == u32::from(kind));
        }
        if self.ty(pos_v) == T_OBJ && self.ty(next_v) == T_OBJ && closure {
            self.go(i.next, pending, headers, rank);
            self.dead = true;
            return true;
        }
        let before = self.st.clone();
        let pc = i.pc;
        let edge = |to: usize| Edge { to, moves: vec![] };
        let slow = self.new_block();
        if self.ty(pos_v) != T_OBJ && !virtual_pos {
            self.tag_is(pos_v, 0xFFFD);
            let ok = self.new_block();
            self.blocks[self.cur].term = Term::If(edge(ok), edge(slow));
            self.cur = ok;
            self.st = before.clone();
            self.dead = false;
            self.pc = pc;
        }
        if self.ty(next_v) != T_OBJ && !virtual_next {
            self.tag_is(next_v, 0xFFFD);
            let ok = self.new_block();
            self.blocks[self.cur].term = Term::If(edge(ok), edge(slow));
            self.cur = ok;
            self.st = before.clone();
            self.dead = false;
            self.pc = pc;
        }
        if !closure {
            let a = self.addr(next_v);
            self.get(a);
            self.load8(26);
            self.i32c(i32::from(kind));
            self.e(&[0x46]);
            let ok = self.new_block();
            self.blocks[self.cur].term = Term::If(edge(ok), edge(slow));
            self.cur = ok;
            self.st = before.clone();
            self.dead = false;
            self.pc = pc;
        }
        self.go(i.next, pending, headers, rank);
        self.dead = true;
        self.cur = slow;
        self.st = before;
        self.dead = false;
        self.pc = pc;
        self.fork_slow(i, pending, headers, rank);
        self.dead = true;
        true
    }
    /// Pushes whether the RegExp prototype epoch still matches the stock one.
    fn regexp_proto_intact(&mut self) {
        let abs = self.cx.abs;
        self.i32c(0);
        self.load64(abs.proto_epoch);
        self.i32c(0);
        self.load64(abs.regexp_proto_epoch);
        self.e(&[0x51]);
    }
    /// Pushes whether the Array species epoch still matches the stock one.
    fn array_species_intact(&mut self) {
        let abs = self.cx.abs;
        self.i32c(0);
        self.load64(abs.proto_epoch);
        self.i32c(0);
        self.load64(abs.array_species_epoch);
        self.e(&[0x51]);
    }
    /// Charges `work` regex work units against finite VM fuel, like `w_regexp_test`.
    fn charge_regex(&mut self, work: u32) {
        let abs = self.cx.abs;
        let fuel = self.local(I64);
        self.i32c(0);
        self.load64(abs.fuel);
        self.tee(fuel);
        self.i64c(u64::MAX);
        self.e(&[0x52]);
        self.if_(VOID);
        self.i32c(0);
        self.get(fuel);
        self.i32c(0);
        self.load64(abs.regex_work_rem);
        self.get(work);
        self.e(&[0x7C, 0x42, 1, 0x88, 0x7D]);
        self.store64(abs.fuel);
        self.i32c(0);
        self.i32c(0);
        self.load64(abs.regex_work_rem);
        self.get(work);
        self.e(&[0x7C, 0x42, 1, 0x83]);
        self.store64(abs.regex_work_rem);
        self.end();
    }
    /// Rejects with `rejected = 1` after charging `work` regex units.
    fn regexp_reject(&mut self, rejected: u32, work: u32) {
        self.charge_regex(work);
        self.i32c(1);
        self.set(rejected);
    }
    /// Rejects when the ASCII first byte `b` has no bit in the patterns masks.
    fn regexp_reject_first_byte(&mut self, b: u32, lo: u64, hi: u64, rejected: u32, one: u32) {
        self.get(b);
        self.i32c(64);
        self.e(&[0x49]);
        self.if_(I64);
        self.i64c(lo);
        self.else_();
        self.i64c(hi);
        self.end();
        self.get(b);
        self.i32c(63);
        self.e(&[0x71, 0xAD, 0x88, 0x42, 1, 0x83, 0x50]);
        self.if_(VOID);
        self.regexp_reject(rejected, one);
        self.end();
    }
    /// Calls `h_regexp_test_lit` for the literal into `out`.
    fn regexp_helper_test_lit(&mut self, a0: V, cl: u32, pat: u16, flags: u16, out: u32) {
        self.get(cl);
        self.i32c(i32::from(pat));
        self.i32c(i32::from(flags));
        self.tagged(a0);
        self.call("h_regexp_test_lit");
        self.set(out);
    }
    /// Sets `rejected` when compile-time masks prove the test false after charging fuel.
    fn regexp_test_reject(&mut self, a0: V, min_len: u32, lo: u64, hi: u64, rejected: u32) {
        let abs = self.cx.abs;
        let one = self.local(I64);
        self.i64c(1);
        self.set(one);
        let sid = self.local(I32);
        self.tagged(a0);
        self.e(&[0xA7]);
        self.set(sid);
        self.regexp_proto_intact();
        self.if_(VOID);
        self.get(sid);
        self.i32c(129);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(sid);
        self.e(&[0x45]);
        self.if_(VOID);
        if min_len > 0 {
            self.regexp_reject(rejected, one);
        }
        self.else_();
        if min_len > 1 {
            self.regexp_reject(rejected, one);
        } else {
            let b = self.local(I32);
            self.get(sid);
            self.i32c(1);
            self.e(&[0x6B]);
            self.set(b);
            self.regexp_reject_first_byte(b, lo, hi, rejected, one);
        }
        self.end();
        self.else_();
        let (slot, tag, ptr, len) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        self.i32c(0);
        self.load32(abs.strings);
        self.get(sid);
        self.i32c(128);
        self.e(&[0x6B]);
        self.i32c(abs.string_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(slot);
        self.load8(abs.string_tag);
        self.tee(tag);
        self.i32c(i32::from(abs.string_tag_short));
        self.e(&[0x46]);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_long));
        self.e(&[0x46, 0x72]);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_latin1));
        self.e(&[0x46, 0x72]);
        self.if_(VOID);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_short));
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(slot);
        self.i32c(abs.string_short_bytes as i32);
        self.e(&[0x6A]);
        self.set(ptr);
        self.get(slot);
        self.load8(abs.string_short_len);
        self.e(&[0x41, 4, 0x76]);
        self.set(len);
        self.else_();
        self.get(slot);
        self.load32(abs.string_ptr);
        self.set(ptr);
        self.get(slot);
        self.load32(abs.string_len);
        self.set(len);
        self.end();
        self.get(len);
        self.i32c(min_len as i32);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(len);
        self.i32c(512);
        self.e(&[0x4B]);
        self.i32c(0);
        self.load64(abs.fuel);
        self.i64c(u64::MAX);
        self.e(&[0x52, 0x71, 0x45]);
        self.if_(VOID);
        let work = self.local(I64);
        self.get(len);
        self.i32c(3);
        self.e(&[0x76, 0xAD]);
        self.i64c(1);
        self.e(&[0x7C]);
        self.set(work);
        self.regexp_reject(rejected, work);
        self.end();
        self.else_();
        self.get(len);
        self.if_(VOID);
        let b = self.local(I32);
        self.get(ptr);
        self.load8(0);
        self.set(b);
        self.get(b);
        self.i32c(128);
        self.e(&[0x49]);
        self.if_(VOID);
        self.regexp_reject_first_byte(b, lo, hi, rejected, one);
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
    }
    /// `RegExp.prototype.test` on a virtual literal, using compile-time reject masks first.
    fn regexp_test_lit(
        &mut self,
        a0: V,
        cl: u32,
        pat: u16,
        flags: u16,
        reject: Option<(u32, u64, u64)>,
    ) -> V {
        let out = self.local(I32);
        if self.ty(a0) == T_STR
            && let Some((min_len, lo, hi)) = reject
        {
            let rejected = self.local(I32);
            self.i32c(0);
            self.set(rejected);
            self.i32c(0);
            self.load64(self.cx.abs.fuel);
            self.i64c(64);
            self.e(&[0x58, 0x45]);
            self.if_(VOID);
            self.regexp_test_reject(a0, min_len, lo, hi, rejected);
            self.end();
            self.get(rejected);
            self.e(&[0x45]);
            self.if_(VOID);
            self.regexp_helper_test_lit(a0, cl, pat, flags, out);
            self.else_();
            self.i32c(0);
            self.set(out);
            self.end();
        } else {
            self.regexp_helper_test_lit(a0, cl, pat, flags, out);
        }
        self.get(out);
        self.i32c(0);
        self.e(&[0x48]);
        self.guard("built-in with effects needs the interpreter");
        self.get(out);
        let v = self.take(Rep::Bool, T_BOOL);
        self.effect();
        self.wrote(&[0]);
        v
    }
    /// Whether every local the child closure captures keeps the value it has now.
    fn closure_frozen(
        &mut self,
        parent: usize,
        rank: usize,
        code: &crate::code::Code,
        from_pc: usize,
        d: usize,
        child: usize,
    ) -> bool {
        let children = self.cx.fun(parent).body.child_chunks().to_vec();
        let Some(&child_chunk) = children.get(child) else {
            return false;
        };
        let bad = ChunkFlags::GENERATOR
            | ChunkFlags::ASYNC
            | ChunkFlags::CONSTRUCTOR
            | ChunkFlags::DERIVED_CTOR
            | ChunkFlags::HAS_DYNAMIC_ENV
            | (1 << 15);
        let locals: Vec<usize> = {
            let Some(body) = self
                .cx
                .vm
                .chunks
                .get(child_chunk)
                .and_then(|c| c.as_resident())
            else {
                return false;
            };
            if body.flags.0 & bad != 0 {
                return false;
            }
            body.upvalues
                .iter()
                .filter(|u| u.is_local)
                .map(|u| usize::from(u.index))
                .collect()
        };
        if locals.is_empty() || upval_written(self.cx.vm, child_chunk) != Some(false) {
            return false;
        }
        if code.ins.values().any(|i| i.operands().is_none())
            || code
                .ins
                .values()
                .any(|i| i.is(ExtOp::CreateArguments) && i.payload & 1 != 0)
        {
            return false;
        }
        let mut after = crate::code::Regs::default();
        for ins in code.ins.values() {
            if ins.pc < from_pc {
                continue;
            }
            if let Some((_, defs)) = ins.operands() {
                for r in defs {
                    after.add(r);
                }
            }
            if let Some(a) = ins.clobbers_above() {
                (a..256).for_each(|r| after.add(r));
            }
        }
        let mut around = crate::code::Regs::default();
        for (&h, l) in &code.loops {
            if code
                .rank
                .get(&h)
                .is_some_and(|&start| start <= rank && rank <= l.last)
            {
                let _ = around.join(&l.assigned);
            }
        }
        for (i, &sib) in children.iter().enumerate() {
            if i == child {
                continue;
            }
            if engine::is_stub(self.cx.vm, sib) {
                return false;
            }
            let Some(body) = self.cx.vm.chunks.get(sib).and_then(|c| c.as_resident()) else {
                return false;
            };
            if body
                .upvalues
                .iter()
                .any(|u| u.is_local && locals.contains(&usize::from(u.index)))
            {
                return false;
            }
        }
        locals
            .into_iter()
            .all(|r| r != d && r < self.st.regs.len() && !after.has(r) && !around.has(r))
    }
    #[allow(unreachable_patterns, reason = "see `code::flow_of`")]
    /// Makes a closure only as a description when every upvalue is a value that cannot change and
    /// the child never writes one.
    fn virtual_closure(
        &mut self,
        d: usize,
        child_idx: usize,
        _closed_ret: bool,
        from_pc: usize,
    ) -> Option<V> {
        if self
            .frames
            .last()
            .and_then(|f| f.closure)
            .is_some_and(|v| matches!(self.vals[v as usize].def, Def::VirtualClosure { .. }))
        {
            return None;
        }
        let (rank, parent_ups, pcode, parent_children) = {
            let frame = self.frames.last().expect("a frame");
            if frame.code.captured.has(d) {
                return None;
            }
            let children = self.cx.fun(frame.f).body.child_chunks().to_vec();
            (
                frame.rank,
                frame.virtual_ups.clone(),
                frame.code.clone(),
                children,
            )
        };
        let child_chunk = *parent_children.get(child_idx)?;
        let g = self.cx.compiled_chunk(child_chunk.0.get())?;
        let (flags, child_ups, child_code, multi, has_children) = {
            let f = self.cx.fun(g);
            (
                f.body.flags,
                f.body.upvalues.clone(),
                f.code.clone()?,
                f.profile.multi,
                !f.body.child_chunks().is_empty(),
            )
        };
        if !multi || has_children {
            return None;
        }
        let bad = ChunkFlags::GENERATOR
            | ChunkFlags::ASYNC
            | ChunkFlags::CONSTRUCTOR
            | ChunkFlags::DERIVED_CTOR
            | ChunkFlags::HAS_DYNAMIC_ENV
            | (1 << 15);
        if flags.0 & bad != 0 || child_ups.len() > 8 {
            return None;
        }
        if child_code.ins.values().any(|i| i.op == Opcode::SetUpval) {
            return None;
        }
        let super_op = child_code.ins.values().any(|i| {
            i.op == Opcode::Ext
                && matches!(
                    ExtOp::from_byte(i.ext),
                    Some(
                        ExtOp::GetSuperProp
                            | ExtOp::SetHomeObject
                            | ExtOp::SuperConstruct
                            | ExtOp::GetSuperBase
                            | ExtOp::GetSuperElem
                            | ExtOp::SetSuperElem
                    )
                )
        });
        if super_op {
            return None;
        }
        if pcode.has_handlers && child_ups.iter().any(|u| u.is_local) {
            return None;
        }
        let mapped_args = pcode
            .ins
            .values()
            .any(|i| i.is(ExtOp::CreateArguments) && i.payload & 1 != 0);
        let mut ups: Vec<Option<V>> = Vec::with_capacity(child_ups.len());
        let mut locals: Vec<Option<usize>> = Vec::with_capacity(child_ups.len());
        for uv in &child_ups {
            if uv.is_local {
                let reg = usize::from(uv.index);
                if reg == d || reg >= self.st.regs.len() || mapped_args {
                    return None;
                }
                let unknown = pcode.ins.values().any(|ins| ins.operands().is_none());
                let writes = pcode
                    .ins
                    .values()
                    .filter(|ins| ins.operands().is_some_and(|(_, defs)| defs.contains(&reg)))
                    .collect::<Vec<_>>();
                let bad_write =
                    unknown || writes.iter().any(|ins| ins.pc >= from_pc) || writes.len() > 1;
                if bad_write
                    || pcode.loops.iter().any(|(&h, l)| {
                        pcode
                            .rank
                            .get(&h)
                            .is_some_and(|&start| start <= rank && rank <= l.last)
                            && l.assigned.has(reg)
                    })
                {
                    return None;
                }
                for (i, &sib) in parent_children.iter().enumerate() {
                    if i == child_idx {
                        continue;
                    }
                    if engine::is_stub(self.cx.vm, sib) {
                        return None;
                    }
                    let body = self.cx.vm.chunks.get(sib).and_then(|c| c.as_resident())?;
                    if body
                        .upvalues
                        .iter()
                        .any(|u| u.is_local && usize::from(u.index) == reg)
                    {
                        return None;
                    }
                }
                locals.push(Some(reg));
                ups.push(None);
            } else {
                let idx = usize::from(uv.index);
                let v = parent_ups.as_ref()?.get(idx).copied().flatten()?;
                if described(&self.vals[v as usize].def) {
                    return None;
                }
                locals.push(None);
                ups.push(Some(v));
            }
        }
        for (i, &reg) in locals.iter().enumerate() {
            if let Some(reg) = reg {
                let v = self.reg(reg);
                if described(&self.vals[v as usize].def) {
                    return None;
                }
                ups[i] = Some(v);
            }
        }
        let parent_cl = if self.frames.len() == 1 {
            L_CLOSURE
        } else {
            let l = self.local(I32);
            self.closure_id();
            self.set(l);
            l
        };
        let cell = self.cx.closure_scratch();
        let v = self.lazy(
            T_OBJ,
            Def::VirtualClosure {
                chunk: child_chunk.0.get(),
                child_index: child_idx as u16,
                parent_cl,
                ups: ups.into_boxed_slice(),
            },
        );
        self.vals[v as usize].local = cell;
        Some(v)
    }
    /// Probes the integer-keyed named cache for `k` at one known `shape`, leaving `slot` or -3.
    /// Mirrors `int_named_probe` in props.rs with the shape folded in at compile time.
    fn int_named_probe_shape(&mut self, shape: u32, k: u32, slot: u32) {
        let (known, entry) = (self.local(I64), self.local(I32));
        self.i32c(-3);
        self.set(slot);
        self.get(k);
        self.e(&[0xAD]);
        self.i64c(u64::from(shape) << 32);
        self.e(&[0x84]);
        self.set(known);
        self.get(k);
        self.i32c(0x85EB_CA6Bu32 as i32);
        self.e(&[0x6C]);
        self.i32c(shape.wrapping_mul(0x9E37_79B1) as i32);
        self.e(&[0x73, 0x41, 24, 0x76, 0x41, 4, 0x74]);
        self.i32c(self.cx.abs.int_named_cache as i32);
        self.e(&[0x6A]);
        self.set(entry);
        self.get(entry);
        self.load64(0);
        self.get(known);
        self.e(&[0x51]);
        self.if_(VOID);
        self.get(entry);
        self.load32(8);
        self.set(slot);
        self.end();
    }
    /// Sets `out` to 1 or 0 for `in` from the int-keyed named probe of cell `a`, or leaves -1
    /// when the prototypes decide.
    fn in_named_slot(&mut self, a: u32, k: u32, shape: Option<u32>, out: u32) {
        let slot = self.local(I32);
        match shape {
            Some(shape) => self.int_named_probe_shape(shape, k, slot),
            None => self.int_named_probe(a, k, slot),
        }
        self.get(slot);
        self.i32c(-3);
        self.e(&[0x49]);
        self.if_(VOID);
        self.i32c(1);
        self.set(out);
        self.else_();
        self.get(slot);
        self.i32c(-2);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(a);
        self.load32(4);
        self.e(&[0x45]);
        self.if_(VOID);
        self.i32c(0);
        self.set(out);
        self.end();
        self.else_();
        if self.cx.abs.object_proto != 0 {
            self.get(slot);
            self.i32c(-1);
            self.e(&[0x46]);
            self.if_(VOID);
            self.get(a);
            self.load32(4);
            self.i32c(self.cx.abs.object_proto as i32);
            self.e(&[0x46]);
            self.if_(VOID);
            self.i32c(0);
            self.load64(self.cx.abs.proto_epoch);
            self.i32c(0);
            self.load64(self.cx.abs.int_named_protos);
            self.e(&[0x51]);
            self.if_(VOID);
            self.i32c(0);
            self.set(out);
            self.end();
            self.end();
            self.end();
        }
        self.end();
        self.end();
    }
    /// Pushes the raw id of the running closure, or false when an inlined frame has none.
    fn push_running_closure(&mut self) -> bool {
        if self.frames.len() == 1 {
            self.get(L_CLOSURE);
            return true;
        }
        let Some(cv) = self.frames.last().and_then(|fr| fr.closure) else {
            return false;
        };
        if self.ty(cv) & T_OBJ == 0 {
            return false;
        }
        let rv = self.real_arg(cv);
        if self.dead || self.ty(rv) & T_OBJ == 0 {
            return false;
        }
        self.push(rv, Rep::Obj);
        true
    }
    /// Lowers `super.prop` through the running closure's home, else false for the interpreter.
    fn super_get_prop(&mut self, i: &Ins, d: usize) -> bool {
        let f = self.frames.last().expect("a frame").f;
        let atom = usize::from((i.payload >> 8) as u16);
        let Some(name) = self.cx.fun(f).atom_names.get(atom).cloned() else {
            return false;
        };
        if name.is_empty() {
            return false;
        }
        if !self.push_running_closure() {
            return self.dead;
        }
        let cl = self.local(I32);
        self.set(cl);
        let recv = self.reg((i.payload & 255) as usize);
        let recv = self.real_arg(recv);
        if self.dead {
            return true;
        }
        let name = self.cx.name_id(name) as i32;
        self.get(cl);
        self.tagged(recv);
        self.i32c(name);
        self.call("h_get_super_prop");
        let out = self.local(I64);
        self.tee(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("property read needs the interpreter");
        self.get(out);
        let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        self.set_reg(d, v);
        true
    }
    /// Lowers `GetSuperBase` through the running closure's home, else false for the interpreter.
    fn super_get_base(&mut self, d: usize) -> bool {
        if !self.push_running_closure() {
            return self.dead;
        }
        self.call("h_get_super_base");
        let out = self.local(I64);
        self.tee(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("super base needs the interpreter");
        self.get(out);
        let v = self.take(Rep::Tagged, T_OBJ | T_NULL);
        self.set_reg(d, v);
        true
    }
    pub(super) fn ext(
        &mut self,
        i: &Ins,
        site: &Site,
        pending: &mut Waiting,
        headers: &Headers,
        rank: usize,
    ) -> Res<()> {
        let d = i.bx & 255;
        let p = |k: u32| (i.payload >> (8 * k) & 255) as usize;
        match ExtOp::from_byte(i.ext).unwrap_or(ExtOp::Nop) {
            ExtOp::Nop | ExtOp::Debugger => {}
            ExtOp::CloseUpvals if self.cx.opt.alloc => {
                let win = self.win();
                let base = self.local(I32);
                self.get(L_BASE);
                if win != 0 {
                    self.i32c(win as i32);
                    self.e(&[0x6A]);
                }
                self.set(base);
                self.abs32(self.cx.abs.open_upvals_top);
                self.get(base);
                self.i32c(d as i32);
                self.e(&[0x6A]);
                self.e(&[0x4F]);
                self.if_(VOID);
                self.get(base);
                self.i32c(d as i32);
                self.i32c(i.payload as i32);
                self.call("h_close_scope");
                self.end();
                self.effect();
            }
            ExtOp::TypeOf => {
                let v = self.reg(p(0));
                let t = self.lazy(T_STR, Def::TypeOf(v));
                self.set_reg(d, t);
            }
            ExtOp::Pos if site.a == T_INT => {
                let v = self.reg(p(0));
                let v = self.int(v);
                if !self.dead {
                    self.set_reg(d, v);
                }
            }
            ExtOp::Pos if site.a != 0 && site.a & !T_NUM == 0 => {
                let v = self.reg(p(0));
                let v = self.number(v);
                if !self.dead {
                    self.set_reg(d, v);
                }
            }
            ExtOp::Pos if site.a != 0 && site.a & !(T_NUM | T_BOOL | T_NULL | T_UNDEF) == 0 => {
                let v = self.reg(p(0));
                let t = self.ty(v);
                if t == T_BOOL {
                    self.tagged(v);
                    self.e(&[0xA7]);
                    self.i32c(1);
                    self.e(&[0x71]);
                    let out = self.take(Rep::Int, T_INT);
                    self.set_reg(d, out);
                } else if t == T_NULL {
                    let out = self.konst(Value::from_i32(0).to_bits());
                    self.set_reg(d, out);
                } else if t == T_UNDEF {
                    let out = self.konst(CANON_NAN);
                    self.set_reg(d, out);
                } else if t & !T_NUM == 0 {
                    let v = self.number(v);
                    if !self.dead {
                        self.set_reg(d, v);
                    }
                } else {
                    let bits = self.local(I64);
                    self.tagged(v);
                    self.set(bits);
                    let out = self.local(F64);
                    self.get(bits);
                    self.i64c(TAG_INT32);
                    self.e(&[0x5A]);
                    self.if_(VOID);
                    self.get(bits);
                    self.e(&[0xA7, 0xB7]);
                    self.set(out);
                    self.else_();
                    self.get(bits);
                    self.i64c(TAG_SPECIAL);
                    self.e(&[0x54]);
                    self.if_(VOID);
                    self.get(bits);
                    self.e(&[0xBF]);
                    self.set(out);
                    self.else_();
                    self.get(bits);
                    self.i64c(Value::TRUE.to_bits());
                    self.e(&[0x51]);
                    self.get(bits);
                    self.i64c(Value::FALSE.to_bits());
                    self.e(&[0x51, 0x72]);
                    self.if_(VOID);
                    self.get(bits);
                    self.e(&[0xA7]);
                    self.i32c(1);
                    self.e(&[0x71, 0xB7]);
                    self.set(out);
                    self.else_();
                    self.get(bits);
                    self.i64c(Value::NULL.to_bits());
                    self.e(&[0x51]);
                    self.if_(VOID);
                    self.e(&[0x44]);
                    self.e(&0.0f64.to_le_bytes());
                    self.set(out);
                    self.else_();
                    self.get(bits);
                    self.i64c(Value::UNDEFINED.to_bits());
                    self.e(&[0x51]);
                    self.if_(VOID);
                    self.e(&[0x44]);
                    self.e(&CANON_NAN.to_le_bytes());
                    self.set(out);
                    self.else_();
                    self.i32c(1);
                    self.guard("not a number");
                    self.end();
                    self.end();
                    self.end();
                    self.end();
                    self.end();
                    self.get(out);
                    let v = self.take(Rep::F64, T_NUM);
                    self.set_reg(d, v);
                }
            }
            ExtOp::Pos
                if self.cx.opt.alloc
                    && site.a != 0
                    && site.a & !(T_NUM | T_STR | T_BOOL | T_NULL | T_UNDEF) == 0 =>
            {
                let v = self.reg(p(0));
                self.tagged(v);
                self.call("h_to_number");
                let out = self.take(Rep::Tagged, T_NUM);
                self.tagged(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("not a primitive number");
                self.set_reg(d, out);
            }
            ExtOp::TypeOfGlobal if self.cx.opt.alloc => {
                let f = self.frames.last().expect("a frame").f;
                let atom = (i.payload & 0xFFFF) as usize;
                let name = self.cx.fun(f).atom_names.get(atom).cloned();
                let known = match &name {
                    Some(name) => {
                        let atom = self.cx.vm.atoms.intern(name);
                        let slot = self.cx.vm.global_index.get(atom);
                        slot.and_then(|slot| self.cx.vm.globals.get(slot as usize))
                            .is_some_and(|b| !b.value.is_empty())
                    }
                    None => false,
                };
                if !known {
                    self.slow_op(i);
                } else if let Some(name) = name
                    && let Some(v) = self.global(&name)
                {
                    let t = self.lazy(T_STR, Def::TypeOf(v));
                    self.set_reg(d, t);
                }
            }
            ExtOp::SetGlobalIc if self.cx.opt.alloc => {
                let f = self.frames.last().expect("a frame").f;
                let atom = (i.payload & 0xFFFF) as usize;
                let Some(name) = self.cx.fun(f).atom_names.get(atom).cloned() else {
                    self.slow_op(i);
                    return Ok(());
                };
                let name = self.cx.name_id(name);
                let v = self.reg(d);
                self.set_global(name, v);
            }
            ExtOp::StrictNotEq => {
                let (l, r) = (self.reg(p(0)), self.reg(p(1)));
                let v = self.same(l, r, true, site);
                self.set_reg(d, v);
            }
            ExtOp::Pow => {
                let (l, r) = (self.reg(p(0)), self.reg(p(1)));
                if !self.emit_pow(d, l, r, site) && !self.dead {
                    self.slow_op(i);
                }
            }
            op @ (ExtOp::Eq | ExtOp::NotEq) => {
                let (l, r) = (self.reg(p(0)), self.reg(p(1)));
                match self.loose(l, r, op == ExtOp::NotEq, site) {
                    Some(v) => self.set_reg(d, v),
                    None => self.slow_op(i),
                }
            }
            op @ (ExtOp::Gt | ExtOp::Ge) => {
                let (l, r) = (self.reg(p(0)), self.reg(p(1)));
                if self.less(r, l, op == ExtOp::Ge, &site.swapped()) {
                    let v = self.take(Rep::Bool, T_BOOL);
                    self.set_reg(d, v);
                } else if !self.dead {
                    self.slow_op(i);
                }
            }
            ExtOp::In
                if self.cx.opt.alloc
                    && site.a != 0
                    && site.a & !(T_STR | T_INT | T_SYM | T_BOOL | T_NULL | T_UNDEF) == 0
                    && site.b == T_OBJ =>
            {
                let (l, r) = (self.reg(p(0)), self.reg(p(1)));
                if let Def::Str(_, name) = self.vals[l as usize].def.clone()
                    && let Some(maps) = self.maps_for(r, site)
                    && maps
                        .iter()
                        .all(|m| m.0 != 1 && !(2..5).contains(&m.0) && meta_kind(*m) == 1)
                    && !name.starts_with(|c: char| c.is_ascii_digit())
                {
                    self.check_maps(r, &maps);
                    if self.dead {
                        return Ok(());
                    }
                    let own: Vec<bool> = maps
                        .iter()
                        .map(|m| self.cx.slot(*m, &name).is_some())
                        .collect();
                    if own.iter().all(|o| *o) {
                        let v = self.konst(Value::TRUE.to_bits());
                        self.set_reg(d, v);
                        return Ok(());
                    }
                    // Some shape lacks it, so the prototypes decide.
                    let v = self.placed(r, false, shapes_in(&maps), &[], None, |b, at, ways| {
                        b.i32c(at as i32);
                        b.i32c(ways as i32);
                        b.push(r, Rep::Obj);
                        b.tagged(l);
                        b.call("h_fill_in");
                        "`in` needs the interpreter"
                    });
                    self.narrow(v, T_BOOL);
                    self.set_reg(d, v);
                    return Ok(());
                }
                if site.a == T_INT
                    && let Some(maps) = self.maps_for(r, site)
                    && !maps.is_empty()
                    && maps.iter().all(|m| {
                        m.0 != 1
                            && !(2..5).contains(&m.0)
                            && matches!(meta_kind(*m), 1 | 2)
                            && m.1 & u32::from(wind::heap::FLAG_EXOTIC) == 0
                    })
                {
                    let maps = self.check_maps(r, &maps);
                    if self.dead {
                        return Ok(());
                    }
                    let key = self.int(l);
                    if self.dead {
                        return Ok(());
                    }
                    let ordinary = maps.iter().filter(|&&m| meta_kind(m) == 1).count();
                    let dynamic: Vec<u32> = maps
                        .iter()
                        .filter(|&&m| meta_kind(m) == 1 && m.0 >= 6)
                        .map(|&m| m.0)
                        .collect();
                    let single = dynamic
                        .first()
                        .copied()
                        .filter(|&s| dynamic.iter().all(|&x| x == s));
                    let (out, k, a) = (self.local(I32), self.local(I32), self.addr(r));
                    self.i32c(-1);
                    self.set(out);
                    self.push(key, Rep::Int);
                    self.tee(k);
                    self.i32c(0);
                    self.e(&[0x4E]);
                    self.if_(VOID);
                    self.get(a);
                    self.load32(8);
                    self.if_(VOID);
                    let (eid, rec, tag) = (self.local(I32), self.local(I32), self.local(I32));
                    self.get(a);
                    self.load32(8);
                    self.set(eid);
                    self.abs32(self.cx.abs.elements_slots);
                    self.get(eid);
                    self.i32c(self.cx.abs.elements_stride as i32);
                    self.e(&[0x6C, 0x6A]);
                    self.tee(rec);
                    self.load8(self.cx.el.tag);
                    self.tee(tag);
                    self.i32c(i32::from(self.cx.el.i32s));
                    self.e(&[0x46]);
                    self.get(tag);
                    self.i32c(i32::from(self.cx.el.f64s));
                    self.e(&[0x46, 0x72]);
                    self.if_(VOID);
                    self.get(k);
                    self.get(rec);
                    self.load32(self.cx.el.len);
                    self.e(&[0x49]);
                    self.if_(VOID);
                    self.i32c(1);
                    self.set(out);
                    self.end();
                    self.else_();
                    self.get(tag);
                    self.i32c(i32::from(self.cx.el.inline_i32));
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(k);
                    self.get(rec);
                    self.load8(self.cx.el.inline_i32_len);
                    self.e(&[0x49]);
                    self.if_(VOID);
                    self.i32c(1);
                    self.set(out);
                    self.end();
                    self.end();
                    self.get(tag);
                    self.i32c(i32::from(self.cx.el.inline_val));
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(k);
                    self.i32c(1);
                    self.e(&[0x49]);
                    self.if_(VOID);
                    self.i32c(1);
                    self.set(out);
                    self.end();
                    self.end();
                    self.get(tag);
                    self.i32c(i32::from(self.cx.el.values));
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(k);
                    self.get(rec);
                    self.load32(self.cx.el.len);
                    self.e(&[0x49]);
                    self.if_(VOID);
                    self.get(rec);
                    self.load32(self.cx.el.ptr);
                    self.get(k);
                    self.e(&[0x41, 3, 0x74, 0x6A]);
                    self.load64(0);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x52]);
                    self.if_(VOID);
                    self.i32c(1);
                    self.set(out);
                    self.end();
                    self.end();
                    self.end();
                    self.end();
                    self.else_();
                    if ordinary == maps.len() && dynamic.len() == maps.len() {
                        // `check_maps` proved an ordinary object with a dynamic shape.
                        self.in_named_slot(a, k, single, out);
                    } else if !dynamic.is_empty() {
                        if ordinary == maps.len() {
                            self.get(a);
                            self.load32(0);
                            self.i32c(6);
                            self.e(&[0x4E]);
                            self.if_(VOID);
                            self.in_named_slot(a, k, single, out);
                            self.end();
                        } else {
                            self.get(a);
                            self.load8(26);
                            self.i32c(ObjectKind::Ordinary.as_u8() as i32);
                            self.e(&[0x46]);
                            self.if_(VOID);
                            self.get(a);
                            self.load32(0);
                            self.i32c(6);
                            self.e(&[0x4E]);
                            self.if_(VOID);
                            self.in_named_slot(a, k, None, out);
                            self.end();
                            self.end();
                        }
                    }
                    self.end();
                    self.end();
                    self.get(out);
                    self.i32c(0);
                    self.e(&[0x48]);
                    self.if_(VOID);
                    self.tagged(l);
                    self.tagged(r);
                    let dict_only = !site.maps.is_empty() && site.maps.iter().all(|m| m.0 == 1);
                    if dict_only {
                        self.call("h_in");
                    } else {
                        self.op1(0x10, self.cx.call_any + 7);
                    }
                    self.set(out);
                    self.end();
                    self.get(out);
                    self.maybe_bool(d, "`in` needs the interpreter");
                    return Ok(());
                }
                self.tagged(l);
                self.tagged(r);
                let dict_only = !site.maps.is_empty() && site.maps.iter().all(|m| m.0 == 1);
                if dict_only {
                    self.call("h_in");
                } else {
                    self.op1(0x10, self.cx.call_any + 7);
                }
                self.maybe_bool(d, "`in` needs the interpreter");
            }
            ExtOp::InstanceOf if self.cx.opt.alloc => {
                let (l, r) = (self.reg(p(0)), self.reg(p(1)));
                self.tagged(l);
                self.tagged(r);
                self.call("h_instanceof");
                self.maybe_bool(d, "`instanceof` needs the interpreter");
            }
            ExtOp::CheckTdz => {
                let v = self.reg(d);
                let t = self.ty(v);
                if t & T_EMPTY != 0 {
                    self.tagged(v);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x51]);
                    self.guard("variable used before its declaration");
                    if self.cx.opt.facts {
                        self.st.ty.insert(v, t & !T_EMPTY);
                    }
                }
            }
            ExtOp::CheckObject => {
                let v = self.reg(d);
                let t = self.ty(v);
                if t != T_OBJ {
                    self.is_object(v);
                    self.e(&[0x45]);
                    self.guard("not an object");
                    if self.cx.opt.facts && t & T_OBJ != 0 {
                        self.st.ty.insert(v, T_OBJ);
                    }
                }
            }
            op @ (ExtOp::JmpIfNullish | ExtOp::JmpIfNotNullish) => {
                let v = self.reg(d);
                let n = self.is_type(v, T_UNDEF | T_NULL, 0, op == ExtOp::JmpIfNotNullish);
                match self.truth_of(&self.st.clone(), n) {
                    Some(t) => self.go(if t { i.to } else { i.next }, pending, headers, rank),
                    None => {
                        self.push(n, Rep::Bool);
                        self.fork(i.to, i.next, Some(n), pending, headers, rank);
                    }
                }
            }
            ExtOp::ForInStart
                if self.cx.opt.facts
                    && self.cx.opt.alloc
                    && site.a == T_OBJ
                    && !site.maps.is_empty()
                    && site.maps.iter().all(|m| m.0 != 1 && meta_kind(*m) == 1) =>
            {
                let obj = self.reg(p(0));
                self.object(obj);
                if self.dead {
                    return Ok(());
                }
                self.tagged(obj);
                self.call("h_forin");
                let (rec, at) = (self.local(I32), self.local(I32));
                self.tee(rec);
                self.e(&[0x45]);
                self.guard("for...in needs the interpreter");
                self.i32c(0);
                self.set(at);
                let v = self.lazy(T_INT, Def::ForIn { obj, rec, at });
                self.set_reg(d, v);
            }
            ExtOp::ForInNext
                if self
                    .st
                    .regs
                    .get(i.bx >> 8)
                    .is_some_and(|&v| matches!(self.vals[v as usize].def, Def::ForIn { .. })) =>
            {
                let Def::ForIn { obj, rec, at } = self.vals[self.st.regs[i.bx >> 8] as usize].def
                else {
                    return Ok(());
                };
                // The loop moves on here, so nothing can resume before.
                self.effect();
                let a = self.addr(obj);
                let next = self.local(I32);
                self.get(a);
                self.load32(0);
                self.get(rec);
                self.load32(8);
                self.e(&[0x46]);
                self.if_(I32);
                // The shape is still the one whose names these are.
                self.get(at);
                self.i32c(1);
                self.e(&[0x6A]);
                self.i32c(0);
                self.get(at);
                self.get(rec);
                self.load32(0);
                self.e(&[0x49, 0x1B]);
                self.else_();
                self.get(rec);
                self.tagged(obj);
                self.get(at);
                self.call("h_forin_next");
                self.end();
                self.tee(next);
                let from = self.cur;
                let (y, n) = (self.new_block(), self.new_block());
                self.blocks[from].term = Term::If(
                    Edge {
                        to: y,
                        moves: vec![],
                    },
                    Edge {
                        to: n,
                        moves: vec![],
                    },
                );
                let before = self.st.clone();
                self.cur = y;
                self.get(next);
                self.set(at);
                self.get(rec);
                self.load32(4);
                self.get(next);
                self.e(&[0x41, 3, 0x74, 0x6A]);
                // The position is already past this name.
                self.i32c(8);
                self.e(&[0x6B]);
                self.load64(0);
                let key = self.take(Rep::Tagged, T_STR);
                self.st.canon.insert(key, key);
                let index = self.local(I32);
                self.get(next);
                self.i32c(1);
                self.e(&[0x6B]);
                self.set(index);
                self.st.names.insert(key, (rec, index));
                self.set_reg(d, key);
                self.go(i.next, pending, headers, rank);
                self.cur = n;
                self.st = before;
                self.dead = false;
                self.go(i.to, pending, headers, rank);
                self.dead = true;
            }
            ExtOp::ForInNext => {
                let next = self.run_op(i);
                // The register is written only when there was another item.
                let before = self.st.clone();
                let at = self.cur;
                self.get(next);
                self.i32c(i.next as i32);
                self.e(&[0x46]);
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
                self.cur = y;
                self.reload(d);
                self.go(i.next, pending, headers, rank);
                self.cur = n;
                self.st = before;
                self.dead = false;
                self.go(i.to, pending, headers, rank);
                self.dead = true;
            }
            ExtOp::NewArray if self.cx.opt.alloc => {
                if p(1) == 0 {
                    let v = if self.cx.opt.facts {
                        let v = self.lazy(T_OBJ, Def::VirtualArray(Box::new([]), 0));
                        let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                        self.st.maps.insert(v, vec![(5, meta)]);
                        v
                    } else {
                        self.alloc_empty_array()
                    };
                    self.set_reg(d, v);
                } else if self.cx.opt.facts && p(1) <= 8 {
                    let elems = self.real_elems(p(0), p(1));
                    let cell = self.cx.array_scratch();
                    let v = self.lazy(T_OBJ, Def::VirtualArray(elems, cell));
                    let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                    self.st.maps.insert(v, vec![(5, meta)]);
                    self.set_reg(d, v);
                } else {
                    let _ = self.real_elems(p(0), p(1));
                    let win = self.win();
                    for r in p(0)..p(0) + p(1) {
                        let v = self.reg(r);
                        self.spill(win + r as u32, v);
                    }
                    self.get(L_BASE);
                    self.i32c((win + p(0) as u32) as i32);
                    self.e(&[0x6A]);
                    self.i32c(p(1) as i32);
                    self.call("h_array");
                    let v = self.take(Rep::Tagged, T_OBJ);
                    self.st.moved();
                    if self.cx.opt.facts {
                        self.st.maps.insert(
                            v,
                            vec![(5, EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16)],
                        );
                    }
                    self.set_reg(d, v);
                }
            }
            ExtOp::NewArrayWithSpread if self.cx.opt.alloc && p(1) <= 8 => {
                let (start, count) = (p(0), p(1));
                if count == 0 {
                    let v = if self.cx.opt.facts {
                        let v = self.lazy(T_OBJ, Def::VirtualArray(Box::new([]), 0));
                        let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                        self.st.maps.insert(v, vec![(5, meta)]);
                        v
                    } else {
                        self.alloc_empty_array()
                    };
                    self.set_reg(d, v);
                } else {
                    let win = self.win();
                    for k in 0..count {
                        let r = start + k;
                        let v = self.reg(r);
                        self.spill(win + r as u32, v);
                    }
                    self.flush(i);
                    self.push_frames(i.next);
                    let buf = self.spread_args(start, count);
                    self.i32c(buf as i32);
                    self.i32c(count as i32);
                    self.call("h_array_spread");
                    let v = self.take(Rep::Tagged, T_OBJ);
                    self.tagged(v);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("spread needs the interpreter");
                    self.effect();
                    self.wrote(&[0]);
                    self.st.moved();
                    self.st.arrays.clear();
                    if self.cx.opt.facts {
                        let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                        self.st.maps.insert(v, vec![(5, meta)]);
                    }
                    self.set_reg(d, v);
                }
            }
            ExtOp::CallSpread if self.cx.opt.alloc && p(2) <= 1 => {
                let (start, count, holder) = (p(0), p(1), p(2));
                let n = if holder == 1 { 1 } else { count };
                if holder == 1 || count <= 8 {
                    let win = self.win();
                    for k in 0..n {
                        let r = start + k;
                        let v = self.reg(r);
                        self.spill(win + r as u32, v);
                    }
                    let callee = self.reg(d);
                    self.spill(win + d as u32, callee);
                    let this = self.reg(d + 1);
                    self.spill(win + (d + 1) as u32, this);
                    self.flush(i);
                    self.push_frames(i.next);
                    let buf = self.spread_args(start, n);
                    self.tagged(callee);
                    self.tagged(this);
                    self.i32c(buf as i32);
                    self.i32c(n as i32);
                    self.i32c(holder as i32);
                    self.call("h_call_spread");
                    let res = self.local(I64);
                    self.tee(res);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x51]);
                    self.guard("spread needs the interpreter");
                    self.get(res);
                    self.after_call_at(d, win + d as u32);
                } else {
                    self.slow_op(i);
                }
            }
            ExtOp::NewClosure if self.cx.opt.alloc && i.payload >> 16 == 0 => {
                let child = (i.payload & 0xFFFF) as usize;
                let (parent, rank, code) = {
                    let f = self.frames.last().expect("a frame");
                    (f.f, f.rank, f.code.clone())
                };
                let closed_ret = !code.has_handlers
                    && (code.ins.get(&i.next).is_some_and(|n| {
                        n.op == Opcode::Return
                            && n.bx != usize::from(RETURN_UNDEFINED)
                            && n.c != usize::from(RETURN_ITER_RESULT)
                            && n.a == d
                    }) || self.closure_frozen(parent, rank, &code, i.pc, d, child));
                if let Some(v) = self.virtual_closure(d, child, closed_ret, i.pc) {
                    self.set_reg(d, v);
                } else {
                    self.closure_id();
                    self.get(L_BASE);
                    if self.win() > 0 {
                        self.i32c(self.win() as i32);
                        self.e(&[0x6A]);
                    }
                    self.i32c((i.payload & 0xFFFF) as i32);
                    self.mark_impure_loop();
                    self.call(if closed_ret {
                        "h_new_closure_closed"
                    } else {
                        "h_new_closure"
                    });
                    let v = self.take(Rep::Tagged, T_OBJ);
                    self.tagged(v);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("closure needs the interpreter");
                    self.st.moved();
                    self.set_reg(d, v);
                }
            }
            ExtOp::NewRegExp if self.cx.opt.alloc && (i.bx >> 8) == 0 => {
                let f = self.frames.last().expect("a frame").f;
                let pat = (i.payload & 0xFFFF) as u16;
                let flags = (i.payload >> 16) as u16;
                let has_pat = self.cx.fun(f).strings.contains_key(&usize::from(pat));
                let sticky = flags & wind::parser::RegExpFlags::STICKY != 0;
                let global = flags & wind::parser::RegExpFlags::GLOBAL != 0;
                if !sticky && has_pat {
                    let cl = if self.frames.len() == 1 {
                        L_CLOSURE
                    } else {
                        let cl = self.local(I32);
                        self.closure_id();
                        self.set(cl);
                        cl
                    };
                    let reject = {
                        let f = self.frames.last().expect("a frame").f;
                        self.cx
                            .fun(f)
                            .body
                            .consts
                            .get(usize::from(pat))
                            .and_then(|v| v.as_string())
                            .and_then(|sid| {
                                engine::anchored_start_reject_id(self.cx.vm, sid, flags)
                            })
                    };
                    let v = self.lazy(
                        T_OBJ,
                        Def::VirtualRegExp {
                            pat,
                            flags,
                            reject,
                            global,
                        },
                    );
                    self.vals[v as usize].local = cl;
                    self.set_reg(d, v);
                } else {
                    self.closure_id();
                    self.i32c((i.payload & 0xFFFF) as i32);
                    self.i32c((i.payload >> 16) as i32);
                    self.mark_impure_loop();
                    self.call("h_new_regexp");
                    let v = self.take(Rep::Tagged, T_OBJ);
                    self.tagged(v);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("regexp needs the interpreter");
                    self.st.moved();
                    self.set_reg(d, v);
                }
            }
            ExtOp::NewRegExp
                if self.cx.opt.alloc
                    && (i.bx >> 8) as u8 == wind::compiler::bytecode::REGEXP_TEST_LIT =>
            {
                let pat = (i.payload & 0xFFFF) as u16;
                let flags = (i.payload >> 16) as u16;
                let stateful = flags
                    & (wind::parser::RegExpFlags::GLOBAL | wind::parser::RegExpFlags::STICKY)
                    != 0;
                if stateful {
                    self.slow_op(i);
                } else {
                    let input = self.reg(d + 2);
                    let out = self.local(I32);
                    self.closure_id();
                    self.i32c(i32::from(pat));
                    self.i32c(i32::from(flags));
                    self.tagged(input);
                    self.call("h_regexp_test_lit");
                    self.tee(out);
                    self.i32c(0);
                    self.e(&[0x48]);
                    self.guard("regexp needs the interpreter");
                    self.effect();
                    self.get(out);
                    let v = self.take(Rep::Bool, T_BOOL);
                    self.set_reg(d, v);
                }
            }
            ExtOp::NewRegExp
                if self.cx.opt.alloc
                    && (i.bx >> 8) as u8 == wind::compiler::bytecode::REGEXP_REPLACE_LIT =>
            {
                let pat = (i.payload & 0xFFFF) as u16;
                let flags = (i.payload >> 16) as u16;
                let sticky = flags & wind::parser::RegExpFlags::STICKY != 0;
                if sticky {
                    self.slow_op(i);
                } else {
                    let callee = self.reg(d);
                    let recv = self.reg(d + 1);
                    let repl = self.reg(d + 3);
                    if self.ty(repl) == T_STR {
                        self.tagged(callee);
                        self.tagged(recv);
                        self.closure_id();
                        self.i32c(i32::from(pat));
                        self.i32c(i32::from(flags));
                        self.tagged(repl);
                        self.call("h_str_replace_rx_lit_op");
                        let out = self.local(I64);
                        self.set(out);
                        self.get(out);
                        self.i64c(SENTINEL);
                        self.e(&[0x51]);
                        self.guard("built-in with effects needs the interpreter");
                        self.get(out);
                        let v = self.take(Rep::Tagged, T_STR);
                        self.effect();
                        self.wrote(&[0]);
                        self.st.moved();
                        self.st.arrays.clear();
                        self.set_reg(d, v);
                    } else {
                        let win = self.win();
                        for r in [d, d + 1, d + 3] {
                            let v = self.reg(r);
                            self.spill(win + r as u32, v);
                        }
                        self.flush(i);
                        self.push_frames(i.next);
                        self.get(L_BASE);
                        self.i32c((win + d as u32) as i32);
                        self.e(&[0x6A]);
                        self.closure_id();
                        self.i32c(i32::from(pat));
                        self.i32c(i32::from(flags));
                        self.call("h_str_replace_rx_lit_fn");
                        let out = self.local(I64);
                        self.set(out);
                        self.get(out);
                        self.i64c(SENTINEL);
                        self.e(&[0x51]);
                        let stub = self.stub(Stub::Unwind);
                        self.leave_if(stub);
                        self.get(out);
                        self.i64c(Value::EMPTY.to_bits());
                        self.e(&[0x51]);
                        self.guard("built-in with effects needs the interpreter");
                        self.get(out);
                        let v = self.take(Rep::Tagged, T_STR);
                        let above = win + d as u32;
                        self.ran_code(Some(above));
                        self.st.homes.remove(&above);
                        self.set_reg(d, v);
                    }
                }
            }
            ExtOp::ToPropertyKey => {
                let src = self.reg(p(0));
                let to_string = p(1) != 0;
                let t = self.ty(src);
                const NON_SYM_PRIM: u16 = T_STR | T_INT | T_F64 | T_BOOL | T_NULL | T_UNDEF;
                if t == T_STR || (!to_string && t == T_SYM) {
                    self.set_reg(d, src);
                } else if to_string
                    && self.only_for_template_concat(i, d)
                    && (t != 0 && t & !NON_SYM_PRIM == 0
                        || site.a != 0 && site.a & !NON_SYM_PRIM == 0)
                {
                    let narrowed = if t != 0 && t & !NON_SYM_PRIM == 0 {
                        Some(src)
                    } else if site.a == T_STR {
                        self.is_string(src);
                        (!self.dead).then_some(src)
                    } else if site.a == T_INT {
                        let v = self.int(src);
                        (!self.dead).then_some(v)
                    } else if site.a & !T_NUM == 0 {
                        let v = self.number(src);
                        (!self.dead).then_some(v)
                    } else {
                        None
                    };
                    if let Some(v) = narrowed {
                        self.set_reg(d, v);
                    } else if !self.dead {
                        self.slow_op(i);
                    }
                } else if site.a == T_STR {
                    self.is_string(src);
                    if !self.dead {
                        self.set_reg(d, src);
                    }
                } else if t != 0 && t & !T_NUM == 0 || site.a != 0 && site.a & !T_NUM == 0 {
                    let num = if t != 0 && t & !T_NUM == 0 {
                        src
                    } else if site.a == T_INT {
                        self.int(src)
                    } else {
                        self.number(src)
                    };
                    if !self.dead {
                        self.tagged(num);
                        self.i32c(10);
                        self.call("h_num_to_string");
                        let v = self.take(Rep::Tagged, T_STR);
                        self.tagged(v);
                        self.i64c(SENTINEL);
                        self.e(&[0x51]);
                        self.guard("builtin needs the interpreter");
                        self.set_reg(d, v);
                    }
                } else {
                    self.slow_op(i);
                }
            }
            ExtOp::AppendLocal if self.cx.opt.alloc => {
                let lhs = self.reg(d);
                let rhs = self.reg(p(0));
                self.tagged(lhs);
                self.tagged(rhs);
                self.call("h_append_local");
                let v = self.take(Rep::Tagged, T_STR);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("string needs the interpreter");
                self.set_reg(d, v);
            }
            ExtOp::SealTail if self.cx.opt.alloc => {
                self.call("h_seal_tail");
            }
            ExtOp::ToAddPrim => {
                let src = self.reg(p(0));
                let t = self.ty(src);
                const NON_SYM_PRIM: u16 = T_STR | T_INT | T_F64 | T_BOOL | T_NULL | T_UNDEF;
                if t != 0 && t & !NON_SYM_PRIM == 0 {
                    self.set_reg(d, src);
                } else if site.a == T_STR {
                    self.is_string(src);
                    if !self.dead {
                        self.set_reg(d, src);
                    }
                } else if site.a == T_INT {
                    let v = self.int(src);
                    if !self.dead {
                        self.set_reg(d, v);
                    }
                } else if site.a != 0 && site.a & !T_NUM == 0 {
                    let v = self.number(src);
                    if !self.dead {
                        self.set_reg(d, v);
                    }
                } else {
                    self.slow_op(i);
                }
            }
            ExtOp::TemplateConcat | ExtOp::AddJoin if self.cx.opt.alloc => {
                let win = self.win();
                for r in p(0)..p(0) + p(1) {
                    let v = self.reg(r);
                    self.spill(win + r as u32, v);
                }
                self.get(L_BASE);
                self.i32c((win + p(0) as u32) as i32);
                self.e(&[0x6A]);
                self.i32c(p(1) as i32);
                self.mark_impure_loop();
                self.call("h_template_concat");
                let v = self.take(Rep::Tagged, T_STR);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("template needs the interpreter");
                self.set_reg(d, v);
            }
            ExtOp::NewClosure if self.cx.opt.facts => {
                let known = self.st.clone();
                self.slow_op(i);
                // Making a closure runs nothing either.
                let s = &mut self.st;
                (s.maps, s.loads, s.over, s.arrays, s.typed, s.oks, s.canon) = (
                    known.maps,
                    known.loads,
                    known.over,
                    known.arrays,
                    known.typed,
                    known.oks,
                    known.canon,
                );
            }
            ExtOp::BitNot if site.a & !T_NUM == 0 && site.a != 0 => {
                let v = self.reg(p(0));
                let v = self.bit_operand(v, site.a);
                if self.dead {
                    return Ok(());
                }
                self.push(v, Rep::Int);
                self.i32c(-1);
                self.e(&[0x73]);
                let v = self.take(Rep::Int, T_INT);
                self.set_reg(d, v);
            }
            ExtOp::Throw => self.bail("throw"),
            ExtOp::GetArgumentsLength => {
                if let Some(given) = self.frames.last().and_then(|f| f.given) {
                    let list_reg = i.bx >> 8;
                    if list_reg != 0 {
                        let list = self.reg(list_reg);
                        if self.ty(list) != T_UNDEF {
                            self.tagged(list);
                            self.i64c(Value::UNDEFINED.to_bits());
                            self.e(&[0x52]);
                            self.guard("arguments object");
                        }
                    }
                    if !self.dead {
                        if i.payload == 0 {
                            self.set_reg(d, given);
                        } else {
                            let n = self.local(I32);
                            self.push(given, Rep::Int);
                            self.i32c(i.payload as i32);
                            self.e(&[0x6B]);
                            self.tee(n);
                            self.i32c(0);
                            self.get(n);
                            self.i32c(0);
                            self.e(&[0x4A, 0x1B]);
                            let v = self.take(Rep::Int, T_INT);
                            self.set_reg(d, v);
                        }
                    }
                }
            }
            ExtOp::GetArgument => self.argument(i, site),
            ExtOp::RestParams if (i.bx >> 8) == 0 && i.payload & 1 << 31 == 0 => self.rest(i),
            ExtOp::RestParams
                if (1..REST_MATERIALIZE).contains(&((i.bx >> 8) as u8))
                    && self.frames.last().and_then(|f| f.given).is_some() =>
            {
                let given = self.frames.last().and_then(|f| f.given).expect("given");
                let mode = (i.bx >> 8) as u8;
                self.push(given, Rep::Int);
                self.i32c(i32::from(mode));
                self.e(&[0x4B]);
                self.guard("too many arguments");
                if !self.dead {
                    self.set_reg(d, self.undef);
                }
            }
            ExtOp::IterOpen if self.cx.opt.alloc && (i.payload >> 24) == 0 => {
                let source = self.reg(d);
                let iter = i.bx >> 8;
                let zero = self.konst(Value::from_i32(0).to_bits());
                let minus_one = self.konst(Value::from_i32(-1).to_bits());
                if matches!(self.vals[source as usize].def, Def::VirtualArray(..)) {
                    self.array_iter_intact();
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.i64c(Value::UNDEFINED.to_bits());
                    self.call("h_iter_open_arr");
                    self.e(&[0x45]);
                    self.guard("iterator needs the interpreter");
                    self.end();
                    self.effect();
                    self.set_reg(iter, zero);
                    self.set_reg(iter + 1, source);
                    self.go(i.to, pending, headers, rank);
                    self.dead = true;
                } else {
                    let cells = self.cells();
                    let before = self.st.clone();
                    let ok = self.local(I32);
                    self.i32c(0);
                    self.set(ok);
                    self.array_iter_intact();
                    self.if_(VOID);
                    self.tag_is(source, 0xFFFD);
                    self.if_(VOID);
                    let a = self.local(I32);
                    self.get(cells);
                    self.tagged(source);
                    self.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
                    self.set(a);
                    self.get(a);
                    self.load32(0);
                    self.i32c(ShapeId::DENSE_ARRAY.0 as i32);
                    self.e(&[0x46]);
                    self.get(a);
                    self.load8(26);
                    self.i32c(i32::from(ObjectKind::Array.as_u8()));
                    self.e(&[0x46, 0x71]);
                    self.get(a);
                    self.load32(4);
                    self.abs32(area() + AREA_ARRAY_PROTO);
                    self.e(&[0x46, 0x71]);
                    self.if_(VOID);
                    self.i32c(1);
                    self.set(ok);
                    self.end();
                    self.end();
                    self.end();
                    self.get(ok);
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.tagged(source);
                    self.call("h_iter_open_arr");
                    self.if_(VOID);
                    self.i32c(1);
                    self.set(ok);
                    self.else_();
                    // A plain Map or Set starts at cursor -1 and is stepped by a helper.
                    if self.ty(source) & T_OBJ != 0 {
                        self.tagged(source);
                        self.call("h_iter_open_coll");
                        self.if_(VOID);
                        self.i32c(2);
                        self.set(ok);
                        self.end();
                    }
                    self.end();
                    self.end();
                    self.get(ok);
                    self.i32c(2);
                    self.e(&[0x46]);
                    let from = self.cur;
                    let (coll, rest) = (self.new_block(), self.new_block());
                    self.blocks[from].term = Term::If(
                        Edge {
                            to: coll,
                            moves: vec![],
                        },
                        Edge {
                            to: rest,
                            moves: vec![],
                        },
                    );
                    self.cur = coll;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = i.pc;
                    self.effect();
                    self.set_reg(iter, minus_one);
                    self.set_reg(iter + 1, source);
                    self.go(i.to, pending, headers, rank);
                    self.cur = rest;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = i.pc;
                    self.get(ok);
                    let from = self.cur;
                    let (y, n) = (self.new_block(), self.new_block());
                    self.blocks[from].term = Term::If(
                        Edge {
                            to: y,
                            moves: vec![],
                        },
                        Edge {
                            to: n,
                            moves: vec![],
                        },
                    );
                    self.cur = y;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = i.pc;
                    self.effect();
                    self.set_reg(iter, zero);
                    self.set_reg(iter + 1, source);
                    self.go(i.to, pending, headers, rank);
                    self.cur = n;
                    self.st = before;
                    self.dead = false;
                    self.pc = i.pc;
                    self.fork_slow(i, pending, headers, rank);
                    self.dead = true;
                }
            }
            ExtOp::IterSkipClose if self.cx.opt.alloc => {
                let iter_r = i.bx >> 8;
                let iter = self.reg(iter_r);
                let target = self.reg(iter_r + 1);
                if matches!(self.vals[target as usize].def, Def::VirtualArray(..))
                    && self.cint(iter).is_some_and(|p| p >= 0)
                {
                    self.array_iter_intact();
                    self.e(&[0x45]);
                    self.if_(VOID);
                    self.i64c(Value::UNDEFINED.to_bits());
                    self.call("h_iter_open_arr");
                    self.e(&[0x45]);
                    self.guard("iterator needs the interpreter");
                    self.end();
                    self.effect();
                    // The iterator is done, so its registers and any copy of the array are dead.
                    let captured = self.frames.last().expect("a frame").code.captured;
                    let same: Vec<usize> = self
                        .st
                        .regs
                        .iter()
                        .enumerate()
                        .filter(|&(r, v)| {
                            *v == target && r != iter_r && r != iter_r + 1 && !captured.has(r)
                        })
                        .map(|(r, _)| r)
                        .collect();
                    let dead: Vec<usize> = same
                        .into_iter()
                        .filter(|&r| self.reg_dead_from(i.to, r))
                        .collect();
                    let u = self.undef;
                    self.set_reg(iter_r, u);
                    self.set_reg(iter_r + 1, u);
                    for r in dead {
                        self.set_reg(r, u);
                    }
                    self.go(i.to, pending, headers, rank);
                    self.dead = true;
                } else if self.ty(iter) == T_OBJ {
                    self.go(i.next, pending, headers, rank);
                    self.dead = true;
                } else {
                    let before = self.st.clone();
                    let ok = self.local(I32);
                    self.i32c(0);
                    self.set(ok);
                    if self.ty(iter) & T_INT != 0 {
                        self.array_iter_intact();
                        self.if_(VOID);
                        self.tag_is(iter, 0xFFFF);
                        self.if_(VOID);
                        self.tagged(iter);
                        self.e(&[0xA7]);
                        self.i32c(0);
                        self.e(&[0x4E]);
                        self.if_(VOID);
                        if self.ty(target) & T_STR == 0 {
                            self.i32c(1);
                            self.set(ok);
                        } else {
                            self.tag_is(target, 0xFFFA);
                            self.e(&[0x45]);
                            self.if_(VOID);
                            self.i32c(1);
                            self.set(ok);
                            self.end();
                        }
                        self.end();
                        self.end();
                        self.end();
                    }
                    self.get(ok);
                    self.e(&[0x45]);
                    if self.ty(iter) & T_OBJ != 0 {
                        self.tag_is(iter, 0xFFFD);
                        self.e(&[0x45, 0x71]);
                    }
                    self.if_(VOID);
                    self.tagged(iter);
                    self.tagged(target);
                    self.call("h_iter_skip_close");
                    self.if_(VOID);
                    self.i32c(1);
                    self.set(ok);
                    self.end();
                    self.end();
                    self.get(ok);
                    let from = self.cur;
                    let (y, n) = (self.new_block(), self.new_block());
                    self.blocks[from].term = Term::If(
                        Edge {
                            to: y,
                            moves: vec![],
                        },
                        Edge {
                            to: n,
                            moves: vec![],
                        },
                    );
                    self.cur = y;
                    self.st = before.clone();
                    self.dead = false;
                    self.effect();
                    self.go(i.to, pending, headers, rank);
                    self.cur = n;
                    self.st = before;
                    self.dead = false;
                    self.pc = i.pc;
                    self.fork_slow(i, pending, headers, rank);
                    self.dead = true;
                }
            }
            ExtOp::IterStep if self.cx.opt.alloc => {
                let iter_r = i.bx >> 8;
                let (pos_v, arr_v) = (self.reg(iter_r), self.reg(iter_r + 1));
                let elems = match &self.vals[arr_v as usize].def {
                    Def::VirtualArray(elems, _) => Some(elems.clone()),
                    _ => None,
                };
                if let Some(elems) = elems
                    && let Some(pos) = self.cint(pos_v)
                    && (0..i32::MAX).contains(&pos)
                {
                    if (pos as usize) < elems.len() {
                        let elem = elems[pos as usize];
                        if self.cbits(elem) != Some(Value::EMPTY.to_bits()) {
                            self.effect();
                            let next = self.konst(Value::from_i32(pos + 1).to_bits());
                            self.set_reg(iter_r, next);
                            self.set_reg(d, elem);
                            let skip = usize::from(
                                i.payload & wind::compiler::bytecode::ITER_STEP_SKIP_DONE != 0,
                            );
                            self.go(i.to + skip, pending, headers, rank);
                            self.dead = true;
                            return Ok(());
                        }
                    } else {
                        self.effect();
                        let next = self.konst(Value::from_i32(pos + 1).to_bits());
                        self.set_reg(iter_r, next);
                        self.set_reg(d, self.undef);
                        let done = self.konst(Value::TRUE.to_bits());
                        self.set_reg(iter_r + 2, done);
                        self.go(i.to, pending, headers, rank);
                        self.dead = true;
                        return Ok(());
                    }
                }
                if self.ty(pos_v) & T_INT != 0 && self.ty(arr_v) & T_OBJ != 0 {
                    let before = self.st.clone();
                    let pc = i.pc;
                    let edge = |to: usize| Edge { to, moves: vec![] };
                    let slow_blk = self.new_block();
                    let pos_i = if self.ty(pos_v) == T_INT {
                        let pos = self.int(pos_v);
                        self.push(pos, Rep::Int);
                        self.take(Rep::Int, T_INT)
                    } else {
                        self.tag_is(pos_v, 0xFFFF);
                        let is_int = self.new_block();
                        self.blocks[self.cur].term = Term::If(edge(is_int), edge(slow_blk));
                        self.cur = is_int;
                        self.st = before.clone();
                        self.dead = false;
                        self.pc = pc;
                        self.tagged(pos_v);
                        self.e(&[0xA7]);
                        self.take(Rep::Int, T_INT)
                    };
                    self.push(pos_i, Rep::Int);
                    self.i32c(i32::MAX);
                    self.e(&[0x49]);
                    let pos_ok = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(pos_ok), edge(slow_blk));
                    self.cur = pos_ok;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    self.push(pos_i, Rep::Int);
                    self.i32c(1);
                    self.e(&[0x6A]);
                    let next_v = self.take(Rep::Int, T_INT);
                    if self.ty(arr_v) != T_OBJ {
                        self.tag_is(arr_v, 0xFFFD);
                        let is_obj = self.new_block();
                        self.blocks[self.cur].term = Term::If(edge(is_obj), edge(slow_blk));
                        self.cur = is_obj;
                        self.st = before.clone();
                        self.dead = false;
                        self.pc = pc;
                    }
                    let a = self.addr(arr_v);
                    let known = self.st.maps.get(&arr_v).is_some_and(|ms| {
                        ms.len() == 1
                            && ms[0].0 == ShapeId::DENSE_ARRAY.0
                            && meta_kind(ms[0]) == u32::from(ObjectKind::Array.as_u8())
                    });
                    if !known {
                        self.get(a);
                        self.load32(0);
                        self.i32c(ShapeId::DENSE_ARRAY.0 as i32);
                        self.e(&[0x46]);
                        self.get(a);
                        self.load8(26);
                        self.i32c(i32::from(ObjectKind::Array.as_u8()));
                        self.e(&[0x46, 0x71]);
                        let is_arr = self.new_block();
                        self.blocks[self.cur].term = Term::If(edge(is_arr), edge(slow_blk));
                        self.cur = is_arr;
                        self.st = before.clone();
                        self.dead = false;
                        self.pc = pc;
                        if self.cx.opt.facts {
                            let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
                            self.st
                                .maps
                                .insert(arr_v, vec![(ShapeId::DENSE_ARRAY.0, meta)]);
                        }
                    }
                    let e_id = self.local(I32);
                    self.get(a);
                    self.load32(8);
                    self.set(e_id);
                    let base = self.st.clone();
                    self.get(e_id);
                    self.e(&[0x45]);
                    let done1 = self.new_block();
                    let has_el = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(done1), edge(has_el));
                    self.cur = has_el;
                    self.st = base.clone();
                    self.dead = false;
                    self.pc = pc;
                    let rec = self.local(I32);
                    self.abs32(self.cx.abs.elements_slots);
                    self.get(e_id);
                    self.i32c(self.cx.abs.elements_stride as i32);
                    self.e(&[0x6C, 0x6A]);
                    self.set(rec);
                    let tag = self.local(I32);
                    self.get(rec);
                    self.load8(self.cx.el.tag);
                    self.set(tag);
                    self.get(tag);
                    self.e(&[0x45]);
                    let done2 = self.new_block();
                    let non_empty = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(done2), edge(non_empty));
                    self.cur = non_empty;
                    self.st = base.clone();
                    self.dead = false;
                    self.pc = pc;
                    self.get(tag);
                    self.i32c(i32::from(self.cx.el.values));
                    self.e(&[0x4D]);
                    self.get(tag);
                    self.i32c(i32::from(self.cx.el.inline_i32));
                    self.e(&[0x46, 0x72]);
                    self.get(tag);
                    self.i32c(i32::from(self.cx.el.inline_val));
                    self.e(&[0x46, 0x72]);
                    let dense = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(dense), edge(slow_blk));
                    self.cur = dense;
                    self.st = base.clone();
                    self.dead = false;
                    self.pc = pc;
                    let (ptr, len) = (self.local(I32), self.local(I32));
                    self.get(tag);
                    self.i32c(i32::from(self.cx.el.inline_i32));
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(rec);
                    self.i32c(self.cx.el.inline_i32_data as i32);
                    self.e(&[0x6A]);
                    self.set(ptr);
                    self.get(rec);
                    self.load8(self.cx.el.inline_i32_len);
                    self.set(len);
                    self.i32c(i32::from(self.cx.el.i32s));
                    self.set(tag);
                    self.else_();
                    self.get(tag);
                    self.i32c(i32::from(self.cx.el.inline_val));
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(rec);
                    self.i32c(self.cx.el.inline_val_data as i32);
                    self.e(&[0x6A]);
                    self.set(ptr);
                    self.i32c(1);
                    self.set(len);
                    self.i32c(i32::from(self.cx.el.values));
                    self.set(tag);
                    self.else_();
                    self.load_el_ptr_len(rec, ptr, len);
                    self.end();
                    self.end();
                    self.push(pos_i, Rep::Int);
                    self.get(len);
                    self.e(&[0x4F]);
                    let done3 = self.new_block();
                    let step = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(done3), edge(step));
                    let done_v = self.konst(Value::TRUE.to_bits());
                    for done in [done1, done2, done3] {
                        self.cur = done;
                        self.st = base.clone();
                        self.dead = false;
                        self.pc = pc;
                        self.set_reg(iter_r, next_v);
                        self.set_reg(d, self.undef);
                        self.set_reg(iter_r + 2, done_v);
                        self.go(i.to, pending, headers, rank);
                        self.dead = true;
                    }
                    self.cur = step;
                    self.st = base.clone();
                    self.dead = false;
                    self.pc = pc;
                    let (out_val, hit) = (self.local(I64), self.local(I32));
                    self.i32c(1);
                    self.set(hit);
                    self.get(tag);
                    self.i32c(self.cx.el.i32s as i32);
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(ptr);
                    self.push(pos_i, Rep::Int);
                    self.e(&[0x41, 2, 0x74, 0x6A]);
                    self.load32(0);
                    self.e(&[0xAD]);
                    self.i64c(TAG_INT32);
                    self.e(&[0x84]);
                    self.set(out_val);
                    self.else_();
                    self.get(tag);
                    self.i32c(self.cx.el.f64s as i32);
                    self.e(&[0x46]);
                    self.if_(VOID);
                    self.get(ptr);
                    self.push(pos_i, Rep::Int);
                    self.e(&[0x41, 3, 0x74, 0x6A]);
                    self.mem(0x2B, 3, 0);
                    let f = self.take(Rep::F64, T_NUM);
                    self.tagged(f);
                    self.set(out_val);
                    self.else_();
                    self.get(ptr);
                    self.push(pos_i, Rep::Int);
                    self.e(&[0x41, 3, 0x74, 0x6A]);
                    self.load64(0);
                    self.tee(out_val);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x51]);
                    self.if_(VOID);
                    self.i32c(0);
                    self.set(hit);
                    self.end();
                    self.end();
                    self.end();
                    self.get(hit);
                    let emit_step = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(emit_step), edge(slow_blk));
                    self.cur = emit_step;
                    self.st = base;
                    self.dead = false;
                    self.pc = pc;
                    self.get(out_val);
                    let val_v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
                    let prev_done = self.reg(iter_r + 2);
                    self.set_reg(iter_r, next_v);
                    self.set_reg(d, val_v);
                    self.set_reg(iter_r + 2, prev_done);
                    let skip =
                        usize::from(i.payload & wind::compiler::bytecode::ITER_STEP_SKIP_DONE != 0);
                    self.go(i.to + skip, pending, headers, rank);
                    self.dead = true;
                    // Non-array iterators (strings, custom iterables, sparse arrays) fall here.
                    self.cur = slow_blk;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    if self.improve {
                        self.spoiled();
                    }
                    let general = self.new_block();
                    let set_call = self.new_block();
                    self.cursor_negative(pos_v);
                    self.blocks[self.cur].term = Term::If(edge(set_call), edge(general));
                    self.cur = set_call;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    self.tag_is(arr_v, 0xFFFD);
                    let set_now = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(set_now), edge(general));
                    self.cur = set_now;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    let buf = self.cx.array_scratch();
                    let res = self.local(I32);
                    self.tagged(pos_v);
                    self.tagged(arr_v);
                    self.i32c(buf as i32);
                    self.call("h_iter_step_set");
                    self.tee(res);
                    self.i32c(1);
                    self.e(&[0x46]);
                    let live = self.new_block();
                    let rest = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(live), edge(rest));
                    self.cur = live;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    self.effect();
                    self.i32c(buf as i32);
                    self.load32(0);
                    let next_v = self.take(Rep::Int, T_INT);
                    self.i32c(buf as i32);
                    self.load64(8);
                    let val_v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
                    let prev_done = self.reg(iter_r + 2);
                    self.set_reg(iter_r, next_v);
                    self.set_reg(d, val_v);
                    self.set_reg(iter_r + 2, prev_done);
                    let skip =
                        usize::from(i.payload & wind::compiler::bytecode::ITER_STEP_SKIP_DONE != 0);
                    self.go(i.to + skip, pending, headers, rank);
                    self.dead = true;
                    self.cur = rest;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    self.get(res);
                    self.e(&[0x45]);
                    let done_blk = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(done_blk), edge(general));
                    self.cur = done_blk;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    self.effect();
                    let undef = self.undef;
                    self.set_reg(d, undef);
                    let done_v = self.konst(Value::TRUE.to_bits());
                    self.set_reg(iter_r + 2, done_v);
                    self.go(i.to, pending, headers, rank);
                    self.dead = true;
                    // Non-Set iterators go on as before.
                    self.cur = general;
                    self.st = before;
                    self.dead = false;
                    self.pc = pc;
                }
                if self.ty(pos_v) == T_OBJ
                    && self.iter_step_closure_noop(i, pos_v, arr_v, pending, headers, rank)
                {
                    return Ok(());
                }
                self.tagged(pos_v);
                let pos_v = self.take(Rep::Tagged, T_ANY);
                self.tagged(arr_v);
                let arr_v = self.take(Rep::Tagged, T_ANY);
                let before = self.st.clone();
                let (ok, done, next_pos) = (self.local(I32), self.local(I32), self.local(I32));
                let (pos, out_val) = (self.local(I32), self.local(I64));
                self.i32c(0);
                self.set(ok);
                self.i32c(0);
                self.set(done);
                self.i32c(0);
                self.set(next_pos);
                self.i64c(Value::UNDEFINED.to_bits());
                self.set(out_val);
                self.tag_is(pos_v, 0xFFFF);
                self.if_(VOID);
                self.tagged(pos_v);
                self.e(&[0xA7]);
                self.tee(pos);
                self.i32c(0);
                self.e(&[0x4E]);
                self.get(pos);
                self.i32c(i32::MAX);
                self.e(&[0x49, 0x71]);
                self.if_(VOID);
                self.get(pos);
                self.i32c(1);
                self.e(&[0x6A]);
                self.set(next_pos);
                self.tag_is(arr_v, 0xFFFD);
                self.if_(VOID);
                let a = self.addr(arr_v);
                self.get(a);
                self.load32(0);
                self.i32c(ShapeId::DENSE_ARRAY.0 as i32);
                self.e(&[0x46]);
                self.get(a);
                self.load8(26);
                self.i32c(ObjectKind::Array.as_u8() as i32);
                self.e(&[0x46, 0x71]);
                self.if_(VOID);
                let e = self.local(I32);
                self.get(a);
                self.load32(8);
                self.tee(e);
                self.e(&[0x45]);
                self.if_(VOID);
                self.i32c(1);
                self.set(done);
                self.i32c(1);
                self.set(ok);
                self.else_();
                self.abs32(self.cx.abs.elements_slots);
                self.get(e);
                self.i32c(self.cx.abs.elements_stride as i32);
                self.e(&[0x6C, 0x6A]);
                self.set(e);
                let tag = self.local(I32);
                self.get(e);
                self.load8(self.cx.el.tag);
                self.tee(tag);
                self.e(&[0x45]);
                self.if_(VOID);
                self.i32c(1);
                self.set(done);
                self.i32c(1);
                self.set(ok);
                self.else_();
                self.get(tag);
                self.i32c(i32::from(self.cx.el.values));
                self.e(&[0x4B]);
                self.get(tag);
                self.i32c(i32::from(self.cx.el.inline_i32));
                self.e(&[0x46]);
                self.get(tag);
                self.i32c(i32::from(self.cx.el.inline_val));
                self.e(&[0x46, 0x72, 0x45, 0x71]);
                self.if_(VOID);
                self.else_();
                let len = self.local(I32);
                self.get(tag);
                self.i32c(i32::from(self.cx.el.inline_i32));
                self.e(&[0x46]);
                self.if_(I32);
                self.get(e);
                self.load8(self.cx.el.inline_i32_len);
                self.else_();
                self.get(tag);
                self.i32c(i32::from(self.cx.el.inline_val));
                self.e(&[0x46]);
                self.if_(I32);
                self.i32c(1);
                self.else_();
                self.get(e);
                self.load32(self.cx.el.len);
                self.end();
                self.end();
                self.set(len);
                self.get(pos);
                self.get(len);
                self.e(&[0x4F]);
                self.if_(VOID);
                self.i32c(1);
                self.set(done);
                self.i32c(1);
                self.set(ok);
                self.else_();
                let ptr = self.local(I32);
                self.get(tag);
                self.i32c(i32::from(self.cx.el.inline_i32));
                self.e(&[0x46]);
                self.if_(VOID);
                self.get(e);
                self.i32c(self.cx.el.inline_i32_data as i32);
                self.e(&[0x6A]);
                self.set(ptr);
                self.i32c(i32::from(self.cx.el.i32s));
                self.set(tag);
                self.else_();
                self.get(tag);
                self.i32c(i32::from(self.cx.el.inline_val));
                self.e(&[0x46]);
                self.if_(VOID);
                self.get(e);
                self.i32c(self.cx.el.inline_val_data as i32);
                self.e(&[0x6A]);
                self.set(ptr);
                self.i32c(i32::from(self.cx.el.values));
                self.set(tag);
                self.else_();
                self.get(e);
                self.load32(self.cx.el.ptr);
                self.set(ptr);
                self.end();
                self.end();
                self.get(tag);
                self.i32c(i32::from(self.cx.el.i32s));
                self.e(&[0x46]);
                self.if_(VOID);
                self.get(ptr);
                self.get(pos);
                self.e(&[0x41, 2, 0x74, 0x6A]);
                self.load32(0);
                self.e(&[0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
                self.set(out_val);
                self.i32c(1);
                self.set(ok);
                self.else_();
                self.get(tag);
                self.i32c(i32::from(self.cx.el.f64s));
                self.e(&[0x46]);
                self.if_(VOID);
                self.get(ptr);
                self.get(pos);
                self.e(&[0x41, 3, 0x74, 0x6A]);
                self.mem(0x2B, 3, 0);
                let f = self.take(Rep::F64, T_NUM);
                self.tagged(f);
                self.set(out_val);
                self.i32c(1);
                self.set(ok);
                self.else_();
                self.get(ptr);
                self.get(pos);
                self.e(&[0x41, 3, 0x74, 0x6A]);
                self.load64(0);
                self.tee(out_val);
                self.i64c(Value::EMPTY.to_bits());
                self.e(&[0x52]);
                self.if_(VOID);
                self.i32c(1);
                self.set(ok);
                self.end();
                self.end();
                self.end();
                self.end();
                self.end();
                self.end();
                self.end();
                self.end();
                self.else_();
                self.tag_is(arr_v, 0xFFFA);
                self.if_(VOID);
                // Flat ASCII strings step here; others call the engine.
                let (id, slot, tag) = (self.local(I32), self.local(I32), self.local(I32));
                let (len, ptr, byte) = (self.local(I32), self.local(I32), self.local(I32));
                let (flat, fast) = (self.local(I32), self.local(I32));
                self.i32c(0);
                self.set(flat);
                self.i32c(0);
                self.set(fast);
                self.tagged(arr_v);
                self.e(&[0xA7]);
                self.set(id);
                self.get(id);
                self.i32c(129);
                self.e(&[0x4F]);
                self.if_(VOID);
                self.abs32(self.cx.abs.strings);
                self.get(id);
                self.i32c(128);
                self.e(&[0x6B]);
                self.i32c(self.cx.abs.string_stride as i32);
                self.e(&[0x6C, 0x6A]);
                self.set(slot);
                self.get(slot);
                self.load8(self.cx.abs.string_tag);
                self.set(tag);
                self.get(tag);
                self.i32c(i32::from(self.cx.abs.string_tag_short));
                self.e(&[0x46]);
                self.if_(VOID);
                self.get(slot);
                self.load8(self.cx.abs.string_short_len);
                self.e(&[0x41, 4, 0x76]);
                self.set(len);
                self.get(slot);
                self.i32c(self.cx.abs.string_short_bytes as i32);
                self.e(&[0x6A]);
                self.set(ptr);
                self.i32c(1);
                self.set(flat);
                self.else_();
                self.get(tag);
                self.i32c(i32::from(self.cx.abs.string_tag_long));
                self.e(&[0x46]);
                self.get(tag);
                self.i32c(i32::from(self.cx.abs.string_tag_latin1));
                self.e(&[0x46, 0x72]);
                self.if_(VOID);
                self.get(slot);
                self.load32(self.cx.abs.string_len);
                self.set(len);
                self.get(slot);
                self.load32(self.cx.abs.string_ptr);
                self.set(ptr);
                self.i32c(1);
                self.set(flat);
                self.end();
                self.end();
                self.end();
                self.get(flat);
                self.if_(VOID);
                self.get(pos);
                self.get(len);
                self.e(&[0x4F]);
                self.if_(VOID);
                self.i32c(1);
                self.set(done);
                self.i32c(1);
                self.set(ok);
                self.i32c(1);
                self.set(fast);
                self.else_();
                self.get(ptr);
                self.get(pos);
                self.e(&[0x6A]);
                self.load8(0);
                self.set(byte);
                self.get(byte);
                self.i32c(128);
                self.e(&[0x49]);
                self.if_(VOID);
                self.get(byte);
                self.e(&[0xAD]);
                self.i64c(TAG_STRING + 1);
                self.e(&[0x7C]);
                self.set(out_val);
                self.get(pos);
                self.i32c(1);
                self.e(&[0x6A]);
                self.set(next_pos);
                self.i32c(1);
                self.set(ok);
                self.i32c(1);
                self.set(fast);
                self.end();
                self.end();
                self.end();
                self.get(fast);
                self.e(&[0x45]);
                self.if_(VOID);
                let res = self.local(I64);
                self.tagged(arr_v);
                self.get(pos);
                self.call("h_iter_step_str");
                self.tee(res);
                self.i64c(u64::MAX);
                self.e(&[0x51]);
                self.if_(VOID);
                self.i32c(1);
                self.set(done);
                self.i32c(1);
                self.set(ok);
                self.else_();
                self.get(res);
                self.i64c(32);
                self.e(&[0x88, 0xA7]);
                self.set(next_pos);
                self.get(res);
                self.i64c(0xFFFF_FFFF);
                self.e(&[0x83]);
                self.i64c(0xFFFAu64 << 48);
                self.e(&[0x84]);
                self.set(out_val);
                self.i32c(1);
                self.set(ok);
                self.end();
                self.end();
                self.end();
                self.end();
                self.end();
                self.end();
                self.get(ok);
                let from = self.cur;
                let (y, n) = (self.new_block(), self.new_block());
                self.blocks[from].term = Term::If(
                    Edge {
                        to: y,
                        moves: vec![],
                    },
                    Edge {
                        to: n,
                        moves: vec![],
                    },
                );
                self.cur = y;
                self.st = before.clone();
                self.dead = false;
                self.effect();
                self.get(next_pos);
                let next_v = self.take(Rep::Int, T_INT);
                self.set_reg(iter_r, next_v);
                self.get(out_val);
                let val_v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
                self.set_reg(d, val_v);
                let prev_done = self.reg(iter_r + 2);
                self.i64c(Value::TRUE.to_bits());
                self.tagged(prev_done);
                self.get(done);
                self.e(&[0x1B]);
                let done_v = self.take(Rep::Tagged, T_BOOL);
                self.set_reg(iter_r + 2, done_v);
                self.go(i.to, pending, headers, rank);
                self.cur = n;
                self.st = before;
                self.dead = false;
                self.pc = i.pc;
                if !self.iter_step_closure_noop(i, pos_v, arr_v, pending, headers, rank) {
                    self.fork_slow(i, pending, headers, rank);
                }
                self.dead = true;
            }
            ExtOp::IterStepPair if self.cx.opt.alloc => {
                let iter_r = i.bx >> 8;
                let (key_r, val_r) = (d, d + 1);
                let (pos_v, map_v) = (self.reg(iter_r), self.reg(iter_r + 1));
                if self.ty(pos_v) & (T_INT | T_F64) == 0 || self.ty(map_v) & T_OBJ == 0 {
                    self.fork_slow(i, pending, headers, rank);
                } else {
                    let before = self.st.clone();
                    let pc = i.pc;
                    let edge = |to: usize| Edge { to, moves: vec![] };
                    let slow = self.new_block();
                    let call_blk = self.new_block();
                    self.cursor_negative(pos_v);
                    self.blocks[self.cur].term = Term::If(edge(call_blk), edge(slow));
                    self.cur = call_blk;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    self.tag_is(map_v, 0xFFFD);
                    let call_now = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(call_now), edge(slow));
                    self.cur = call_now;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    let buf = self.cx.array_scratch();
                    let res = self.local(I32);
                    self.tagged(pos_v);
                    self.tagged(map_v);
                    self.i32c(buf as i32);
                    self.call("h_iter_step_pair");
                    self.tee(res);
                    self.i32c(1);
                    self.e(&[0x46]);
                    let live = self.new_block();
                    let after = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(live), edge(after));
                    self.cur = live;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    self.effect();
                    self.i32c(buf as i32);
                    self.load64(0);
                    let next_v = self.take(Rep::Tagged, T_INT | T_F64);
                    self.i32c(buf as i32);
                    self.load64(8);
                    let key_v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
                    self.i32c(buf as i32);
                    self.load64(16);
                    let val_v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
                    let prev_done = self.reg(iter_r + 2);
                    self.set_reg(iter_r, next_v);
                    self.set_reg(key_r, key_v);
                    self.set_reg(val_r, val_v);
                    self.set_reg(iter_r + 2, prev_done);
                    self.go(i.to, pending, headers, rank);
                    self.dead = true;
                    self.cur = after;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    self.get(res);
                    self.e(&[0x45]);
                    let done_blk = self.new_block();
                    self.blocks[self.cur].term = Term::If(edge(done_blk), edge(slow));
                    self.cur = done_blk;
                    self.st = before.clone();
                    self.dead = false;
                    self.pc = pc;
                    self.effect();
                    let done_v = self.konst(Value::TRUE.to_bits());
                    self.set_reg(iter_r + 2, done_v);
                    self.go(i.next, pending, headers, rank);
                    self.dead = true;
                    self.cur = slow;
                    self.st = before;
                    self.dead = false;
                    self.pc = pc;
                    self.fork_slow(i, pending, headers, rank);
                    self.dead = true;
                }
            }
            ExtOp::UnpackArray if self.cx.opt.alloc => {
                self.unpack_array_op(i, d, pending, headers, rank);
            }
            ExtOp::IterOpen
            | ExtOp::IterStep
            | ExtOp::IterStepPair
            | ExtOp::IterSkipClose
            | ExtOp::AsyncIterOpen
            | ExtOp::AsyncIterStep
            | ExtOp::UnpackArray => {
                self.fork_slow(i, pending, headers, rank);
            }
            ExtOp::SetHomeObject => {
                let closure = self.reg(d);
                let closure = self.real_arg(closure);
                if self.dead {
                    return Ok(());
                }
                let home = self.reg(p(0));
                let home = self.real_arg(home);
                if self.dead {
                    return Ok(());
                }
                self.tagged(closure);
                self.tagged(home);
                self.call("h_set_home_object");
                self.effect();
            }
            ExtOp::GetSuperProp => {
                if !self.super_get_prop(i, d) {
                    self.slow_op(i);
                }
            }
            ExtOp::GetSuperBase => {
                if !self.super_get_base(d) {
                    self.slow_op(i);
                }
            }
            _ => self.slow_op(i),
        }
        Ok(())
    }
}

/// Whether one instruction of an inlined `each` callback cannot guard or throw. `same`
/// converts integer sites with `int`, so sites recorded as two integers stay out.
fn each_ins_safe(ins: &Ins, seen: &Site) -> bool {
    if seen.r & R_GENERAL != 0 {
        return false;
    }
    let ints = seen.a == T_INT && seen.b == T_INT;
    match ins.op {
        Opcode::Mov
        | Opcode::LoadConst
        | Opcode::LoadSmi
        | Opcode::LoadPrim
        | Opcode::LoadPrims
        | Opcode::Jmp
        | Opcode::Return
        | Opcode::JmpIfTrue
        | Opcode::JmpIfFalse
        | Opcode::Not
        | Opcode::GetUpval => true,
        Opcode::StrictEq | Opcode::EqJmpFalse => !ints,
        Opcode::EqJmpFalseImm => seen.a != T_INT,
        Opcode::CmpPrimJmp | Opcode::CmpConstJmp => !ints,
        Opcode::CmpJmp => ins.test().0 == CompareTest::StrictEq && !ints,
        Opcode::CmpImmJmp => ins.test().0 == CompareTest::StrictEq && seen.a != T_INT,
        Opcode::BinaryConst => {
            !ints
                && matches!(
                    BinaryConstOp::from_u8(ins.c as u8 & !BINARY_CONST_LEFT),
                    Some(BinaryConstOp::StrictEq | BinaryConstOp::StrictNotEq)
                )
        }
        Opcode::Ext => match ExtOp::from_byte(ins.ext) {
            Some(ExtOp::TypeOf | ExtOp::JmpIfNullish | ExtOp::JmpIfNotNullish) => true,
            Some(ExtOp::StrictNotEq) => !ints,
            _ => false,
        },
        _ => false,
    }
}

/// Whether the chunk or a function inside it writes an upvalue cell.
fn upval_written(vm: &wind::vm::Vm, root: wind::value::ChunkId) -> Option<bool> {
    let mut stack = vec![root];
    let mut seen: Vec<wind::value::ChunkId> = Vec::new();
    while let Some(id) = stack.pop() {
        if seen.contains(&id) {
            continue;
        }
        if seen.len() >= 64 {
            return None;
        }
        seen.push(id);
        let body = vm.chunks.get(id)?.as_resident()?;
        let mut pc = 0;
        while pc < body.code.len() {
            let ins = crate::code::decode(&body.code, pc);
            if ins.op == Opcode::SetUpval {
                return Some(true);
            }
            pc = ins.next;
        }
        stack.extend(body.child_chunks().iter().copied());
    }
    Some(false)
}

impl B<'_, '_> {
    /// Emits `ExtOp::UnpackArray` for virtual and dense arrays, falling back to `fork_slow`.
    fn unpack_array_op(
        &mut self,
        i: &Ins,
        d: usize,
        pending: &mut Waiting,
        headers: &Headers,
        rank: usize,
    ) {
        let dst = i.bx >> 8;
        let count = (i.payload >> 24) as usize;
        let src = self.reg(d);
        if self.unpack_virtual_array(i, d, dst, count, src, pending, headers, rank) {
            return;
        }
        if count == 0 || count > 8 || self.ty(src) & T_OBJ == 0 {
            self.fork_slow(i, pending, headers, rank);
            return;
        }
        self.unpack_dense_array(i, dst, count, src, pending, headers, rank);
    }
    /// Unpacks a `Def::VirtualArray` without allocating it, guarding array-iterator intactness.
    #[allow(clippy::too_many_arguments)]
    fn unpack_virtual_array(
        &mut self,
        i: &Ins,
        d: usize,
        dst: usize,
        count: usize,
        src: V,
        pending: &mut Waiting,
        headers: &Headers,
        rank: usize,
    ) -> bool {
        let elems = match &self.vals[src as usize].def {
            Def::VirtualArray(elems, _) => elems.clone(),
            _ => return false,
        };
        let empty = Value::EMPTY.to_bits();
        if elems
            .iter()
            .take(count)
            .any(|&e| self.cbits(e) == Some(empty))
        {
            return false;
        }
        self.array_iter_intact();
        self.e(&[0x45]);
        self.if_(VOID);
        self.i64c(Value::UNDEFINED.to_bits());
        self.call("h_iter_open_arr");
        self.e(&[0x45]);
        self.guard("iterator needs the interpreter");
        self.end();
        self.effect();
        for k in 0..count {
            let val = elems.get(k).copied().unwrap_or(self.undef);
            self.set_reg(dst + k, val);
        }
        let captured = self.frames.last().expect("a frame").code.captured;
        if !captured.has(d) && self.reg_dead_from(i.to, d) {
            let u = self.undef;
            self.set_reg(d, u);
        }
        self.go(i.to, pending, headers, rank);
        self.dead = true;
        true
    }
    /// Unpacks `count` elements from a dense JS array, falling back to `fork_slow` on holes.
    #[allow(clippy::too_many_arguments)]
    fn unpack_dense_array(
        &mut self,
        i: &Ins,
        dst: usize,
        count: usize,
        src: V,
        pending: &mut Waiting,
        headers: &Headers,
        rank: usize,
    ) {
        let before = self.st.clone();
        let pc = i.pc;
        let edge = |to: usize| Edge { to, moves: vec![] };
        let ok = self.check_dense_unpack_array(src);
        let fast_blk = self.new_block();
        let slow_blk = self.new_block();
        self.get(ok);
        self.blocks[self.cur].term = Term::If(edge(fast_blk), edge(slow_blk));
        self.cur = fast_blk;
        self.st = before.clone();
        self.dead = false;
        self.pc = pc;
        let (outs, hit) = self.read_dense_unpack_elems(src, count);
        let done_blk = self.new_block();
        self.get(hit);
        self.blocks[self.cur].term = Term::If(edge(done_blk), edge(slow_blk));
        self.cur = done_blk;
        self.st = before.clone();
        self.dead = false;
        self.pc = pc;
        self.effect();
        for (k, loc) in outs.into_iter().enumerate() {
            self.get(loc);
            let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
            self.set_reg(dst + k, v);
        }
        self.go(i.to, pending, headers, rank);
        self.cur = slow_blk;
        self.st = before;
        self.dead = false;
        self.pc = pc;
        self.fork_slow(i, pending, headers, rank);
        self.dead = true;
    }
    /// Checks that `src` is a plain dense array with intact iteration and no iterator `return`.
    fn check_dense_unpack_array(&mut self, src: V) -> u32 {
        let cells = self.cells();
        let ok = self.local(I32);
        self.i32c(0);
        self.set(ok);
        self.array_iter_intact();
        self.e(&[0x45]);
        self.if_(VOID);
        self.i64c(Value::UNDEFINED.to_bits());
        self.call("h_iter_open_arr");
        self.e(&[0x1A]);
        self.end();
        self.array_iter_intact();
        self.if_(VOID);
        self.tag_is(src, 0xFFFD);
        self.if_(VOID);
        let a = self.local(I32);
        self.get(cells);
        self.tagged(src);
        self.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
        self.set(a);
        self.get(a);
        self.load32(0);
        self.i32c(ShapeId::DENSE_ARRAY.0 as i32);
        self.e(&[0x46]);
        self.get(a);
        self.load8(26);
        self.i32c(i32::from(ObjectKind::Array.as_u8()));
        self.e(&[0x46, 0x71]);
        self.get(a);
        self.load32(4);
        self.abs32(area() + AREA_ARRAY_PROTO);
        self.e(&[0x46, 0x71]);
        self.if_(VOID);
        self.i32c(1);
        self.set(ok);
        self.end();
        self.end();
        self.end();
        ok
    }
    /// Reads `count` elements from dense `src` into i64 locals; `hit` is 0 on hole or sparse.
    fn read_dense_unpack_elems(&mut self, src: V, count: usize) -> (Vec<u32>, u32) {
        let outs: Vec<u32> = (0..count).map(|_| self.local(I64)).collect();
        for &loc in &outs {
            self.i64c(Value::UNDEFINED.to_bits());
            self.set(loc);
        }
        let hit = self.local(I32);
        self.i32c(1);
        self.set(hit);
        let a = self.addr(src);
        let e_id = self.local(I32);
        self.get(a);
        self.load32(8);
        self.tee(e_id);
        self.if_(VOID);
        self.read_dense_unpack_storage(e_id, &outs, hit);
        self.end();
        (outs, hit)
    }
    /// Populates `outs` from non-null elements slot `e_id`, clearing `hit` on sparse or holes.
    fn read_dense_unpack_storage(&mut self, e_id: u32, outs: &[u32], hit: u32) {
        let el = self.cx.el;
        let rec = self.local(I32);
        self.abs32(self.cx.abs.elements_slots);
        self.get(e_id);
        self.i32c(self.cx.abs.elements_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.set(rec);
        let tag = self.local(I32);
        self.get(rec);
        self.load8(el.tag);
        self.tee(tag);
        self.if_(VOID);
        self.get(tag);
        self.i32c(i32::from(el.values));
        self.e(&[0x4D]);
        self.get(tag);
        self.i32c(i32::from(el.inline_i32));
        self.e(&[0x46, 0x72]);
        self.get(tag);
        self.i32c(i32::from(el.inline_val));
        self.e(&[0x46, 0x72]);
        self.if_(VOID);
        self.read_dense_unpack_kind(rec, tag, outs, hit);
        self.else_();
        self.i32c(0);
        self.set(hit);
        self.end();
        self.end();
    }
    /// Dispatches dense `tag` to load each element into `outs` (keeping `undefined` past `len`).
    fn read_dense_unpack_kind(&mut self, rec: u32, tag: u32, outs: &[u32], hit: u32) {
        let el = self.cx.el;
        let (ptr, len) = (self.local(I32), self.local(I32));
        self.load_el_data(rec, tag, ptr, len);
        self.get(tag);
        self.i32c(i32::from(el.i32s));
        self.e(&[0x46]);
        self.get(tag);
        self.i32c(i32::from(el.inline_i32));
        self.e(&[0x46, 0x72]);
        self.if_(VOID);
        self.unpack_i32_elems(ptr, len, outs);
        self.else_();
        self.get(tag);
        self.i32c(i32::from(el.f64s));
        self.e(&[0x46]);
        self.if_(VOID);
        self.unpack_f64_elems(ptr, len, outs);
        self.else_();
        self.unpack_value_elems(ptr, len, outs, hit);
        self.end();
        self.end();
    }
    fn unpack_i32_elems(&mut self, ptr: u32, len: u32, outs: &[u32]) {
        for (k, &loc) in outs.iter().enumerate() {
            self.i32c(k as i32);
            self.get(len);
            self.e(&[0x49]);
            self.if_(VOID);
            self.get(ptr);
            self.load32((k * 4) as u32);
            self.e(&[0xAD]);
            self.i64c(TAG_INT32);
            self.e(&[0x84]);
            self.set(loc);
            self.end();
        }
    }
    fn unpack_f64_elems(&mut self, ptr: u32, len: u32, outs: &[u32]) {
        for (k, &loc) in outs.iter().enumerate() {
            self.i32c(k as i32);
            self.get(len);
            self.e(&[0x49]);
            self.if_(VOID);
            self.get(ptr);
            self.mem(0x2B, 3, (k * 8) as u32);
            let f = self.take(Rep::F64, T_NUM);
            self.tagged(f);
            self.set(loc);
            self.end();
        }
    }
    fn unpack_value_elems(&mut self, ptr: u32, len: u32, outs: &[u32], hit: u32) {
        for (k, &loc) in outs.iter().enumerate() {
            self.i32c(k as i32);
            self.get(len);
            self.e(&[0x49]);
            self.if_(VOID);
            self.get(ptr);
            self.load64((k * 8) as u32);
            self.tee(loc);
            self.i64c(Value::EMPTY.to_bits());
            self.e(&[0x51]);
            self.if_(VOID);
            self.i32c(0);
            self.set(hit);
            self.end();
            self.end();
        }
    }
}
