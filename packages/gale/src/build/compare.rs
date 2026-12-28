// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bit operations, comparisons, type tests and truth.
use super::*;

impl B<'_, '_> {
    /// `v` as the operand of a bitwise operation.
    pub(super) fn bit_operand(&mut self, v: V, seen: u16) -> V {
        const BIT_OK: u16 = T_NUM | T_UNDEF | T_NULL | T_BOOL;
        let t = self.ty(v);
        let want = if seen == 0 { t } else { seen };
        if t == T_INT || want == T_INT {
            return self.int(v);
        }
        if t & !(T_UNDEF | T_NULL) == 0 {
            return self.konst(Value::from_i32(0).to_bits());
        }
        if t == T_BOOL {
            self.push(v, Rep::Bool);
            return self.take(Rep::Int, T_INT);
        }
        if want == 0 || want & !T_NUM == 0 || want & !BIT_OK != 0 {
            let n = self.number(v);
            if self.dead {
                return v;
            }
            return self.int32_of(n);
        }
        let (raw, out) = (self.local(I64), self.local(I32));
        self.tagged(v);
        self.tee(raw);
        self.e(&[0x42, 48, 0x88, 0xA7]);
        self.i32c(0xFFFF);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(raw);
        self.e(&[0xA7]);
        self.set(out);
        self.else_();
        if want & T_F64 != 0 {
            self.get(raw);
            self.i64c(TAG_SPECIAL);
            self.e(&[0x54]);
            self.if_(VOID);
            self.get(raw);
            self.e(&[0xBF]);
            let f = self.take(Rep::F64, T_NUM);
            let i = self.int32_of(f);
            self.push(i, Rep::Int);
            self.set(out);
            self.else_();
            self.bit_special(raw, out, want);
            self.end();
        } else {
            self.bit_special(raw, out, want);
        }
        self.end();
        self.get(out);
        self.take(Rep::Int, T_INT)
    }
    /// Stores the integer of a boolean or nullish value that `want` allows, or guards.
    fn bit_special(&mut self, raw: u32, out: u32, want: u16) {
        if want & T_BOOL != 0 {
            self.get(raw);
            self.i64c(Value::TRUE.to_bits());
            self.e(&[0x51]);
            self.if_(VOID);
            self.i32c(1);
            self.set(out);
            self.else_();
            self.bit_zero(raw, out, want);
            self.end();
        } else {
            self.bit_zero(raw, out, want);
        }
    }
    /// Guards unless `raw` is one of the zero values in `want`, then stores 0.
    fn bit_zero(&mut self, raw: u32, out: u32, want: u16) {
        let mut any = false;
        for (bit, value) in [
            (T_UNDEF, Value::UNDEFINED),
            (T_NULL, Value::NULL),
            (T_BOOL, Value::FALSE),
        ] {
            if want & bit == 0 {
                continue;
            }
            if any {
                self.e(&[0x71]);
            }
            self.get(raw);
            self.i64c(value.to_bits());
            self.e(&[0x52]);
            any = true;
        }
        if any {
            self.guard("not a number");
        }
        self.i32c(0);
        self.set(out);
    }
    /// The lower 32 bits of a double without its fraction. Wasm has that for 64 bits, and only what
    /// is larger needs the engine.
    pub(super) fn int32_of(&mut self, n: V) -> V {
        const TWO_TO_63: f64 = 9_223_372_036_854_775_808.0;
        let out = self.local(I32);
        self.push(n, Rep::F64);
        self.e(&[0x99, 0x44]);
        self.e(&TWO_TO_63.to_le_bytes());
        self.e(&[0x63]);
        self.if_(VOID);
        self.push(n, Rep::F64);
        self.e(&[0xFC, 0x06, 0xA7]);
        self.set(out);
        self.else_();
        self.push(n, Rep::F64);
        self.call("h_toint32");
        self.set(out);
        self.end();
        self.get(out);
        self.take(Rep::Int, T_INT)
    }
    pub(super) fn bits(&mut self, i: &Ins, op: Bit, l: V, r: V, site: &Site) {
        const BIT_OK: u16 = T_NUM | T_UNDEF | T_NULL | T_BOOL;
        let ok = |t: u16, s: u16| {
            let m = if s == 0 { t } else { s };
            m != 0 && m & !BIT_OK == 0
        };
        if !ok(self.ty(l), site.a) || !ok(self.ty(r), site.b) {
            return self.slow_op(i);
        }
        let l = self.bit_operand(l, site.a);
        if self.dead {
            return;
        }
        let r = self.bit_operand(r, site.b);
        if self.dead {
            return;
        }
        let shift = self.cint(r).map(|n| n & 31);
        self.push(l, Rep::Int);
        self.push(r, Rep::Int);
        self.e(&[match op {
            Bit::And => 0x71,
            Bit::Or => 0x72,
            Bit::Xor => 0x73,
            Bit::Shl => 0x74,
            Bit::Shr => 0x75,
            Bit::Ushr => 0x76,
        }]);
        let v = self.take(Rep::Int, T_INT);
        if op == Bit::Ushr && site.r & R_OVERFLOW != 0 {
            self.push(v, Rep::Int);
            self.e(&[0xB8]);
            let v = self.take(Rep::F64, T_NUM);
            return self.set_reg(i.a, v);
        }
        if op == Bit::Ushr && shift.is_none_or(|n| n == 0) {
            self.push(v, Rep::Int);
            self.i32c(0);
            self.e(&[0x48]);
            self.guard("unsigned result past the integers");
        }
        self.set_reg(i.a, v);
    }
    /// Pushes `l < r` or `l <= r`. False when the operands need the engine.
    pub(super) fn less(&mut self, l: V, r: V, or_equal: bool, site: &Site) -> bool {
        let (sl, sr) = (
            if site.a == 0 { self.ty(l) } else { site.a },
            if site.b == 0 { self.ty(r) } else { site.b },
        );
        if sl == T_INT && sr == T_INT {
            let (l, r) = (self.int(l), self.int(r));
            if self.dead {
                return false;
            }
            self.push(l, Rep::Int);
            self.push(r, Rep::Int);
            self.e(&[if or_equal { 0x4C } else { 0x48 }]);
            true
        } else if (sl | sr) & !T_NUM == 0 && sl != 0 && sr != 0 {
            let (l, r) = (self.number(l), self.number(r));
            if self.dead {
                return false;
            }
            self.push(l, Rep::F64);
            self.push(r, Rep::F64);
            self.e(&[if or_equal { 0x65 } else { 0x63 }]);
            true
        } else if sl == T_STR && sr == T_STR {
            if !self.is_string(l) || !self.is_string(r) {
                return false;
            }
            let (li, ri) = (self.local(I32), self.local(I32));
            self.tagged(l);
            self.e(&[0xA7]);
            self.set(li);
            self.tagged(r);
            self.e(&[0xA7]);
            self.set(ri);
            self.get(li);
            self.get(ri);
            self.e(&[0x72]);
            self.i32c(129);
            self.e(&[0x49]);
            self.if_(I32);
            self.get(li);
            self.get(ri);
            self.e(&[0x6B]);
            self.else_();
            self.tagged(l);
            self.tagged(r);
            self.call("h_str_order");
            self.end();
            self.i32c(0);
            self.e(&[if or_equal { 0x4C } else { 0x48 }]);
            true
        } else {
            false
        }
    }
    /// Pushes how two numbers compare after `>>> 0`, with the instruction `op`. False when the
    /// operands need the engine.
    pub(super) fn less_unsigned(&mut self, l: V, r: V, op: u8, site: &Site) -> bool {
        if site.a == 0 || (site.a | site.b) & !T_NUM != 0 || site.b == 0 {
            return false;
        }
        let l = self.bit_operand(l, site.a);
        if self.dead {
            return false;
        }
        let r = self.bit_operand(r, site.b);
        if self.dead {
            return false;
        }
        self.push(l, Rep::Int);
        self.push(r, Rep::Int);
        self.e(&[op]);
        true
    }
    /// `l == r` as a boolean value, when that needs no conversions.
    pub(super) fn loose(&mut self, l: V, r: V, neg: bool, site: &Site) -> Option<V> {
        let nullish = T_UNDEF | T_NULL;
        let (tl, tr) = (self.ty(l), self.ty(r));
        if tl & !nullish == 0 || tr & !nullish == 0 {
            let x = if tr & !nullish == 0 { l } else { r };
            Some(self.is_nullish(x, nullish, neg))
        } else if (site.a == T_INT && site.b == T_INT)
            || (tl == T_OBJ && tr == T_OBJ)
            || (tl == T_STR && tr == T_STR)
        {
            Some(self.same(l, r, neg, site))
        } else if site.a == T_STR && site.b == T_STR {
            if !self.is_string(l) || !self.is_string(r) {
                return Some(l);
            }
            Some(self.same(l, r, neg, site))
        } else if (site.a == T_STR && site.b != 0 && site.b & !(T_STR | nullish) == 0)
            || (site.b == T_STR && site.a != 0 && site.a & !(T_STR | nullish) == 0)
        {
            let (maybe, str_side) = if site.a == T_STR { (r, l) } else { (l, r) };
            if !self.is_string(str_side) {
                return Some(l);
            }
            let t = self.ty(maybe);
            if t == T_STR {
                return Some(self.same(maybe, str_side, neg, site));
            }
            if t & !nullish == 0 {
                let b = if neg { Value::TRUE } else { Value::FALSE };
                return Some(self.konst(b.to_bits()));
            }
            let (raw, out) = (self.local(I64), self.local(I32));
            let before = self.st.clone();
            self.tag_is(maybe, 0xFFFA);
            self.if_(VOID);
            self.narrow(maybe, T_STR);
            let eq = self.same(maybe, str_side, neg, site);
            self.push(eq, Rep::Bool);
            self.set(out);
            self.st = State {
                ckpt: self.st.ckpt,
                ..before.clone()
            };
            self.else_();
            self.tagged(maybe);
            self.tee(raw);
            self.i64c(Value::UNDEFINED.to_bits());
            self.e(&[0x52]);
            self.get(raw);
            self.i64c(Value::NULL.to_bits());
            self.e(&[0x52]);
            self.e(&[0x71]);
            self.guard("not a string or nullish");
            self.i32c(i32::from(neg));
            self.set(out);
            self.end();
            self.get(out);
            Some(self.take(Rep::Bool, T_BOOL))
        } else if site.a == T_OBJ && site.b == T_OBJ {
            self.object(l);
            if self.dead {
                return Some(l);
            }
            self.object(r);
            if self.dead {
                return Some(l);
            }
            Some(self.same(l, r, neg, site))
        } else if site.a != 0 && site.b != 0 && (site.a | site.b) & !T_NUM == 0 {
            let l = self.number(l);
            if self.dead {
                return Some(l);
            }
            let r = self.number(r);
            if self.dead {
                return Some(l);
            }
            self.push(l, Rep::F64);
            self.push(r, Rep::F64);
            self.e(&[if neg { 0x62 } else { 0x61 }]);
            Some(self.take(Rep::Bool, T_BOOL))
        } else if let Some(v) = self.loose_const_str(l, r, neg, site) {
            Some(v)
        } else {
            self.same_objects(l, r, neg, site)
        }
    }
    /// `l == r` when one side is a constant string that `ToNumber` turns into `NaN`.
    fn loose_const_str(&mut self, l: V, r: V, neg: bool, site: &Site) -> Option<V> {
        let (s, o, o_site) = if self.non_numeric_const_str(r) {
            (r, l, site.a)
        } else if self.non_numeric_const_str(l) {
            (l, r, site.b)
        } else {
            return None;
        };
        const BAD: u16 = T_OBJ | T_EMPTY | T_BIG;
        let t = self.ty(o);
        if self.ty(s) != T_STR || t == 0 || t & !BAD == 0 || (o_site != 0 && o_site & BAD != 0) {
            return None;
        }
        if t & BAD != 0 {
            if self.nest > 0 {
                return None;
            }
            self.tag_is(o, 0xFFFD);
            if t & T_BIG != 0 {
                self.tag_is(o, 0xFFFC);
                self.e(&[0x72]);
            }
            if t & T_EMPTY != 0 {
                self.tagged(o);
                self.i64c(Value::EMPTY.to_bits());
                self.e(&[0x51, 0x72]);
            }
            self.guard("loose comparison with an object needs the interpreter");
            if self.dead {
                return Some(l);
            }
        }
        let t = t & !BAD;
        self.narrow(o, t);
        if t & T_STR == 0 {
            let b = if neg { Value::TRUE } else { Value::FALSE };
            return Some(self.konst(b.to_bits()));
        }
        Some(self.same(l, r, neg, site))
    }
    /// Whether `v` is a constant string that `ToNumber` turns into `NaN`.
    fn non_numeric_const_str(&self, v: V) -> bool {
        matches!(
            &self.vals[v as usize].def,
            Def::Str(_, text) if wind::builtins::number_ops::string_to_number(text).is_nan()
        )
    }
    /// `l == r` where both were objects, `null` or `undefined`. Objects are equal to themselves
    /// only, and the other two to each other.
    fn same_objects(&mut self, l: V, r: V, neg: bool, site: &Site) -> Option<V> {
        const SEEN: u16 = T_OBJ | T_UNDEF | T_NULL;
        if [site.a, site.b].iter().any(|&t| t == 0 || t & !SEEN != 0) {
            return None;
        }
        // The upper bits, which only `document.all` has in another way.
        let bits = |b: &mut Self, v: V| {
            let top = b.local(I32);
            b.tagged(v);
            b.e(&[0x42, 47, 0x88, 0xA7]);
            b.set(top);
            top
        };
        let mut nullish = Vec::new();
        for v in [l, r] {
            if self.ty(v) == T_OBJ {
                continue;
            }
            if self.ty(v) & SEEN == 0 {
                self.bail("not an object");
                return Some(l);
            }
            let top = bits(self, v);
            self.get(top);
            self.i32c(OBJECT_BITS);
            self.e(&[0x47]);
            self.get(top);
            self.i32c(NULLISH_BITS);
            self.e(&[0x47, 0x71]);
            self.guard("not an object");
            self.narrow(v, SEEN);
            nullish.push(top);
        }
        self.tagged(l);
        self.tagged(r);
        self.e(&[0x51]);
        if let [x, y] = nullish[..] {
            for top in [x, y] {
                self.get(top);
                self.i32c(NULLISH_BITS);
                self.e(&[0x46]);
            }
            self.e(&[0x71, 0x72]);
        }
        if neg {
            self.e(&[0x45]);
        }
        Some(self.take(Rep::Bool, T_BOOL))
    }
    /// `l === r` as a boolean value.
    pub(super) fn same(&mut self, l: V, r: V, neg: bool, site: &Site) -> V {
        for (t, s) in [(l, r), (r, l)] {
            if let (Def::TypeOf(x), Def::Str(_, text)) =
                (&self.vals[t as usize].def, &self.vals[s as usize].def)
                && let Some((mask, call)) = text_type(text)
            {
                let x = *x;
                if mask == T_UNDEF {
                    return self.is_nullish(x, mask, neg);
                }
                return self.is_type(x, mask, call, neg);
            }
        }
        let (tl, tr) = (self.ty(l), self.ty(r));
        let num = |t: u16| t & T_NUM != 0;
        // Different types are never equal, except integers and doubles.
        if tl & tr == 0 && !(num(tl) && num(tr)) {
            return self.konst(if neg { Value::TRUE } else { Value::FALSE }.to_bits());
        }
        if let (Def::Str(_, a), Def::Str(_, b)) =
            (&self.vals[l as usize].def, &self.vals[r as usize].def)
        {
            let equal = a == b;
            return self.konst(
                if equal != neg {
                    Value::TRUE
                } else {
                    Value::FALSE
                }
                .to_bits(),
            );
        }
        // Empty and one-byte ASCII strings have unique static bits, so bits compare exactly.
        for (x, s) in [(l, r), (r, l)] {
            if let Def::Str(_, text) = &self.vals[s as usize].def
                && let Some(bits) = static_short_bits(text)
            {
                self.tagged(x);
                self.i64c(bits);
                self.e(&[if neg { 0x52 } else { 0x51 }]);
                let v = self.take(Rep::Bool, T_BOOL);
                self.vals[v as usize].def = Def::Same(l, r, neg);
                return v;
            }
        }
        // A constant is one string per text, so an equal value has the same id or text; short
        // Latin-1 constants compare inline, the rest through the canonical id.
        for (x, s) in [(l, r), (r, l)] {
            if let Def::Str(_, text) = &self.vals[s as usize].def
                && self.cx.opt.facts
                && self.ty(x) & T_STR != 0
                && text.chars().all(|c| (c as u32) < 256)
            {
                let lit: Vec<u8> = text.chars().map(|c| c as u8).collect();
                if (1..=16).contains(&lit.len()) && !self.st.canon.contains_key(&x) {
                    self.eq_const_str(x, s, &lit);
                } else {
                    let w = self.canonical(x);
                    self.tagged(w);
                    self.tagged(s);
                    self.e(&[0x51]);
                }
                if neg {
                    self.e(&[0x45]);
                }
                let v = self.take(Rep::Bool, T_BOOL);
                self.vals[v as usize].def = Def::Same(l, r, neg);
                return v;
            }
        }
        if (tl == T_INT && tr == T_INT) || (site.a == T_INT && site.b == T_INT) {
            let (l, r) = (self.int(l), self.int(r));
            if self.dead {
                return l;
            }
            self.push(l, Rep::Int);
            self.push(r, Rep::Int);
            self.e(&[if neg { 0x47 } else { 0x46 }]);
        } else if tl == T_OBJ && tr == T_OBJ {
            self.push(l, Rep::Obj);
            self.push(r, Rep::Obj);
            self.e(&[if neg { 0x47 } else { 0x46 }]);
        } else if self.vals[l as usize].rep == Rep::F64 && self.vals[r as usize].rep == Rep::F64 {
            self.push(l, Rep::F64);
            self.push(r, Rep::F64);
            self.e(&[if neg { 0x62 } else { 0x61 }]);
        } else {
            let strings = tl & T_STR != 0 && tr & T_STR != 0;
            let numbers = (tl & T_F64 != 0 && num(tr)) || (tr & T_F64 != 0 && num(tl));
            let bigs = tl & T_BIG != 0 && tr & T_BIG != 0;
            if !strings && !numbers && !bigs {
                self.tagged(l);
                self.tagged(r);
                self.e(&[if neg { 0x52 } else { 0x51 }]);
            } else {
                self.same_slow(l, r, tl, tr);
                if neg {
                    self.e(&[0x45]);
                }
            }
        }
        let v = self.take(Rep::Bool, T_BOOL);
        self.vals[v as usize].def = Def::Same(l, r, neg);
        v
    }
    /// `x`, or the constant with the same text when it is a string.
    pub(super) fn canonical(&mut self, x: V) -> V {
        if let Some(&w) = self.st.canon.get(&x) {
            return w;
        }
        let out = self.local(I64);
        let (raw, word) = (self.local(I32), self.local(I32));
        let (rec, len, tag) = (self.local(I32), self.local(I32), self.local(I32));
        self.tagged(x);
        self.set(out);
        let only = self.ty(x) == T_STR;
        if !only {
            self.tag_is(x, 0xFFFA);
            self.if_(VOID);
        }
        // Static strings are canonical; a dynamic one checks its bit before calling.
        self.get(out);
        self.e(&[0xA7]);
        self.tee(raw);
        self.i32c(129);
        self.e(&[0x4F]);
        self.if_(VOID);
        self.get(raw);
        self.e(&[0x41, 6, 0x76]);
        self.tee(word);
        self.abs32(self.cx.abs.canonical_words_len);
        self.e(&[0x49]);
        self.if_(I32);
        self.abs32(self.cx.abs.canonical_words);
        self.get(word);
        self.e(&[0x41, 3, 0x74, 0x6A]);
        self.load64(0);
        self.get(raw);
        self.e(&[0xAD, 0x88, 0xA7, 0x41, 1, 0x71]);
        self.e(&[0x45]);
        self.else_();
        self.i32c(1);
        self.end();
        self.if_(VOID);
        let abs = self.cx.abs;
        // Length decides whether any canonical string can match this text.
        self.abs32(abs.strings);
        self.get(raw);
        self.i32c(128);
        self.e(&[0x6B]);
        self.i32c(abs.string_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(rec);
        self.load8(abs.string_tag);
        self.tee(tag);
        self.i32c(i32::from(abs.string_tag_short));
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(rec);
        self.load8(abs.string_short_len);
        self.e(&[0x41, 4, 0x76]);
        self.set(len);
        self.else_();
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_slice));
        self.e(&[0x46]);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_rope));
        self.e(&[0x46, 0x72]);
        self.if_(VOID);
        self.get(rec);
        self.load32(abs.string_view_len);
        self.set(len);
        self.else_();
        self.get(rec);
        self.load32(abs.string_len);
        self.set(len);
        self.end();
        self.end();
        // Empty is static and a single byte always has a canonical string.
        self.get(len);
        self.e(&[0x45]);
        self.if_(VOID);
        self.i64c(Value::from_string(StringId::EMPTY).to_bits());
        self.set(out);
        self.else_();
        self.get(len);
        self.i32c(2);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(out);
        self.call("h_canon");
        self.set(out);
        self.else_();
        // Only a length that holds a canonical string can match one.
        self.i32c(0);
        self.load64(abs.canon_len_mask);
        self.get(len);
        self.i32c(63);
        self.e(&[0x4B]);
        self.if_(I32);
        self.i32c(63);
        self.else_();
        self.get(len);
        self.end();
        self.e(&[0xAD, 0x88, 0xA7, 0x41, 1, 0x71]);
        self.if_(VOID);
        self.get(out);
        self.call("h_canon");
        self.set(out);
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
        if !only {
            self.end();
        }
        self.get(out);
        let w = self.take(Rep::Tagged, self.ty(x));
        self.st.canon.insert(x, w);
        w
    }
    /// Pushes 1 when string value `x` equals constant string `s`, whose bytes are `lit`.
    fn eq_const_str(&mut self, x: V, s: V, lit: &[u8]) {
        let xv = self.local(I64);
        self.tagged(x);
        self.tee(xv);
        self.tagged(s);
        self.e(&[0x51]);
        self.if_(I32);
        self.i32c(1);
        self.else_();
        if self.ty(x) != T_STR {
            self.get(xv);
            self.e(&[0x42, 48, 0x88, 0xA7]);
            self.i32c(0xFFFA);
            self.e(&[0x46]);
            self.if_(I32);
            self.str_eq_lit(xv, s, lit);
            self.else_();
            self.i32c(0);
            self.end();
        } else {
            self.str_eq_lit(xv, s, lit);
        }
        self.end();
    }
    /// Pushes 1 when tagged string `xv` equals constant `s`, whose bytes are `lit`.
    fn str_eq_lit(&mut self, xv: u32, s: V, lit: &[u8]) {
        let abs = self.cx.abs;
        let (raw, slot, tag) = (self.local(I32), self.local(I32), self.local(I32));
        self.get(xv);
        self.e(&[0xA7]);
        self.tee(raw);
        self.i32c(129);
        self.e(&[0x4F]);
        self.if_(I32);
        self.abs32(abs.strings);
        self.get(raw);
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
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_long));
        self.e(&[0x46, 0x72]);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_latin1));
        self.e(&[0x46, 0x72]);
        self.if_(I32);
        self.flat_eq_lit(slot, tag, lit);
        self.else_();
        self.view_eq_lit(xv, s, slot, tag, lit);
        self.end();
        self.else_();
        self.i32c(0);
        self.end();
    }
    /// Pushes 1 when flat 1-byte string `slot` with `tag` has the text `lit`.
    fn flat_eq_lit(&mut self, slot: u32, tag: u32, lit: &[u8]) {
        let abs = self.cx.abs;
        let (ptr, len) = (self.local(I32), self.local(I32));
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
        self.i32c(lit.len() as i32);
        self.e(&[0x46]);
        self.if_(I32);
        self.match_const_bytes(ptr, lit);
        self.else_();
        self.i32c(0);
        self.end();
    }
    /// Pushes 1 when slice, rope or UTF-16 string `slot` equals `s` with text `lit`.
    fn view_eq_lit(&mut self, xv: u32, s: V, slot: u32, tag: u32, lit: &[u8]) {
        let abs = self.cx.abs;
        let len = self.local(I32);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_slice));
        self.e(&[0x46]);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_rope));
        self.e(&[0x46, 0x72]);
        self.if_(VOID);
        self.get(slot);
        self.load32(abs.string_view_len);
        self.set(len);
        self.else_();
        self.get(slot);
        self.load32(abs.string_len);
        self.set(len);
        self.end();
        self.get(len);
        self.i32c(lit.len() as i32);
        self.e(&[0x46]);
        self.if_(I32);
        self.get(xv);
        self.tagged(s);
        self.call("h_strict_eq");
        self.else_();
        self.i32c(0);
        self.end();
    }
    /// Pushes 1 when the `lit.len()` bytes at `ptr` equal `lit`.
    fn match_const_bytes(&mut self, ptr: u32, lit: &[u8]) {
        let mut off = 0usize;
        let mut chunks = 0usize;
        while off < lit.len() {
            let left = lit.len() - off;
            if left >= 8 {
                let mut b = [0u8; 8];
                b.copy_from_slice(&lit[off..off + 8]);
                self.get(ptr);
                self.load64(off as u32);
                self.i64c(u64::from_le_bytes(b));
                self.e(&[0x51]);
                off += 8;
            } else if left >= 4 {
                let mut b = [0u8; 4];
                b.copy_from_slice(&lit[off..off + 4]);
                self.get(ptr);
                self.load32(off as u32);
                self.i32c(i32::from_le_bytes(b));
                self.e(&[0x46]);
                off += 4;
            } else if left >= 2 {
                let mut b = [0u8; 2];
                b.copy_from_slice(&lit[off..off + 2]);
                self.get(ptr);
                self.mem(0x2F, 1, off as u32);
                self.i32c(i32::from(u16::from_le_bytes(b)));
                self.e(&[0x46]);
                off += 2;
            } else {
                self.get(ptr);
                self.load8(off as u32);
                self.i32c(i32::from(lit[off]));
                self.e(&[0x46]);
                off += 1;
            }
            if chunks > 0 {
                self.e(&[0x71]);
            }
            chunks += 1;
        }
    }
    /// Equality of values whose bits can differ while they are equal.
    pub(super) fn same_slow(&mut self, l: V, r: V, tl: u16, tr: u16) {
        let (a, b) = (self.local(I64), self.local(I64));
        self.tagged(l);
        self.tee(a);
        self.tagged(r);
        self.tee(b);
        self.e(&[0x51]);
        self.if_(I32);
        if tl & T_F64 != 0 && tr & T_F64 != 0 {
            self.get(a);
            self.i64c(TAG_SPECIAL);
            self.e(&[0x54]);
            self.if_(I32);
            self.get(a);
            self.e(&[0xBF]);
            self.get(a);
            self.e(&[0xBF, 0x61]);
            self.else_();
            self.i32c(1);
            self.end();
        } else {
            self.i32c(1);
        }
        self.else_();
        let all_str = tl == T_STR && tr == T_STR;
        let all_big = tl == T_BIG && tr == T_BIG;
        let all_num = tl & !T_NUM == 0 && tr & !T_NUM == 0 && tl != 0 && tr != 0;
        let num = |t: u16| t & T_NUM != 0;
        let may_str = tl & T_STR != 0 && tr & T_STR != 0;
        let may_big = tl & T_BIG != 0 && tr & T_BIG != 0;
        let may_num = (tl & T_F64 != 0 && num(tr)) || (tr & T_F64 != 0 && num(tl));
        if all_str {
            self.same_strings(a, b);
        } else if all_big {
            self.get(a);
            self.get(b);
            self.call("h_strict_eq");
        } else if all_num {
            let (ta, tb) = (self.local(I32), self.local(I32));
            self.tag_of(a, ta);
            self.tag_of(b, tb);
            self.same_numbers(a, b, ta, tb);
        } else {
            let kinds = u8::from(may_str) | (u8::from(may_big) << 1) | (u8::from(may_num) << 2);
            if kinds == 0 {
                self.i32c(0);
            } else {
                let (ta, tb) = (self.local(I32), self.local(I32));
                self.tag_of(a, ta);
                self.tag_of(b, tb);
                self.same_kinds(a, b, ta, tb, kinds);
            }
        }
        self.end();
    }
    /// Stores the 16-bit NaN-box tag of `v` in `out`.
    fn tag_of(&mut self, v: u32, out: u32) {
        self.get(v);
        self.e(&[0x42, 48, 0x88, 0xA7]);
        self.set(out);
    }
    /// Stores the code-unit length of string `slot` with `tag` in `out`.
    fn emit_str_len(&mut self, slot: u32, tag: u32, out: u32) {
        let abs = self.cx.abs;
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_short));
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(slot);
        self.load8(abs.string_short_len);
        self.e(&[0x41, 4, 0x76]);
        self.set(out);
        self.else_();
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_slice));
        self.e(&[0x46]);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_rope));
        self.e(&[0x46, 0x72]);
        self.if_(VOID);
        self.get(slot);
        self.load32(abs.string_view_len);
        self.set(out);
        self.else_();
        self.get(slot);
        self.load32(abs.string_len);
        self.set(out);
        self.end();
        self.end();
    }
    /// Two strings with different bits compare lengths before asking the engine.
    fn same_strings(&mut self, a: u32, b: u32) {
        let abs = self.cx.abs;
        let (ra, rb) = (self.local(I32), self.local(I32));
        self.get(a);
        self.e(&[0xA7]);
        self.set(ra);
        self.get(b);
        self.e(&[0xA7]);
        self.set(rb);
        // A different pair with a static id never matches a dynamic string.
        self.get(ra);
        self.i32c(129);
        self.e(&[0x49]);
        self.get(rb);
        self.i32c(129);
        self.e(&[0x49, 0x72]);
        self.if_(I32);
        self.i32c(0);
        self.else_();
        let (sa, sb) = (self.local(I32), self.local(I32));
        let (ta, tb) = (self.local(I32), self.local(I32));
        for (raw, slot, tag) in [(ra, sa, ta), (rb, sb, tb)] {
            self.abs32(abs.strings);
            self.get(raw);
            self.i32c(128);
            self.e(&[0x6B]);
            self.i32c(abs.string_stride as i32);
            self.e(&[0x6C, 0x6A]);
            self.tee(slot);
            self.load8(abs.string_tag);
            self.set(tag);
        }
        let (la, lb) = (self.local(I32), self.local(I32));
        self.emit_str_len(sa, ta, la);
        self.emit_str_len(sb, tb, lb);
        self.get(la);
        self.get(lb);
        self.e(&[0x46]);
        self.if_(I32);
        self.get(ta);
        self.i32c(i32::from(abs.string_tag_short));
        self.e(&[0x46]);
        self.get(tb);
        self.i32c(i32::from(abs.string_tag_short));
        self.e(&[0x46, 0x71]);
        self.if_(I32);
        // Short text is zero-padded to 12 bytes, so equal lengths compare inline.
        for off in [abs.string_short_bytes, abs.string_short_bytes + 4] {
            self.get(sa);
            self.load64(off);
            self.get(sb);
            self.load64(off);
            self.e(&[0x51]);
        }
        self.e(&[0x71]);
        self.else_();
        self.get(a);
        self.get(b);
        self.call("h_strict_eq");
        self.end();
        self.else_();
        self.i32c(0);
        self.end();
        self.end();
    }
    /// Two numbers with different bits, compared as doubles.
    fn same_numbers(&mut self, a: u32, b: u32, ta: u32, tb: u32) {
        for (v, t) in [(a, ta), (b, tb)] {
            self.get(t);
            self.i32c(0xFFFF);
            self.e(&[0x46]);
            self.if_(F64);
            self.get(v);
            self.e(&[0xA7, 0xB7]);
            self.else_();
            self.get(v);
            self.e(&[0xBF]);
            self.end();
        }
        self.e(&[0x61]);
    }
    /// Tests each kind of unequal pair that can compare equal, in `kinds`.
    fn same_kinds(&mut self, a: u32, b: u32, ta: u32, tb: u32, kinds: u8) {
        if kinds & 1 != 0 {
            self.get(ta);
            self.i32c(0xFFFA);
            self.e(&[0x46]);
            self.get(tb);
            self.i32c(0xFFFA);
            self.e(&[0x46, 0x71]);
            self.if_(I32);
            self.same_strings(a, b);
            self.else_();
            self.same_kinds(a, b, ta, tb, kinds & !1);
            self.end();
        } else if kinds & 2 != 0 {
            self.get(ta);
            self.i32c(0xFFFC);
            self.e(&[0x46]);
            self.get(tb);
            self.i32c(0xFFFC);
            self.e(&[0x46, 0x71]);
            self.if_(I32);
            self.get(a);
            self.get(b);
            self.call("h_strict_eq");
            self.else_();
            self.same_kinds(a, b, ta, tb, kinds & !2);
            self.end();
        } else if kinds & 4 != 0 {
            for t in [ta, tb] {
                self.get(t);
                self.i32c(0xFFF9);
                self.e(&[0x49]);
                self.get(t);
                self.i32c(0xFFFF);
                self.e(&[0x46, 0x72]);
            }
            self.e(&[0x71]);
            self.if_(I32);
            self.same_numbers(a, b, ta, tb);
            self.else_();
            self.i32c(0);
            self.end();
        } else {
            self.i32c(0);
        }
    }
    /// `x == null` for both types in `mask`, `typeof x === "undefined"` for `T_UNDEF`.
    pub(super) fn is_nullish(&mut self, x: V, mask: u16, neg: bool) -> V {
        let known = self.is_type(x, mask, 0, neg);
        // A value that went through a check for objects cannot be the odd one.
        if self.ty(x) & (T_OBJ | T_EMPTY) == 0
            || self.ty(x) == T_OBJ
            || matches!(self.vals[known as usize].def, Def::Const(_))
        {
            return known;
        }
        self.push(known, Rep::Bool);
        self.is_hidden(x);
        if neg {
            self.e(&[0x45, 0x71]);
        } else {
            self.e(&[0x72]);
        }
        let v = self.take(Rep::Bool, T_BOOL);
        self.vals[v as usize].def = Def::IsType(x, mask, LOOSE, neg);
        v
    }
    /// Whether the type of `x` is in `mask`; for objects, `call` asks for callable (1) or other (2)
    /// ones.
    pub(super) fn is_type(&mut self, x: V, mask: u16, call: u8, neg: bool) -> V {
        let t = self.ty(x);
        let known_call = self.st.maps.get(&x).and_then(|ms| {
            let first = ms.first().and_then(|m| callable(*m));
            ms.iter()
                .all(|m| callable(*m) == first)
                .then_some(first)
                .flatten()
        });
        let object_ok = match (call, known_call) {
            (0, _) => Some(mask & T_OBJ != 0),
            (c, Some(k)) => Some(k == (c == 1)),
            _ => None,
        };
        let yes = |b: bool| if b != neg { Value::TRUE } else { Value::FALSE }.to_bits();
        if t & mask == 0 || (t & mask == T_OBJ && object_ok == Some(false)) {
            return self.konst(yes(false));
        }
        if t & !mask == 0 && (t & T_OBJ == 0 || object_ok == Some(true)) {
            return self.konst(yes(true));
        }
        let mut parts = 0;
        for (bit, tag) in [(T_STR, 0xFFFA), (T_SYM, 0xFFFB), (T_BIG, 0xFFFC)] {
            if mask & t & bit != 0 {
                self.tag_is(x, tag);
                parts += 1;
            }
        }
        for (bit, value) in [(T_UNDEF, Value::UNDEFINED), (T_NULL, Value::NULL)] {
            if mask & t & bit != 0 {
                self.tagged(x);
                self.i64c(value.to_bits());
                self.e(&[0x51]);
                parts += 1;
            }
        }
        if mask & t & T_BOOL != 0 {
            self.tagged(x);
            self.i64c(1);
            self.e(&[0x88]);
            self.i64c(Value::FALSE.to_bits() >> 1);
            self.e(&[0x51]);
            parts += 1;
        }
        if mask & t & T_NUM != 0 {
            self.tagged(x);
            self.i64c(0x0001_0000_0000_0000);
            self.e(&[0x7C]);
            self.i64c(0xFFFA_0000_0000_0000);
            self.e(&[0x54]);
            parts += 1;
        }
        if mask & t & T_OBJ != 0 && object_ok != Some(false) {
            if t != T_OBJ {
                self.is_object(x);
            }
            if object_ok.is_none() {
                if t != T_OBJ {
                    self.if_(I32);
                }
                self.is_callable(x);
                if call == 2 {
                    self.e(&[0x45]);
                }
                if t != T_OBJ {
                    self.else_();
                    self.i32c(0);
                    self.end();
                }
            } else if t == T_OBJ {
                self.i32c(1);
            }
            parts += 1;
        }
        for _ in 1..parts {
            self.e(&[0x72]);
        }
        if neg {
            self.e(&[0x45]);
        }
        let v = self.take(Rep::Bool, T_BOOL);
        self.vals[v as usize].def = Def::IsType(x, mask, call, neg);
        v
    }
    /// Pushes whether `x` is an object that is no `document.all`.
    pub(super) fn is_object(&mut self, x: V) {
        self.tagged(x);
        self.e(&[0x42, 47, 0x88, 0xA7]);
        self.i32c(OBJECT_BITS);
        self.e(&[0x46]);
    }
    /// Pushes whether `x` is a `document.all`, which scripts take for `undefined`.
    fn is_hidden(&mut self, x: V) {
        self.tagged(x);
        self.e(&[0x42, 47, 0x88, 0xA7]);
        self.i32c(OBJECT_BITS + 1);
        self.e(&[0x46]);
    }
    pub(super) fn tag_is(&mut self, x: V, tag: i32) {
        self.tagged(x);
        self.e(&[0x42, 48, 0x88, 0xA7]);
        self.i32c(tag);
        self.e(&[0x46]);
    }
    /// Closures and natives are callable, host objects when their flag says so. Works on any object
    /// id, checked by the caller.
    pub(super) fn is_callable(&mut self, x: V) {
        let (k, m) = (self.local(I32), self.local(I32));
        self.abs32(self.cx.abs.cells_ptr);
        self.tagged(x);
        self.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
        self.load32(24);
        self.tee(m);
        self.e(&[0x41, 16, 0x76]);
        self.i32c(255);
        self.e(&[0x71]);
        self.tee(k);
        self.i32c(3);
        self.e(&[0x46]);
        self.get(k);
        self.i32c(4);
        self.e(&[0x46, 0x72]);
        self.get(k);
        self.i32c(6);
        self.e(&[0x46]);
        self.get(m);
        self.e(&[0x41, 4, 0x76, 0x71, 0x72]);
    }
    /// Pushes whether `v` counts as true.
    pub(super) fn truthy(&mut self, v: V) {
        let t = self.ty(v);
        if t == T_BOOL {
            return self.push(v, Rep::Bool);
        }
        let rep = self.vals[v as usize].rep;
        if rep == Rep::Int || t == T_INT {
            self.push(v, Rep::Int);
            self.i32c(0);
            return self.e(&[0x47]);
        }
        if rep == Rep::F64 {
            // Neither zero nor NaN.
            self.push(v, Rep::F64);
            return self.e(&[0x99, 0x44, 0, 0, 0, 0, 0, 0, 0, 0, 0x64]);
        }
        if rep == Rep::Obj {
            return self.i32c(1);
        }
        let simple = T_UNDEF | T_NULL | T_OBJ | T_EMPTY;
        self.is_object(v);
        if t & !simple == 0 {
            return;
        }
        if t & !(simple | T_BOOL) == 0 {
            self.tagged(v);
            self.i64c(Value::TRUE.to_bits());
            return self.e(&[0x51, 0x72]);
        }
        self.if_(I32);
        self.i32c(1);
        self.else_();
        // `undefined`, `null` and booleans need no call either.
        self.tag_is(v, 0xFFF9);
        self.if_(I32);
        self.tagged(v);
        self.i64c(Value::TRUE.to_bits());
        self.e(&[0x51]);
        self.else_();
        let (tag, raw) = (self.local(I32), self.local(I32));
        self.tagged(v);
        self.e(&[0xA7]);
        self.set(raw);
        self.tagged(v);
        self.e(&[0x42, 48, 0x88, 0xA7]);
        self.set(tag);
        // Strings and i32 values are true unless their payload is zero.
        self.get(tag);
        self.i32c(0xFFFA);
        self.e(&[0x46]);
        self.if_(I32);
        self.get(raw);
        self.i32c(0);
        self.e(&[0x47]);
        self.else_();
        self.get(tag);
        self.i32c(0xFFFF);
        self.e(&[0x46]);
        self.if_(I32);
        self.get(raw);
        self.i32c(0);
        self.e(&[0x47]);
        self.else_();
        // Symbols are true, and an undetectable object is false.
        self.get(tag);
        self.i32c(0xFFFB);
        self.e(&[0x46]);
        self.if_(I32);
        self.i32c(1);
        self.else_();
        self.get(tag);
        self.i32c(0xFFFD);
        self.e(&[0x46]);
        self.if_(I32);
        self.i32c(0);
        self.else_();
        self.tagged(v);
        self.call("h_truthy");
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
        self.end();
    }
}

/// Tagged bits of an empty or one-byte ASCII literal; other text returns `None`.
fn static_short_bits(text: &str) -> Option<u64> {
    let id = match text.as_bytes() {
        [] => StringId::EMPTY,
        [byte] if *byte < 128 => StringId(u32::from(*byte) + 1),
        _ => return None,
    };
    Some(Value::from_string(id).to_bits())
}
