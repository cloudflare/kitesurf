// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Properties, elements and allocation.
use super::*;

/// Places in a site's direct-mapped cache when it has more than four ways.
const SPREAD_SLOTS: u32 = 16;
/// Odd multiplier that keeps prototype numbers spaced by slab sizes in separate places.
const SPREAD_MUL: u32 = 0xEC3E_433B;
/// Whether `s` is the text of an array index: `"0"` or digits without a leading zero, below
/// `u32::MAX`.
fn is_array_index(s: &str) -> bool {
    if s.is_empty() || s.len() > 10 || (s != "0" && s.starts_with('0')) {
        return false;
    }
    s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<u32>().is_ok_and(|i| i != u32::MAX)
}

impl B<'_, '_> {
    pub(super) fn name_at(&self, ic: usize) -> Option<Rc<str>> {
        let f = self.frames.last().expect("a frame").f;
        self.cx.fun(f).ic_names.get(ic).and_then(|n| n.clone())
    }
    /// The place of a private member in the cache of its instruction, if it is one.
    fn private_place_at(&self, ic: usize) -> Option<u32> {
        let f = self.frames.last().expect("a frame").f;
        self.cx.fun(f).body.ic_atom(ic).and_then(private_place_atom)
    }
    /// Maps the receiver can have here: what earlier checks proved, else what visit 1 saw.
    /// The number of that name in the link data, for helpers.
    pub(super) fn name_id(&mut self, ic: usize) -> Option<i32> {
        Some(self.cx.name_id(self.name_at(ic)?) as i32)
    }
    pub(super) fn maps_for(&mut self, v: V, site: &Site) -> Option<Vec<M>> {
        let seen: Option<Vec<M>> = if site.many || site.maps.is_empty() {
            None
        } else {
            let maps: Option<Vec<M>> = site.maps.iter().map(|m| self.cx.map(*m)).collect();
            maps.map(with_sizes)
        };
        match (self.st.maps.get(&v), seen) {
            (Some(k), Some(s)) if k.len() > 1 => {
                let both: Vec<M> = k.iter().copied().filter(|m| s.contains(m)).collect();
                Some(if both.is_empty() { k.clone() } else { both })
            }
            (Some(k), _) => Some(k.clone()),
            (None, s) => s,
        }
    }
    pub(super) fn is_string(&mut self, v: V) -> bool {
        let t = self.ty(v);
        if t == T_STR {
            return true;
        }
        if t & T_STR == 0 {
            self.bail("not a string");
            return false;
        }
        self.tagged(v);
        self.e(&[0x42, 48, 0x88, 0xA7]);
        self.i32c(0xFFFA);
        self.e(&[0x47]);
        self.guard("not a string");
        self.st.ty.insert(v, T_STR);
        true
    }
    /// Reads a property without the engine's lookup, or `None` when it has to be asked.
    pub(super) fn get_prop(&mut self, obj: V, site: &Site, ic: usize) -> Option<V> {
        if matches!(
            self.vals[obj as usize].def,
            Def::VirtualClosure { .. } | Def::VirtualBoundFn { .. }
        ) {
            let obj = self.make_real(obj);
            if self.dead {
                return None;
            }
            return self.get_prop(obj, site, ic);
        }
        let Some(name) = self.name_at(ic) else {
            if site.r & R_ENGINE != 0 {
                return None;
            }
            let place = self.private_place_at(ic)?;
            if !self.cx.opt.alloc {
                return None;
            }
            let obj = if matches!(
                self.vals[obj as usize].def,
                Def::VirtualObj { .. } | Def::VirtualClosure { .. } | Def::VirtualBoundFn { .. }
            ) {
                self.make_real(obj)
            } else {
                obj
            };
            self.closure_id();
            self.tagged(obj);
            self.i32c(i32::from(place as u16));
            let dict_only = !site.maps.is_empty() && site.maps.iter().all(|m| m.0 == 1);
            if dict_only {
                self.call("h_get_private");
            } else {
                self.op1(0x10, self.cx.call_any + 8);
            }
            let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
            self.tagged(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("private read needs the interpreter");
            return Some(v);
        };
        let is_virtual = matches!(
            self.vals[obj as usize].def,
            Def::VirtualObj { .. } | Def::VirtualClosure { .. } | Def::VirtualBoundFn { .. }
        );
        if site.r & R_ENGINE != 0 && !is_virtual {
            return None;
        }
        if let (Def::VirtualArray(elems, _), "length") = (&self.vals[obj as usize].def, &*name) {
            let len = elems.len() as i32;
            return Some(self.konst(Value::from_i32(len).to_bits()));
        }
        let virtual_obj = match &self.vals[obj as usize].def {
            Def::VirtualObj { proto, props, .. } => {
                let found = props.iter().find(|(k, _)| **k == *name).map(|(_, ev)| *ev);
                Some((*proto, found))
            }
            _ => None,
        };
        if let Some((proto, found)) = virtual_obj {
            if let Some(ev) = found {
                if matches!(
                    self.vals[ev as usize].def,
                    Def::VirtualArray(..)
                        | Def::VirtualSplit { .. }
                        | Def::VirtualObj { .. }
                        | Def::VirtualClosure { .. }
                        | Def::VirtualBoundFn { .. }
                ) {
                    let obj = self.make_real(obj);
                    return self.get_prop(obj, site, ic);
                }
                return Some(ev);
            }
            if !is_array_index(&name) && self.cx.opt.facts && self.object_proto_lacks(proto, &name)
            {
                let name_id = self.cx.name_id(name.clone());
                let at = self.cx.places(1);
                let out = self.local(I64);
                self.i32c(0);
                self.load64(at + 8);
                self.i64c(u64::MAX);
                self.e(&[0x52]);
                self.if_(VOID);
                self.i32c(0);
                self.load64(at + 16);
                self.set(out);
                self.else_();
                self.i32c(at as i32);
                self.i32c(1);
                self.abs32(area() + AREA_OBJECT_PROTO);
                self.i32c(name_id as i32);
                self.i32c(0);
                self.call("h_fill_get");
                self.set(out);
                self.end();
                self.get(out);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("a prototype changed");
                self.get(out);
                return Some(self.take(Rep::Tagged, T_ANY & !T_EMPTY));
            }
            let obj = self.make_real(obj);
            return self.get_prop(obj, site, ic);
        }
        let unresolved = self.unresolved(site);
        if (site.many || site.maps.iter().any(|m| m.0 == 1) || unresolved)
            && !self.st.maps.contains_key(&obj)
            && site.a == T_OBJ
            && self.cx.opt.alloc
        {
            if !site.many && site.maps.iter().all(|m| m.0 == 1) {
                return self.dict_get(obj, ic, false);
            }
            return self.get_any(obj, ic);
        }
        if let (Def::Keys(rec), "length") = (&self.vals[obj as usize].def, &*name) {
            let rec = *rec;
            self.get(rec);
            self.load32(0);
            return Some(self.take(Rep::Int, T_INT));
        }
        if &*name == "length" {
            if site.a == T_STR {
                if !self.is_string(obj) {
                    return None;
                }
                let len = self.str_len(obj);
                self.get(len);
                return Some(self.take(Rep::Int, T_INT));
            }
            if site.a == T_STR | T_OBJ && self.cx.opt.alloc {
                if self.ty(obj) == T_STR {
                    let len = self.str_len(obj);
                    self.get(len);
                    return Some(self.take(Rep::Int, T_INT));
                }
                if self.ty(obj) & T_STR != 0 && self.ty(obj) & T_OBJ != 0 {
                    if let Some(v) = self.length_str_obj(obj, site, ic) {
                        return Some(v);
                    }
                    if self.dead {
                        return None;
                    }
                }
            }
            if site.a & !T_OBJ != 0 && self.ty(obj) != T_OBJ {
                return self.get_prop_mixed(obj, site, ic);
            }
            if let Some(v) = self.length_obj(obj, site, ic, &name) {
                return Some(v);
            }
            if self.dead {
                return None;
            }
            return self.get_prop_mixed(obj, site, ic);
        }
        if is_array_index(&name) || &*name == "NaN" || &*name == "Infinity" {
            return None;
        }
        if site.a == T_STR || self.ty(obj) == T_STR {
            return self.string_method(obj, ic);
        }
        if site.a == T_STR | T_OBJ
            && self.cx.opt.alloc
            && self.ty(obj) & T_STR != 0
            && self.ty(obj) & T_OBJ != 0
            && let Some(maps) = self.maps_for(obj, site)
            && self.object_ok(&maps, &name)
        {
            if let Some(v) = self.str_obj_prop(obj, &maps, &name, ic, site) {
                return Some(v);
            }
            if self.dead {
                return None;
            }
        }
        if site.a & !T_OBJ != 0 && self.ty(obj) != T_OBJ {
            return self.get_prop_mixed(obj, site, ic);
        }
        let Some(maps) = self.maps_for(obj, site) else {
            return self.get_prop_mixed(obj, site, ic);
        };
        if !self.object_ok(&maps, &name) {
            if self.cx.opt.alloc
                && self.comes_back("read needs the interpreter")
                && self.any_ok(&maps, &name)
            {
                return self.get_any(obj, ic);
            }
            return None;
        }
        self.get_prop_obj(obj, &maps, &name, ic, site)
    }
    /// Whether a shape is dynamic and has no path that this build can make again.
    fn unresolved(&self, site: &Site) -> bool {
        let paths = &self.cx.shape_paths;
        site.maps
            .iter()
            .any(|m| m.0 >= 6 && paths.get(m.0 as usize - 6).is_none_or(|p| p.is_none()))
    }
    /// Whether `h_get_any` answers every map here without sending the read back to the engine.
    fn any_ok(&mut self, maps: &[M], name: &str) -> bool {
        maps.iter().all(|m| {
            let kind = meta_kind(*m);
            !(2..5).contains(&m.0)
                && !matches!(kind, 6 | 7)
                && (kind != 19 || name == "length")
                && (kind != 3
                    || !matches!(name, "name" | "length" | "prototype")
                    || self.cx.slot(*m, name).is_some())
        })
    }
    /// Whether the object path can read `name` from these maps, with the engine only as fallback.
    fn obj_can(&mut self, obj: V, site: &Site, name: &str) -> bool {
        let Some(maps) = self.maps_for(obj, site) else {
            return site.maps.iter().all(|m| !matches!(meta_kind(*m), 6 | 7));
        };
        if name == "length" {
            if maps.iter().all(|m| meta_kind(*m) == 2 && m.0 != 1) {
                return true;
            }
            if maps
                .iter()
                .all(|m| meta_kind(*m) == 19 && m.0 != 1 && self.cx.slot(*m, name).is_none())
            {
                return true;
            }
            if self.mixed_ok(&maps, name) {
                return true;
            }
        }
        self.object_ok(&maps, name) || self.any_ok(&maps, name)
    }
    /// `length` of an object, from its maps or the runtime cache.
    fn length_obj(&mut self, obj: V, site: &Site, ic: usize, name: &str) -> Option<V> {
        let Some(maps) = self.maps_for(obj, site) else {
            return if self.cx.opt.alloc {
                self.get_any(obj, ic)
            } else {
                None
            };
        };
        if maps.iter().all(|m| meta_kind(*m) == 2 && m.0 != 1) {
            self.check_maps(obj, &maps);
            if self.dead {
                return None;
            }
            let len = self.array_len(obj);
            self.get(len);
            return Some(self.take(Rep::Int, T_INT));
        }
        if maps
            .iter()
            .all(|m| meta_kind(*m) == 19 && m.0 != 1 && self.cx.slot(*m, name).is_none())
        {
            self.check_maps(obj, &maps);
            if self.dead {
                return None;
            }
            let len = self.typed_len(obj);
            self.get(len);
            return Some(self.take(Rep::Int, T_INT));
        }
        if let Some(v) = self.mixed_length(obj, &maps, ic) {
            return Some(v);
        }
        if self.dead {
            return None;
        }
        if self.object_ok(&maps, name) {
            return self.get_prop_obj(obj, &maps, name, ic, site);
        }
        if self.cx.opt.alloc && self.any_ok(&maps, name) {
            return self.get_any(obj, ic);
        }
        None
    }
    /// A named read of an object, from its maps or the runtime cache.
    fn prop_obj(&mut self, obj: V, site: &Site, ic: usize, name: &str) -> Option<V> {
        let Some(maps) = self.maps_for(obj, site) else {
            return if self.cx.opt.alloc {
                self.get_any(obj, ic)
            } else {
                None
            };
        };
        if self.object_ok(&maps, name) {
            return self.get_prop_obj(obj, &maps, name, ic, site);
        }
        if self.cx.opt.alloc && self.any_ok(&maps, name) {
            return self.get_any(obj, ic);
        }
        None
    }
    /// A named read whose receiver can be an object or a non-nullish primitive.
    fn get_prop_mixed(&mut self, obj: V, site: &Site, ic: usize) -> Option<V> {
        const PRIMS: u16 = T_STR | T_NUM | T_BOOL | T_SYM;
        if site.a & T_OBJ == 0
            || site.a & PRIMS == 0
            || site.a & !(T_OBJ | PRIMS) != 0
            || site.r & R_ENGINE != 0
            || !self.cx.opt.alloc
        {
            return None;
        }
        let name = self.name_at(ic)?;
        let name: &str = &name;
        if is_array_index(name) || name == "NaN" || name == "Infinity" {
            return None;
        }
        if !self.comes_back("read needs the interpreter") {
            return None;
        }
        let t = self.ty(obj);
        let prim = site.a & PRIMS & t;
        let do_str = prim & T_STR != 0;
        let do_num = prim & T_NUM != 0 && name != "length";
        let do_obj = site.a & T_OBJ != 0 && t & T_OBJ != 0;
        if do_obj && !do_str && !do_num && t == T_OBJ {
            return if name == "length" {
                self.length_obj(obj, site, ic, name)
            } else {
                self.prop_obj(obj, site, ic, name)
            };
        }
        if !do_obj && !do_num && do_str && t == T_STR {
            if name == "length" {
                let len = self.str_len(obj);
                self.get(len);
                return Some(self.take(Rep::Int, T_INT));
            }
            return self.string_method(obj, ic);
        }
        if !do_obj && !do_str && do_num && t & !T_NUM == 0 {
            return self.number_method(obj, ic);
        }
        let do_obj = do_obj && self.obj_can(obj, site, name);
        if !do_obj && !do_str && !do_num {
            return None;
        }
        let before = self.st.clone();
        let out = self.local(I64);
        self.i64c(SENTINEL);
        self.set(out);
        let mut ends = 0;
        if do_str {
            self.tag_is(obj, 0xFFFA);
            self.if_(VOID);
            ends += 1;
            self.st.ty.insert(obj, T_STR);
            if name == "length" {
                let len = self.str_len(obj);
                self.get(len);
                self.e(&[0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
                self.set(out);
            } else {
                self.proto_prop(ic, "h_fill_str", out);
            }
            self.st = State {
                ckpt: self.st.ckpt,
                ..before.clone()
            };
        }
        if do_num {
            if ends > 0 {
                self.else_();
            }
            self.is_number(obj);
            self.if_(VOID);
            ends += 1;
            self.st.ty.insert(obj, T_NUM);
            self.proto_prop(ic, "h_fill_num", out);
            self.st = State {
                ckpt: self.st.ckpt,
                ..before.clone()
            };
        }
        if do_obj {
            if ends > 0 {
                self.else_();
            }
            self.is_object(obj);
            self.if_(VOID);
            ends += 1;
            self.st.ty.insert(obj, T_OBJ);
            let v = if name == "length" {
                self.length_obj(obj, site, ic, name)
            } else {
                self.prop_obj(obj, site, ic, name)
            };
            if let Some(v) = v {
                self.tagged(v);
                self.set(out);
            }
            self.st = State {
                ckpt: self.st.ckpt,
                ..before.clone()
            };
        }
        for _ in 0..ends {
            self.end();
        }
        self.st = State {
            ckpt: self.st.ckpt,
            ..before
        };
        if self.dead {
            return None;
        }
        self.get(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("read needs the interpreter");
        self.get(out);
        Some(self.take(Rep::Tagged, T_ANY))
    }
    /// Pushes whether `x` is a number.
    fn is_number(&mut self, x: V) {
        self.tagged(x);
        self.i64c(0x0001_0000_0000_0000);
        self.e(&[0x7C]);
        self.i64c(0xFFFA_0000_0000_0000);
        self.e(&[0x54]);
    }
    /// Sets `out` to the prototype property `fill` answers, or `SENTINEL` otherwise.
    fn proto_prop(&mut self, ic: usize, fill: &str, out: u32) {
        let Some(name) = self.name_id(ic) else {
            return;
        };
        let at = self.cx.places(1);
        self.abs32(at + 8);
        self.if_(VOID);
        self.i32c(at as i32);
        self.i32c(name);
        self.call(fill);
        self.set(out);
        self.else_();
        self.i32c(0);
        self.load64(at + 16);
        self.set(out);
        self.end();
    }
    /// Whether the object path can handle these maps and this name.
    fn object_ok(&mut self, maps: &[M], name: &str) -> bool {
        let ta_exotic = matches!(name, "length" | "NaN" | "Infinity" | "-Infinity")
            || name
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_digit() || *b == b'-' || *b == b'+');
        if maps.is_empty()
            || maps.iter().any(|m| {
                m.0 == 1
                    || (2..5).contains(&m.0)
                    || matches!(meta_kind(*m), 6 | 7)
                    || (meta_kind(*m) == 19 && ta_exotic)
            })
        {
            return false;
        }
        // A function makes `name`, `length` and `prototype` when something first asks.
        !matches!(name, "name" | "length" | "prototype")
            || !maps
                .iter()
                .any(|m| self.cx.slot(*m, name).is_none() && (meta_kind(*m) != 1 || m.0 == 5))
    }
    /// A named read of a receiver that may be a string or an object.
    fn str_obj_prop(
        &mut self,
        obj: V,
        maps: &[M],
        name: &str,
        ic: usize,
        site: &Site,
    ) -> Option<V> {
        let before = self.st.clone();
        let out = self.local(I64);
        self.tag_is(obj, 0xFFFA);
        self.if_(VOID);
        self.st.ty.insert(obj, T_STR);
        let mut ok = match self.string_method(obj, ic) {
            Some(v) => {
                self.tagged(v);
                self.set(out);
                true
            }
            None => false,
        };
        self.st = State {
            ckpt: self.st.ckpt,
            ..before.clone()
        };
        self.else_();
        self.object(obj);
        if self.dead {
            ok = false;
        } else if let Some(v) = self.get_prop_obj(obj, maps, name, ic, site) {
            self.tagged(v);
            self.set(out);
        } else {
            ok = false;
        }
        self.st = State {
            ckpt: self.st.ckpt,
            ..before
        };
        self.end();
        if !ok || self.dead {
            return None;
        }
        self.get(out);
        Some(self.take(Rep::Tagged, T_ANY))
    }
    /// A named property of an object with known maps, from its slot or its prototype.
    fn get_prop_obj(
        &mut self,
        obj: V,
        maps: &[M],
        name: &str,
        ic: usize,
        site: &Site,
    ) -> Option<V> {
        let places: Vec<Option<Place>> = maps.iter().map(|m| self.cx.slot(*m, name)).collect();
        // The comparison for an inherited property covers the shape.
        let mut shapes = Vec::new();
        let later = places.iter().all(Option::is_none).then_some(&mut shapes);
        let left = self.check_most(obj, maps, later);
        if self.dead {
            return None;
        }
        let pairs: Vec<(M, Option<Place>)> = maps
            .iter()
            .copied()
            .zip(places)
            .filter(|(m, _)| left.contains(m))
            .collect();
        if pairs.is_empty() {
            return None;
        }
        if pairs.iter().all(|(_, p)| *p == pairs[0].1) {
            // Classes with the same shape have different methods, so their number counts too.
            // Several shapes may share an inherited value through different prototypes.
            let count = shapes_in(&left);
            let ways = count
                .max(site.targets.len())
                .max(if count > 1 { 4 } else { 1 });
            return Some(match pairs[0].1 {
                Some(p) => self.load_place(obj, p),
                None => self.inherited(obj, ic, 0, ways, &shapes),
            });
        }
        // Several maps with the property in different places.
        let place_of = |m: M| pairs.iter().find(|x| x.0 == m).and_then(|x| x.1);
        let groups = Self::by(&left, place_of);
        let out = self.local(I64);
        let (a, shape) = (self.addr(obj), self.local(I32));
        self.get(a);
        self.load32(0);
        self.set(shape);
        let n = groups.len();
        // Every arm starts from the same facts, and none of what an arm learns holds after it.
        let before = self.st.clone();
        for (k, (p, maps)) in groups.iter().enumerate() {
            if k + 1 < n {
                self.map_is(a, shape, maps, &left);
                self.if_(VOID);
            }
            match p {
                Some(p) => {
                    let (base, off) = self.place_ptr(obj, *p);
                    self.get(base);
                    self.load64(off);
                }
                None => {
                    let v = self.inherited(obj, ic, 0, shapes_in(maps), &[]);
                    self.tagged(v);
                }
            }
            self.set(out);
            self.st = State {
                ckpt: self.st.ckpt,
                ..before.clone()
            };
            if k + 1 < n {
                self.else_();
            }
        }
        for _ in 1..n {
            self.end();
        }
        self.get(out);
        Some(self.take(Rep::Tagged, T_ANY))
    }
    /// Code-unit length of a string from its `StringId`.
    pub(super) fn str_len(&mut self, obj: V) -> u32 {
        let abs = self.cx.abs;
        let (len, slot, tag) = (self.local(I32), self.local(I32), self.local(I32));
        self.tagged(obj);
        self.e(&[0xA7]);
        self.tee(slot);
        self.i32c(129);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(slot);
        self.i32c(0);
        self.e(&[0x47]);
        self.set(len);
        self.else_();
        self.abs32(abs.strings);
        self.get(slot);
        self.i32c(128);
        self.e(&[0x6B]);
        self.i32c(abs.string_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(slot);
        self.load8(abs.string_tag);
        self.tee(tag);
        self.i32c(i32::from(abs.string_tag_short));
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(slot);
        self.load8(abs.string_short_len);
        self.e(&[0x41, 4, 0x76]);
        self.set(len);
        self.else_();
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_slice));
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(slot);
        self.load32(abs.string_view_len);
        self.set(len);
        self.else_();
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_rope));
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(slot);
        self.load32(abs.string_view_len);
        self.set(len);
        self.else_();
        // Every other live kind (long, Latin-1, UTF-16) keeps its length at `string_len`.
        self.get(slot);
        self.load32(abs.string_len);
        self.set(len);
        self.end();
        self.end();
        self.end();
        self.end();
        len
    }
    /// A named read where receivers have many shapes, or are dictionaries.
    pub(super) fn get_any(&mut self, obj: V, ic: usize) -> Option<V> {
        let name = self.name_id(ic)?;
        self.object(obj);
        if self.dead {
            return None;
        }
        self.tagged(obj);
        self.i32c(name);
        self.op1(0x10, self.cx.call_any + 6);
        let v = self.take(Rep::Tagged, T_ANY);
        self.tagged(v);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("read needs the interpreter");
        Some(v)
    }
    /// Reads an own property of a dictionary, or its getter, at the position where this site last
    /// found the name.
    pub(super) fn dict_get(&mut self, obj: V, ic: usize, getter: bool) -> Option<V> {
        let name = self.name_id(ic)?;
        self.object(obj);
        if self.dead {
            return None;
        }
        let abs = self.cx.abs;
        let cell = self.cx.cell(8);
        let (a, d, out) = (self.addr(obj), self.local(I32), self.local(I64));
        self.i64c(SENTINEL);
        self.set(out);
        self.get(a);
        self.load32(0);
        self.i32c(1);
        self.e(&[0x46]);
        self.if_(VOID);
        self.abs32(abs.dicts);
        self.get(a);
        self.load32(12);
        self.i32c(abs.dict_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(d);
        self.load32(abs.dict_count);
        self.abs32(cell);
        self.e(&[0x4B]);
        self.if_(VOID);
        self.get(d);
        self.load32(abs.dict_entries);
        self.abs32(cell);
        self.i32c(abs.entry_size as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(d);
        self.load32(abs.entry_atom);
        self.i32c(1);
        self.e(&[0x6A]);
        self.abs32(cell + 4);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(d);
        self.load8(abs.entry_flags);
        self.i32c(i32::from(PropertyFlags::ACCESSOR.0));
        self.e(&[0x71]);
        if !getter {
            self.e(&[0x45]);
        }
        self.if_(VOID);
        self.get(d);
        self.load64(abs.entry_value);
        self.set(out);
        self.end();
        self.end();
        self.end();
        self.end();
        self.get(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.if_(VOID);
        if self.improve {
            self.spoiled();
        }
        self.i32c(cell as i32);
        self.tagged(obj);
        self.i32c(name);
        self.i32c(i32::from(getter));
        self.call("h_dict_get");
        self.set(out);
        self.end();
        self.get(out);
        let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        self.tagged(v);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("dictionary read needs the interpreter");
        Some(v)
    }
    /// A read that visit 1 saw go through one getter. False when it must be left to the engine.
    pub(super) fn getter(&mut self, i: &Ins, obj: V, site: &Site) -> Res<bool> {
        if site.r & R_ENGINE == 0
            || !self.cx.opt.direct
            || site.a == 0
            || matches!(
                self.vals[obj as usize].def,
                Def::VirtualObj { .. } | Def::VirtualClosure { .. } | Def::VirtualBoundFn { .. }
            )
        {
            return Ok(false);
        }
        let Some(name) = self.name_id(i.c) else {
            return Ok(false);
        };
        let dict = site.maps.iter().all(|m| m.0 == 1);
        let inline = match site.targets[..] {
            [Target::Fn(_)] => {
                !site.many
                    && site.a == T_OBJ
                    && !site.maps.is_empty()
                    && !(dict && site.r & R_INHERITED != 0)
            }
            _ => false,
        };
        if !inline {
            self.flush(i);
            self.push_frames(i.next);
            self.tagged(obj);
            let f = self.frames.last().expect("a frame").f;
            self.i32c(name);
            self.call("h_read");
            let max = u32::from(self.cx.fun(f).body.max_regs);
            self.after_call_at(i.a, self.win() + max);
            return Ok(true);
        }
        let target = site.targets[0];
        // Shaped receivers must lack the property themselves, which their shape in the cache says.
        if !dict && site.maps.iter().any(|m| m.0 == 1) {
            return Ok(false);
        }
        let want = match target {
            Target::Native(n) => n | 1 << 31,
            t => match self.cx.target_fn(t) {
                Some(g) => self.cx.meta_of(g) as u32 + 1,
                None => return Ok(false),
            },
        };
        self.object(obj);
        if self.dead {
            return Ok(true);
        }
        if dict {
            let Some(g) = self.cx.target_fn(target) else {
                return Ok(false);
            };
            let Some(fv) = self.dict_get(obj, i.c, true) else {
                return Ok(true);
            };
            if !self.check_callee(fv, &Callee::Fn(g), Expect::Any) || self.dead {
                return Ok(true);
            }
            let f = self.frames.last().expect("a frame").f;
            let window = self.win() + u32::from(self.cx.fun(f).body.max_regs);
            if !self.call_known(i, g, fv, obj, &[], window, false)? {
                self.slow_op(i);
            }
            return Ok(true);
        }
        // Shaped own accessors store the getter (or AccessorPair cell) in each instance's own slot.
        // Reading it directly avoids aliasing distinct closures per instance and enables inlining.
        if site.r & R_INHERITED == 0
            && let Some(prop_name) = self.name_at(i.c)
            && let Some(maps) = self.maps_for(obj, site)
            && maps
                .iter()
                .all(|&m| self.cx.accessor_slot(m, &prop_name).is_some())
        {
            let Some(g) = self.cx.target_fn(target) else {
                return Ok(false);
            };
            let left = self.check_maps(obj, &maps);
            if self.dead {
                return Ok(true);
            }
            let groups = Self::by(&left, |m| {
                self.cx
                    .accessor_slot(m, &prop_name)
                    .expect("checked accessor slot")
            });
            let fv = self.read_accessor_getter(obj, &left, &groups);
            if self.dead {
                return Ok(true);
            }
            if !self.check_callee(fv, &Callee::Fn(g), Expect::Any) || self.dead {
                return Ok(true);
            }
            let f = self.frames.last().expect("a frame").f;
            let window = self.win() + u32::from(self.cx.fun(f).body.max_regs);
            if !self.call_known(i, g, fv, obj, &[], window, false)? {
                self.slow_op(i);
            }
            return Ok(true);
        }
        // One cache entry serves one shape, so with several the site keeps one entry for each.
        let f = self.frames.last().expect("a frame").f;
        let ask = self
            .improve
            .then(|| self.cx.question(Question::Getter, name as u32, want));
        let fv = self.placed(
            obj,
            false,
            shapes_in(&site.maps),
            &[],
            ask,
            |b, at, ways| {
                b.i32c(at as i32);
                b.i32c(ways as i32);
                b.push(obj, Rep::Obj);
                b.i32c(name);
                b.i32c(want as i32);
                b.call("h_fill_getter");
                "another getter"
            },
        );
        let Some(g) = self.cx.target_fn(target) else {
            return Ok(false);
        };
        let max = u32::from(self.cx.fun(f).body.max_regs);
        let window = self.win() + max;
        if self.call_known(i, g, fv, obj, &[], window, false)? {
            return Ok(true);
        }
        self.slow_op(i);
        Ok(true)
    }
    /// Loads the getter `Value` from shaped own accessor slot(s) for `obj`.
    pub(super) fn read_accessor_getter(
        &mut self,
        obj: V,
        left: &[M],
        groups: &[((Place, bool), Vec<M>)],
    ) -> V {
        let emit_load = |b: &mut Self, place: Place, is_pair: bool| {
            let (base, off) = b.place_ptr(obj, place);
            b.get(base);
            b.load64(off);
            if is_pair {
                let raw = b.local(I64);
                b.set(raw);
                b.get(raw);
                b.i64c(32);
                b.e(&[0x88, 0xA7]);
                b.i32c((TAG_OBJECT >> 32) as i32);
                b.e(&[0x46]);
                b.if_(I64);
                let gid = b.local(I32);
                b.abs32(b.cx.abs.cells_ptr);
                b.get(raw);
                b.e(&[0xA7, 0x41, 4, 0x74, 0x6A]);
                b.load32(16);
                b.tee(gid);
                b.if_(I64);
                b.get(gid);
                b.e(&[0xAD]);
                b.i64c(TAG_OBJECT);
                b.e(&[0x84]);
                b.else_();
                b.i64c(Value::UNDEFINED.to_bits());
                b.end();
                b.else_();
                b.i64c(Value::UNDEFINED.to_bits());
                b.end();
            }
        };
        if let &[((place, is_pair), _)] = groups {
            emit_load(self, place, is_pair);
            return self.take(Rep::Tagged, T_ANY);
        }
        let out = self.local(I64);
        let (a, shape) = (self.addr(obj), self.local(I32));
        self.get(a);
        self.load32(0);
        self.set(shape);
        let n = groups.len();
        let before = self.st.clone();
        for (k, ((place, is_pair), maps)) in groups.iter().enumerate() {
            if k + 1 < n {
                self.map_is(a, shape, maps, left);
                self.if_(VOID);
            }
            emit_load(self, *place, *is_pair);
            self.set(out);
            self.st = State {
                ckpt: self.st.ckpt,
                ..before.clone()
            };
            if k + 1 < n {
                self.else_();
            }
        }
        for _ in 1..n {
            self.end();
        }
        self.get(out);
        self.take(Rep::Tagged, T_ANY)
    }
    /// A write that visit 1 saw go through one setter. False when left to the engine.
    pub(super) fn setter(&mut self, i: &Ins, obj: V, val: V, site: &Site) -> Res<bool> {
        if site.r & R_ENGINE == 0
            || !self.cx.opt.direct
            || site.a != T_OBJ
            || site.many
            || site.maps.is_empty()
            || !matches!(site.targets[..], [Target::Fn(_)])
            || matches!(
                self.vals[obj as usize].def,
                Def::VirtualObj { .. } | Def::VirtualClosure { .. } | Def::VirtualBoundFn { .. }
            )
            || site.maps.iter().any(|m| m.0 == 1)
        {
            return Ok(false);
        }
        let Some(name) = self.name_id(i.c) else {
            return Ok(false);
        };
        let Some(g) = self.cx.target_fn(site.targets[0]) else {
            return Ok(false);
        };
        let want = self.cx.meta_of(g) as u32 + 1;
        self.object(obj);
        if self.dead {
            return Ok(true);
        }
        let f = self.frames.last().expect("a frame").f;
        let ask = self
            .improve
            .then(|| self.cx.question(Question::Setter, name as u32, want));
        let fv = self.placed(
            obj,
            false,
            shapes_in(&site.maps),
            &[],
            ask,
            |b, at, ways| {
                b.i32c(at as i32);
                b.i32c(ways as i32);
                b.push(obj, Rep::Obj);
                b.i32c(name);
                b.i32c(want as i32);
                b.call("h_fill_setter");
                "another setter"
            },
        );
        let max = u32::from(self.cx.fun(f).body.max_regs);
        let window = self.win() + max;
        self.call_known_to(i, g, fv, obj, &[val], window, false, None)
    }
    pub(super) fn load_place(&mut self, obj: V, p: Place) -> V {
        let key = (obj, Self::slot_key(p));
        if let Some(&v) = self.st.loads.get(&key) {
            return v;
        }
        let (base, off) = self.place_ptr(obj, p);
        self.get(base);
        self.load64(off);
        let v = self.take(Rep::Tagged, T_ANY);
        if self.cx.opt.facts {
            self.st.loads.insert(key, v);
        }
        v
    }
    /// A property that the receiver's map lacks. `want` is what `h_fill_get` must find there, or 0.
    pub(super) fn inherited(
        &mut self,
        obj: V,
        ic: usize,
        want: u32,
        ways: usize,
        shapes: &[u32],
    ) -> V {
        self.inherited_by(obj, false, ic, want, ways, shapes)
    }
    pub(super) fn inherited_by(
        &mut self,
        obj: V,
        dict: bool,
        ic: usize,
        want: u32,
        ways: usize,
        shapes: &[u32],
    ) -> V {
        let name = self.name_id(ic).expect("named property");
        let ask = (self.improve && !dict)
            .then(|| self.cx.question(Question::Inherited, name as u32, want));
        self.placed(obj, dict, ways, shapes, ask, |b, at, ways| {
            b.i32c(at as i32);
            b.i32c(ways as i32);
            b.push(obj, Rep::Obj);
            b.i32c(name);
            b.i32c(want as i32);
            b.call("h_fill_get");
            "inherited property is not cacheable"
        })
    }
    /// Pushes the address of the direct-mapped place of `word` in the places at `at`.
    fn spread_slot(&mut self, at: u32, word: u32) {
        self.get(word);
        self.i64c(32);
        self.e(&[0x88, 0xA7]);
        self.i32c(SPREAD_MUL as i32);
        self.e(&[0x6C]);
        self.i32c(28);
        self.e(&[0x76]);
        self.get(word);
        self.e(&[0xA7, 0x73]);
        self.i32c((SPREAD_SLOTS - 1) as i32);
        self.e(&[0x71]);
        self.i32c(4);
        self.e(&[0x74]);
        self.i32c(at as i32 + 8);
        self.e(&[0x6A]);
    }
    /// What a site remembers for the shape and prototype of `obj`, or for this very object with
    /// `dict`. Else `fill` pushes it, or `SENTINEL`, and names the reason for giving up. The object
    /// has one of `shapes` already if there are none.
    pub(super) fn placed(
        &mut self,
        obj: V,
        dict: bool,
        ways: usize,
        shapes: &[u32],
        ask: Option<u32>,
        fill: impl FnOnce(&mut Self, u32, u32) -> &'static str,
    ) -> V {
        // Above four ways a scan thrashes: use a direct-mapped table the helpers fill by the
        // hash of the word.
        let spread = ways > 4;
        let slots = if spread {
            SPREAD_SLOTS
        } else {
            ways.clamp(1, 4) as u32
        };
        let probes = if spread { 1 } else { slots };
        let at = self.cx.places(slots);
        let (word, out) = (self.local(I64), self.local(I64));
        if dict {
            self.push(obj, Rep::Obj);
            self.e(&[0xAD]);
        } else {
            let a = self.addr(obj);
            self.get(a);
            self.load64(0);
        }
        self.set(word);
        let lasts = self.local(I32);
        if let Some(q) = ask {
            self.i32c(1);
            self.set(lasts);
            self.unless_noted(q, word, out);
        }
        for k in 0..probes {
            self.get(word);
            if spread {
                self.spread_slot(at, word);
                self.load64(0);
            } else {
                self.i32c(0);
                self.load64(at + 8 + 16 * k);
            }
            self.e(&[0x51]);
            self.if_(VOID);
            // Only objects of these shapes get into the places.
            if self.improve && !shapes.is_empty() {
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
            }
            if spread {
                self.spread_slot(at, word);
                self.load64(8);
            } else {
                self.i32c(0);
                self.load64(at + 16 + 16 * k);
            }
            self.set(out);
            self.else_();
        }
        for (k, &shape) in shapes.iter().enumerate() {
            self.get(word);
            self.e(&[0xA7]);
            self.i32c(shape as i32);
            self.e(&[0x47]);
            if k > 0 {
                self.e(&[0x71]);
            }
        }
        if !shapes.is_empty() {
            self.guard("other map");
        }
        let why = fill(self, at, slots);
        self.tee(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard(why);
        if ask.is_some() {
            // What the engine does not watch is not in the places, and may be something else soon.
            if spread {
                self.get(word);
                self.spread_slot(at, word);
                self.load64(0);
                self.e(&[0x51]);
            } else {
                for k in 0..slots {
                    self.get(word);
                    self.i32c(0);
                    self.load64(at + 8 + 16 * k);
                    self.e(&[0x51]);
                    if k > 0 {
                        self.e(&[0x72]);
                    }
                }
            }
            self.set(lasts);
        }
        (0..probes).for_each(|_| self.end());
        if let Some(q) = ask {
            self.end();
            self.get(lasts);
            self.if_(VOID);
            self.get(word);
            self.get(out);
            self.op1(crate::opt::NOTE, q);
            self.else_();
            self.spoiled();
            self.end();
        }
        self.st.canon.retain(|k, v| k == v);
        self.get(out);
        self.take(Rep::Tagged, T_ANY)
    }
    /// The number of an array's record of elements, in a local.
    fn record_of(&mut self, obj: V) -> u32 {
        let (a, e) = (self.addr(obj), self.local(I32));
        self.get(a);
        self.load32(8);
        self.set(e);
        e
    }
    /// Pushes the address of an array's elements, or leaves `e` 0 when it has none. The caller
    /// closes the `if`.
    pub(super) fn elements(&mut self, obj: V, e: u32) {
        let a = self.addr(obj);
        self.get(a);
        self.load32(8);
        self.tee(e);
        self.if_(VOID);
        self.abs32(self.cx.abs.elements_slots);
        self.get(e);
        self.i32c(self.cx.abs.elements_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.set(e);
    }
    /// Length of an array whose map is known. Works for every dense kind.
    /// Whether a mix of these maps can read `name` as an array, typed array or ordinary object.
    fn mixed_ok(&mut self, maps: &[M], name: &str) -> bool {
        maps.len() >= 2
            && maps.iter().all(|m| {
                (meta_kind(*m) == 2 && m.0 != 1)
                    || (meta_kind(*m) == 19 && m.0 != 1 && self.cx.slot(*m, name).is_none())
                    || (meta_kind(*m) == 1 && m.0 != 1 && !(2..5).contains(&m.0))
            })
    }
    /// `length` of something that is an array, typed array, or ordinary object across calls.
    fn mixed_length(&mut self, obj: V, maps: &[M], ic: usize) -> Option<V> {
        let name = self.name_at(ic)?;
        let name: &str = &name;
        let array = |m: &M| meta_kind(*m) == 2 && m.0 != 1;
        if !self.mixed_ok(maps, name) {
            return None;
        }
        let left = self.check_maps(obj, maps);
        if self.dead {
            return None;
        }
        // 1 = dense array, 2 = typed array, 0 = ordinary object with optional own slot.
        let groups = Self::by(&left, |m| {
            if array(&m) {
                (1u8, None)
            } else if meta_kind(m) == 19 {
                (2u8, None)
            } else {
                (0u8, self.cx.slot(m, name))
            }
        });
        let out = self.local(I64);
        let (a, shape) = (self.addr(obj), self.local(I32));
        self.get(a);
        self.load32(0);
        self.set(shape);
        let before = self.st.clone();
        for (k, ((kind, place), maps)) in groups.iter().enumerate() {
            if k + 1 < groups.len() {
                self.map_is(a, shape, maps, &left);
                self.if_(VOID);
            }
            if *kind == 1 {
                let len = self.array_len(obj);
                self.get(len);
                self.e(&[0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
            } else if *kind == 2 {
                let len = self.typed_len(obj);
                self.get(len);
                self.e(&[0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
            } else if let Some(place) = place {
                let (base, off) = self.place_ptr(obj, *place);
                self.get(base);
                self.load64(off);
            } else {
                let v = self.inherited(obj, ic, 0, shapes_in(maps), &[]);
                self.tagged(v);
            }
            self.set(out);
            self.st = State {
                ckpt: self.st.ckpt,
                ..before.clone()
            };
            if k + 1 < groups.len() {
                self.else_();
            }
        }
        for _ in 1..groups.len() {
            self.end();
        }
        self.get(out);
        Some(self.take(Rep::Tagged, T_ANY))
    }
    /// `length` of a receiver that is a string or an array, typed array or plain object.
    fn length_str_obj(&mut self, obj: V, site: &Site, ic: usize) -> Option<V> {
        let maps = self.maps_for(obj, site)?;
        if maps.is_empty() {
            return None;
        }
        let name = self.name_at(ic)?;
        let name: &str = &name;
        let arrays = maps.iter().all(|m| meta_kind(*m) == 2 && m.0 != 1);
        let typed = maps
            .iter()
            .all(|m| meta_kind(*m) == 19 && m.0 != 1 && self.cx.slot(*m, name).is_none());
        let mixed = maps.len() >= 2
            && maps.iter().all(|m| {
                (meta_kind(*m) == 2 && m.0 != 1)
                    || (meta_kind(*m) == 19 && m.0 != 1 && self.cx.slot(*m, name).is_none())
                    || (meta_kind(*m) == 1 && m.0 != 1 && !(2..5).contains(&m.0))
            });
        if !arrays && !typed && !mixed {
            return None;
        }
        let int = arrays || typed;
        let (before, out) = (self.st.clone(), self.local(if int { I32 } else { I64 }));
        self.tag_is(obj, 0xFFFA);
        self.if_(VOID);
        let len = self.str_len(obj);
        self.get(len);
        if int {
            self.set(out);
        } else {
            self.e(&[0xAD]);
            self.i64c(TAG_INT32);
            self.e(&[0x84]);
            self.set(out);
        }
        self.st = State {
            ckpt: self.st.ckpt,
            ..before.clone()
        };
        self.else_();
        self.object(obj);
        let mut ok = !self.dead;
        if ok && arrays {
            self.check_maps(obj, &maps);
            ok = !self.dead;
            if ok {
                let len = self.array_len(obj);
                self.get(len);
                self.set(out);
            }
        } else if ok && typed {
            self.check_maps(obj, &maps);
            ok = !self.dead;
            if ok {
                let len = self.typed_len(obj);
                self.get(len);
                self.set(out);
            }
        } else if ok {
            match self.mixed_length(obj, &maps, ic) {
                Some(v) if !self.dead => {
                    self.tagged(v);
                    self.set(out);
                }
                _ => ok = false,
            }
        }
        self.st = State {
            ckpt: self.st.ckpt,
            ..before
        };
        self.end();
        if !ok {
            return None;
        }
        self.get(out);
        Some(self.take(
            if int { Rep::Int } else { Rep::Tagged },
            if int { T_INT } else { T_ANY },
        ))
    }
    pub(super) fn array_len(&mut self, obj: V) -> u32 {
        if let Some(&(_, len)) = self.st.arrays.get(&obj) {
            return len;
        }
        let el = self.cx.el;
        let (e, tag, len) = (self.local(I32), self.local(I32), self.local(I32));
        let about = self.improve.then(|| {
            let (q, about) = (
                self.cx.question(Question::Length, 0, 0),
                self.record_of(obj),
            );
            self.unless_noted(q, about, len);
            (q, about)
        });
        self.i32c(0);
        self.set(len);
        self.elements(obj, e);
        self.get(e);
        self.load8(el.tag);
        self.tee(tag);
        self.if_(VOID);
        self.get(tag);
        self.i32c(el.inline_i32 as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(e);
        self.load8(el.inline_i32_len);
        self.set(len);
        self.else_();
        self.get(tag);
        self.i32c(el.inline_val as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.i32c(1);
        self.set(len);
        self.else_();
        self.get(tag);
        self.i32c(el.values as i32);
        self.e(&[0x4B]);
        self.guard("sparse array");
        self.get(e);
        self.load32(el.len);
        self.set(len);
        self.end();
        self.end();
        self.end();
        self.end();
        if let Some((q, about)) = about {
            self.noted(q, about, len);
        }
        if self.cx.opt.facts {
            self.st.arrays.insert(obj, (None, len));
        }
        len
    }
    /// Loads an array record's `(ptr, len)` ending at the same byte so V8 drops one bounds check.
    /// The optimizer reads the wrapped 64-bit pointer as `Kind::Data` too.
    pub(super) fn load_el_ptr_len(&mut self, e: u32, ptr: u32, len: u32) {
        let el = self.cx.el;
        if el.ptr + 4 == el.len {
            self.get(e);
            self.load32(el.len);
            self.set(len);
            self.get(e);
            self.load64(el.ptr);
            self.e(&[0xA7]);
            self.set(ptr);
        } else if el.len + 4 == el.ptr {
            self.get(e);
            self.load32(el.ptr);
            self.set(ptr);
            self.get(e);
            self.load64(el.len);
            self.e(&[0xA7]);
            self.set(len);
        } else {
            self.get(e);
            self.load32(el.ptr);
            self.set(ptr);
            self.get(e);
            self.load32(el.len);
            self.set(len);
        }
    }
    /// Pushes whether `tag` names a packed or inline dense elements kind.
    fn dense_tag_ok(&mut self, tag: u32) {
        let el = self.cx.el;
        self.get(tag);
        self.i32c(el.values as i32);
        self.e(&[0x4D]);
        self.get(tag);
        self.i32c(el.inline_i32 as i32);
        self.e(&[0x46, 0x72]);
        self.get(tag);
        self.i32c(el.inline_val as i32);
        self.e(&[0x46, 0x72]);
    }
    /// Pushes whether `tag` names dense `kind` elements, packed or inline.
    fn el_tag_is(&mut self, tag: u32, kind: ArrayKind) {
        let el = self.cx.el;
        self.get(tag);
        self.i32c(el.tag_of(kind) as i32);
        self.e(&[0x46]);
        let inline = match kind {
            ArrayKind::Int => el.inline_i32,
            ArrayKind::Values => el.inline_val,
            ArrayKind::Float => return,
        };
        self.get(tag);
        self.i32c(inline as i32);
        self.e(&[0x46, 0x72]);
    }
    /// Loads data pointer and length of a dense elements record `e` with tag byte `tag`.
    pub(super) fn load_el_data(&mut self, e: u32, tag: u32, ptr: u32, len: u32) {
        let el = self.cx.el;
        self.get(tag);
        self.i32c(el.inline_i32 as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(e);
        self.i32c(el.inline_i32_data as i32);
        self.e(&[0x6A]);
        self.set(ptr);
        self.get(e);
        self.load8(el.inline_i32_len);
        self.set(len);
        self.else_();
        self.get(tag);
        self.i32c(el.inline_val as i32);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(e);
        self.i32c(el.inline_val_data as i32);
        self.e(&[0x6A]);
        self.set(ptr);
        self.i32c(1);
        self.set(len);
        self.else_();
        self.load_el_ptr_len(e, ptr, len);
        self.end();
        self.end();
    }
    /// Loads data pointer and length of dense `kind` elements, packed or inline.
    fn dense_data(&mut self, obj: V, kind: ArrayKind) -> (u32, u32) {
        let el = self.cx.el;
        let (e, tag, ptr, len) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        self.i32c(0);
        self.set(ptr);
        self.i32c(0);
        self.set(len);
        self.elements(obj, e);
        self.get(e);
        self.load8(el.tag);
        self.tee(tag);
        self.if_(VOID);
        self.el_tag_is(tag, kind);
        self.e(&[0x45]);
        self.guard("array of another kind");
        self.load_el_data(e, tag, ptr, len);
        self.end();
        self.end();
        (ptr, len)
    }
    /// Data pointer and length of a packed dense array of `kind`.
    pub(super) fn array_data(&mut self, obj: V, kind: ArrayKind) -> (u32, u32) {
        if let Some(&(Some((have, ptr)), len)) = self.st.arrays.get(&obj) {
            if have == kind {
                return (ptr, len);
            }
            self.bail("array of another kind");
            return (0, 0);
        }
        let el = self.cx.el;
        let (e, ptr, len) = (self.local(I32), self.local(I32), self.local(I32));
        let about = self.improve.then(|| {
            let start = self.cx.question(Question::Elements, kind as u32, 0);
            let length = self.cx.question(Question::Length, 0, 0);
            let about = self.record_of(obj);
            for (k, q) in [start, length].into_iter().enumerate() {
                self.get(about);
                self.op1(crate::opt::KNOWN, q);
                if k > 0 {
                    self.e(&[0x71]);
                }
            }
            self.if_(VOID);
            for (q, to) in [(start, ptr), (length, len)] {
                self.get(about);
                self.op1(crate::opt::RECALL, q);
                self.set(to);
            }
            self.else_();
            (start, length, about)
        });
        let tag = self.local(I32);
        self.i32c(0);
        self.set(ptr);
        self.i32c(0);
        self.set(len);
        self.elements(obj, e);
        self.get(e);
        self.load8(el.tag);
        self.set(tag);
        self.el_tag_is(tag, kind);
        self.e(&[0x45]);
        self.guard("array of another kind");
        self.load_el_data(e, tag, ptr, len);
        self.end();
        if let Some((start, length, about)) = about {
            self.get(about);
            self.get(len);
            self.op1(crate::opt::NOTE, length);
            self.get(about);
            self.get(ptr);
            self.op1(crate::opt::NOTE, start);
            self.end();
        }
        if self.cx.opt.facts {
            self.st.arrays.insert(obj, (Some((kind, ptr)), len));
        }
        (ptr, len)
    }
    /// Probes the integer-keyed named cache for key `k` on cell `a`, leaving `slot` or -2.
    pub(super) fn int_named_probe(&mut self, a: u32, k: u32, slot: u32) {
        let (shape, known, entry) = (self.local(I32), self.local(I64), self.local(I32));
        self.i32c(-3);
        self.set(slot);
        self.get(a);
        self.load32(0);
        self.set(shape);
        self.get(shape);
        self.e(&[0xAD, 0x42, 32, 0x86]);
        self.get(k);
        self.e(&[0xAD, 0x84]);
        self.set(known);
        self.get(shape);
        self.i32c(0x9E37_79B1u32 as i32);
        self.e(&[0x6C]);
        self.get(k);
        self.i32c(0x85EB_CA6Bu32 as i32);
        self.e(&[0x6C, 0x73, 0x41, 24, 0x76, 0x41, 4, 0x74]);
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
    /// Reads slot `off` of cell `a` into `out` when it holds a value, not a hole.
    fn read_named_slot(&mut self, a: u32, off: u32, out: u32) {
        let (cap, aux, val) = (self.local(I32), self.local(I32), self.local(I64));
        self.i64c(Value::EMPTY.to_bits());
        self.set(val);
        self.get(a);
        self.load8(27);
        self.set(cap);
        self.get(off);
        self.get(cap);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(a);
        self.get(off);
        self.e(&[0x41, 3, 0x74, 0x6A]);
        self.load64(32);
        self.set(val);
        self.else_();
        self.get(a);
        self.load32(12);
        self.tee(aux);
        self.i32c(0);
        self.e(&[0x47]);
        self.if_(VOID);
        self.abs32(self.cx.abs.cells_ptr);
        self.get(aux);
        self.i32c(!15);
        self.e(&[0x71, 0x6A]);
        self.get(off);
        self.get(cap);
        self.e(&[0x6B, 0x41, 3, 0x74, 0x6A]);
        self.load64(0);
        self.set(val);
        self.end();
        self.end();
        self.get(val);
        self.i64c(Value::EMPTY.to_bits());
        self.e(&[0x52]);
        self.if_(VOID);
        self.get(val);
        self.set(out);
        self.end();
    }
    /// Reads `obj[key]` from the integer-keyed named cache of an ordinary object with a dynamic
    /// shape and no dense elements; falls back to the keyed-read stub when it misses.
    fn get_int_named(&mut self, obj: V, key: V, site: &Site) -> Option<V> {
        let out = self.local(I64);
        self.i64c(SENTINEL);
        self.set(out);
        let a = self.addr(obj);
        let k = self.local(I32);
        self.push(key, Rep::Int);
        self.set(k);
        let slot = self.local(I32);
        self.get(k);
        self.i32c(0);
        self.e(&[0x4E]);
        self.if_(VOID);
        self.get(a);
        self.load32(8);
        self.e(&[0x45]);
        self.if_(VOID);
        self.int_named_probe(a, k, slot);
        self.get(slot);
        self.i32c(-3);
        self.e(&[0x49]);
        self.if_(VOID);
        self.read_named_slot(a, slot, out);
        self.else_();
        self.get(slot);
        self.i32c(-2);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(a);
        self.load32(4);
        self.e(&[0x45]);
        self.if_(VOID);
        self.i64c(Value::UNDEFINED.to_bits());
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
            self.i64c(Value::UNDEFINED.to_bits());
            self.set(out);
            self.end();
            self.end();
            self.end();
        }
        self.end();
        self.end();
        self.end();
        self.end();
        self.get(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.if_(VOID);
        self.tagged(obj);
        self.tagged(key);
        let dict_only = !site.maps.is_empty() && site.maps.iter().all(|m| m.0 == 1);
        if site.b & T_INT != 0 && !dict_only {
            self.op1(0x10, self.cx.call_any + 2);
        } else {
            self.call("h_get_elem");
        }
        self.set(out);
        self.end();
        self.get(out);
        let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        self.tagged(v);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("keyed read needs the interpreter");
        Some(v)
    }
    /// Reads an element from a dense array of one known kind.
    fn get_dense_one(&mut self, obj: V, key: V, kind: ArrayKind, out: bool) -> Option<V> {
        let (ptr, len) = if !out {
            self.array_data(obj, kind)
        } else if let Some(&(Some((have, ptr)), len)) = self.st.arrays.get(&obj)
            && have == kind
        {
            (ptr, len)
        } else {
            self.dense_data(obj, kind)
        };
        if self.dead {
            return None;
        }
        self.push(key, Rep::Int);
        self.get(len);
        self.e(&[0x4F]);
        if out {
            let v = self.local(I64);
            match kind {
                ArrayKind::Values => {
                    self.if_(I64);
                    self.i64c(Value::EMPTY.to_bits());
                    self.else_();
                    self.get(ptr);
                    self.push(key, Rep::Int);
                    self.e(&[0x41, 3, 0x74, 0x6A]);
                    self.load64(0);
                    self.end();
                    self.tee(v);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x51]);
                    self.if_(VOID);
                    if self.improve {
                        self.spoiled();
                    }
                    self.tagged(obj);
                    self.push(key, Rep::Int);
                    self.call("h_no_element");
                    self.tee(v);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("array needs the interpreter");
                    self.end();
                }
                ArrayKind::Int | ArrayKind::Float => {
                    self.if_(VOID);
                    if self.improve {
                        self.spoiled();
                    }
                    self.tagged(obj);
                    self.push(key, Rep::Int);
                    self.call("h_no_element");
                    self.tee(v);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("array needs the interpreter");
                    self.else_();
                    if kind == ArrayKind::Int {
                        self.get(ptr);
                        self.push(key, Rep::Int);
                        self.e(&[0x41, 2, 0x74, 0x6A]);
                        self.load32(0);
                        self.e(&[0xAD]);
                        self.i64c(TAG_INT32);
                        self.e(&[0x84]);
                    } else {
                        self.get(ptr);
                        self.push(key, Rep::Int);
                        self.e(&[0x41, 3, 0x74, 0x6A]);
                        self.mem(0x2B, 3, 0);
                        let f = self.take(Rep::F64, T_NUM);
                        self.tagged(f);
                    }
                    self.set(v);
                    self.end();
                }
            }
            self.get(v);
            return Some(self.take(Rep::Tagged, T_ANY & !T_EMPTY));
        }
        self.guard("index past the array");
        match kind {
            ArrayKind::Int => {
                self.get(ptr);
                self.push(key, Rep::Int);
                self.e(&[0x41, 2, 0x74, 0x6A]);
                self.load32(0);
                Some(self.take(Rep::Int, T_INT))
            }
            ArrayKind::Float => {
                self.get(ptr);
                self.push(key, Rep::Int);
                self.e(&[0x41, 3, 0x74, 0x6A]);
                self.mem(0x2B, 3, 0);
                Some(self.take(Rep::F64, T_NUM))
            }
            ArrayKind::Values => {
                self.get(ptr);
                self.push(key, Rep::Int);
                self.e(&[0x41, 3, 0x74, 0x6A]);
                self.load64(0);
                let v = self.take(Rep::Tagged, T_ANY);
                self.tagged(v);
                self.i64c(Value::EMPTY.to_bits());
                self.e(&[0x51]);
                self.guard("hole in the array");
                self.vals[v as usize].ty = T_ANY & !T_EMPTY;
                Some(v)
            }
        }
    }
    /// Reads an element from a dense array whose storage kind varies at this site.
    fn get_dense_poly(&mut self, obj: V, key: V, kinds: &[ArrayKind], out: bool) -> Option<V> {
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
        self.load8(self.cx.el.tag);
        self.tee(tag);
        self.if_(VOID);
        self.dense_tag_ok(tag);
        self.e(&[0x45]);
        self.guard("array of another kind");
        self.load_el_data(e, tag, ptr, len);
        self.end();
        self.end();
        let numeric = !out && kinds.iter().all(|k| *k != ArrayKind::Values);
        if numeric {
            self.push(key, Rep::Int);
            self.get(len);
            self.e(&[0x4F]);
            self.guard("index past the array");
            let f = self.local(F64);
            self.el_tag_is(tag, ArrayKind::Int);
            self.if_(VOID);
            self.get(ptr);
            self.push(key, Rep::Int);
            self.e(&[0x41, 2, 0x74, 0x6A]);
            self.load32(0);
            self.e(&[0xB7]);
            self.set(f);
            self.else_();
            self.el_tag_is(tag, ArrayKind::Float);
            self.e(&[0x45]);
            self.guard("array of another kind");
            self.get(ptr);
            self.push(key, Rep::Int);
            self.e(&[0x41, 3, 0x74, 0x6A]);
            self.mem(0x2B, 3, 0);
            self.set(f);
            self.end();
            self.get(f);
            return Some(self.take(Rep::F64, T_NUM));
        }
        let v = self.local(I64);
        self.push(key, Rep::Int);
        self.get(len);
        self.e(&[0x4F]);
        if out {
            self.if_(VOID);
            self.i64c(Value::EMPTY.to_bits());
            self.set(v);
            self.else_();
        } else {
            self.guard("index past the array");
        }
        for (idx, &k) in kinds.iter().enumerate() {
            if idx + 1 < kinds.len() {
                self.el_tag_is(tag, k);
                self.if_(VOID);
            } else {
                self.el_tag_is(tag, k);
                self.e(&[0x45]);
                self.guard("array of another kind");
            }
            match k {
                ArrayKind::Int => {
                    self.get(ptr);
                    self.push(key, Rep::Int);
                    self.e(&[0x41, 2, 0x74, 0x6A]);
                    self.load32(0);
                    self.e(&[0xAD]);
                    self.i64c(TAG_INT32);
                    self.e(&[0x84]);
                }
                ArrayKind::Float => {
                    self.get(ptr);
                    self.push(key, Rep::Int);
                    self.e(&[0x41, 3, 0x74, 0x6A]);
                    self.mem(0x2B, 3, 0);
                    let f = self.take(Rep::F64, T_NUM);
                    self.tagged(f);
                }
                ArrayKind::Values => {
                    self.get(ptr);
                    self.push(key, Rep::Int);
                    self.e(&[0x41, 3, 0x74, 0x6A]);
                    self.load64(0);
                }
            }
            self.set(v);
            if idx + 1 < kinds.len() {
                self.else_();
            }
        }
        for _ in 1..kinds.len() {
            self.end();
        }
        if out {
            self.end();
            self.get(v);
            self.i64c(Value::EMPTY.to_bits());
            self.e(&[0x51]);
            self.if_(VOID);
            if self.improve {
                self.spoiled();
            }
            self.tagged(obj);
            self.push(key, Rep::Int);
            self.call("h_no_element");
            self.tee(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("array needs the interpreter");
            self.end();
        } else if kinds.contains(&ArrayKind::Values) {
            self.get(v);
            self.i64c(Value::EMPTY.to_bits());
            self.e(&[0x51]);
            self.guard("hole in the array");
        }
        self.get(v);
        Some(self.take(Rep::Tagged, T_ANY & !T_EMPTY))
    }
    /// The slot number of a TypedArray view in `typed_arrays`.
    fn typed_record_of(&mut self, obj: V) -> u32 {
        let (a, id) = (self.addr(obj), self.local(I32));
        self.get(a);
        self.load32(16);
        self.set(id);
        id
    }
    /// Length of a TypedArray (bails on DataView).
    pub(super) fn typed_len(&mut self, obj: V) -> u32 {
        if let Some(&(_, len)) = self.st.typed.get(&obj) {
            return len;
        }
        let abs = self.cx.abs;
        let (slot, view, len) = (self.local(I32), self.local(I32), self.local(I32));
        let about = self.improve.then(|| {
            let (q, about) = (
                self.cx.question(Question::TypedLen, 0, 0),
                self.typed_record_of(obj),
            );
            self.unless_noted(q, about, len);
            (q, about)
        });
        let a = self.addr(obj);
        self.get(a);
        self.load32(16);
        self.tee(slot);
        self.e(&[0x45]);
        self.guard("not a typed array");
        self.abs32(abs.typed_arrays);
        self.get(slot);
        self.i32c(abs.typed_array_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(view);
        self.mem(0x2D, 0, abs.ta_kind);
        self.i32c(12);
        self.e(&[0x4F]);
        self.guard("not a typed array");
        self.get(view);
        self.load32(abs.ta_length);
        self.tee(len);
        self.i32c(0);
        self.e(&[0x48]);
        self.guard("typed array too large");
        if let Some((q, about)) = about {
            self.noted(q, about, len);
        }
        if self.cx.opt.facts {
            self.st.typed.insert(obj, (None, len));
        }
        len
    }
    /// Data pointer (bytes + byteOffset) and element length of a TypedArray of `kind`.
    pub(super) fn typed_data(&mut self, obj: V, kind: TypedKind, write: bool) -> (u32, u32) {
        if let Some(&(Some((have, writable, ptr)), len)) = self.st.typed.get(&obj) {
            if have != kind {
                self.bail("typed array of another kind");
                return (0, 0);
            }
            if !write || writable {
                return (ptr, len);
            }
        }
        let abs = self.cx.abs;
        let (slot, view, buf_slot, buf, off, buf_len, ptr, len) = (
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
            self.local(I32),
        );
        let about = self.improve.then(|| {
            let start = self
                .cx
                .question(Question::TypedData, kind as u32, u32::from(write));
            let read_start = write.then(|| self.cx.question(Question::TypedData, kind as u32, 0));
            let length = self.cx.question(Question::TypedLen, 0, 0);
            let about = self.typed_record_of(obj);
            for (k, q) in [start, length].into_iter().enumerate() {
                self.get(about);
                self.op1(crate::opt::KNOWN, q);
                if k > 0 {
                    self.e(&[0x71]);
                }
            }
            self.if_(VOID);
            for (q, to) in [(start, ptr), (length, len)] {
                self.get(about);
                self.op1(crate::opt::RECALL, q);
                self.set(to);
            }
            self.else_();
            (start, read_start, length, about)
        });
        let a = self.addr(obj);
        self.get(a);
        self.load32(16);
        self.tee(slot);
        self.e(&[0x45]);
        self.guard("not a typed array");
        self.abs32(abs.typed_arrays);
        self.get(slot);
        self.i32c(abs.typed_array_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(view);
        self.mem(0x2D, 0, abs.ta_kind);
        self.i32c(kind as i32);
        self.e(&[0x47]);
        self.guard("typed array of another kind");
        if write {
            let buf_obj = self.local(I32);
            self.get(view);
            self.load32(abs.ta_buffer);
            self.tee(buf_obj);
            self.e(&[0x45]);
            self.guard("immutable array buffer");
            let cells = self.cells();
            self.get(cells);
            self.get(buf_obj);
            self.e(&[0x41, 4, 0x74, 0x6A]);
            self.load32(24);
            self.i32c(0x2000);
            self.e(&[0x71]);
            self.guard("immutable array buffer");
        }
        self.get(view);
        self.load32(abs.ta_length);
        self.tee(len);
        self.i32c(0);
        self.e(&[0x48]);
        self.guard("typed array too large");
        self.get(view);
        self.load32(abs.ta_byte_offset);
        self.set(off);
        self.get(view);
        self.load32(abs.ta_data);
        self.tee(buf_slot);
        self.e(&[0x45]);
        self.guard("detached array buffer");
        self.abs32(abs.array_buffers);
        self.get(buf_slot);
        self.i32c(abs.array_buffer_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(buf);
        self.mem(0x2D, 0, abs.ab_detached);
        self.guard("detached array buffer");
        self.get(buf);
        self.load32(abs.ab_bytes_len);
        self.set(buf_len);
        self.get(off);
        self.get(buf_len);
        self.e(&[0x4B]);
        self.guard("typed array out of bounds");
        self.get(len);
        self.get(buf_len);
        self.get(off);
        self.e(&[0x6B]);
        let shift = kind.shift();
        if shift > 0 {
            self.i32c(i32::from(shift));
            self.e(&[0x76]);
        }
        self.e(&[0x4B]);
        self.guard("typed array out of bounds");
        self.get(buf);
        self.load32(abs.ab_bytes_ptr);
        self.get(off);
        self.e(&[0x6A]);
        self.set(ptr);
        if let Some((start, read_start, length, about)) = about {
            self.get(about);
            self.get(len);
            self.op1(crate::opt::NOTE, length);
            self.get(about);
            self.get(ptr);
            self.op1(crate::opt::NOTE, start);
            if let Some(read_q) = read_start {
                self.get(about);
                self.get(ptr);
                self.op1(crate::opt::NOTE, read_q);
            }
            self.end();
        }
        if self.cx.opt.facts {
            self.st.typed.insert(obj, (Some((kind, write, ptr)), len));
        }
        (ptr, len)
    }
    /// Data pointer (bytes + byteOffset) and byte length of a DataView.
    pub(super) fn dataview_data(&mut self, obj: V, write: bool) -> (u32, u32) {
        self.object(obj);
        if self.dead {
            return (0, 0);
        }
        let abs = self.cx.abs;
        let (slot, view, buf_obj, buf_slot, buf, off, buf_len, ptr, len) = (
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
        let about = self.improve.then(|| {
            let start = self.cx.question(Question::TypedData, 255, u32::from(write));
            let read_start = write.then(|| self.cx.question(Question::TypedData, 255, 0));
            let length = self.cx.question(Question::TypedLen, 0, 0);
            let about = self.typed_record_of(obj);
            for (k, q) in [start, length].into_iter().enumerate() {
                self.get(about);
                self.op1(crate::opt::KNOWN, q);
                if k > 0 {
                    self.e(&[0x71]);
                }
            }
            self.if_(VOID);
            for (q, to) in [(start, ptr), (length, len)] {
                self.get(about);
                self.op1(crate::opt::RECALL, q);
                self.set(to);
            }
            self.else_();
            (start, read_start, length, about)
        });
        let a = self.addr(obj);
        self.get(a);
        self.load8(26);
        self.i32c(ObjectKind::TypedArray.as_u8() as i32);
        self.e(&[0x47]);
        self.guard("not a dataview");
        self.get(a);
        self.load32(24);
        self.i32c(0x800);
        self.e(&[0x71]);
        self.guard("dataview tracking");
        self.get(a);
        self.load32(16);
        self.tee(slot);
        self.e(&[0x45]);
        self.guard("not a dataview");
        self.abs32(abs.typed_arrays);
        self.get(slot);
        self.i32c(abs.typed_array_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(view);
        self.mem(0x2D, 0, abs.ta_kind);
        self.i32c(255);
        self.e(&[0x47]);
        self.guard("not a dataview");
        if write {
            self.get(view);
            self.load32(abs.ta_buffer);
            self.tee(buf_obj);
            self.e(&[0x45]);
            self.guard("not a dataview");
            let cells = self.cells();
            self.get(cells);
            self.get(buf_obj);
            self.e(&[0x41, 4, 0x74, 0x6A]);
            self.load32(24);
            self.i32c(0x2000);
            self.e(&[0x71]);
            self.guard("immutable array buffer");
        }
        self.get(view);
        self.load32(abs.ta_length);
        self.tee(len);
        self.i32c(0);
        self.e(&[0x48]);
        self.guard("dataview too large");
        self.get(view);
        self.load32(abs.ta_byte_offset);
        self.set(off);
        self.get(view);
        self.load32(abs.ta_data);
        self.tee(buf_slot);
        self.e(&[0x45]);
        self.guard("detached array buffer");
        self.abs32(abs.array_buffers);
        self.get(buf_slot);
        self.i32c(abs.array_buffer_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(buf);
        self.mem(0x2D, 0, abs.ab_detached);
        self.guard("detached array buffer");
        self.get(buf);
        self.load32(abs.ab_bytes_len);
        self.set(buf_len);
        self.get(off);
        self.get(buf_len);
        self.e(&[0x4B]);
        self.guard("dataview out of bounds");
        self.get(len);
        self.get(buf_len);
        self.get(off);
        self.e(&[0x6B, 0x4B]);
        self.guard("dataview out of bounds");
        self.get(buf);
        self.load32(abs.ab_bytes_ptr);
        self.get(off);
        self.e(&[0x6A]);
        self.set(ptr);
        if let Some((start, read_start, length, about)) = about {
            self.get(about);
            self.get(len);
            self.op1(crate::opt::NOTE, length);
            self.get(about);
            self.get(ptr);
            self.op1(crate::opt::NOTE, start);
            if let Some(read_q) = read_start {
                self.get(about);
                self.get(ptr);
                self.op1(crate::opt::NOTE, read_q);
            }
            self.end();
        }
        (ptr, len)
    }
    /// Emits the byte address `ptr + (key << kind.shift())`.
    pub(super) fn typed_addr(&mut self, ptr: u32, key: V, kind: TypedKind) {
        self.get(ptr);
        self.push(key, Rep::Int);
        let shift = kind.shift();
        if shift > 0 {
            self.i32c(i32::from(shift));
            self.e(&[0x74]);
        }
        self.e(&[0x6A]);
    }
    /// Reads one element from a TypedArray of one known kind.
    fn get_typed(&mut self, obj: V, key: V, kind: TypedKind, out: bool) -> Option<V> {
        let (ptr, len) = self.typed_data(obj, kind, false);
        if self.dead {
            return None;
        }
        let emit_load = |b: &mut Self| {
            b.typed_addr(ptr, key, kind);
            match kind {
                TypedKind::Int8 => b.mem(0x2C, 0, 0),
                TypedKind::Uint8 | TypedKind::Uint8Clamped => b.mem(0x2D, 0, 0),
                TypedKind::Int16 => b.mem(0x2E, 1, 0),
                TypedKind::Uint16 => b.mem(0x2F, 1, 0),
                TypedKind::Int32 => b.load32(0),
                TypedKind::Uint32 => {
                    b.load32(0);
                    b.e(&[0xB8]);
                }
                TypedKind::Float32 => {
                    b.mem(0x2A, 2, 0);
                    b.e(&[0xBB]);
                }
                TypedKind::Float64 => b.mem(0x2B, 3, 0),
            }
        };
        self.push(key, Rep::Int);
        self.get(len);
        self.e(&[0x4F]);
        if out {
            let v = self.local(I64);
            self.if_(VOID);
            self.i64c(Value::UNDEFINED.to_bits());
            self.set(v);
            self.else_();
            emit_load(self);
            if kind.is_int() {
                self.e(&[0xAD]);
                self.i64c(TAG_INT32);
                self.e(&[0x84]);
            } else {
                let f = self.take(Rep::F64, T_NUM);
                self.tagged(f);
            }
            self.set(v);
            self.end();
            self.get(v);
            return Some(self.take(Rep::Tagged, T_ANY & !T_EMPTY));
        }
        self.guard("index past the typed array");
        emit_load(self);
        if kind.is_int() {
            Some(self.take(Rep::Int, T_INT))
        } else {
            Some(self.take(Rep::F64, T_NUM))
        }
    }
    pub(super) fn get_elem(&mut self, obj: V, key: V, site: &Site) -> Option<V> {
        if matches!(
            self.vals[obj as usize].def,
            Def::VirtualClosure { .. } | Def::VirtualBoundFn { .. }
        ) {
            let obj = self.make_real(obj);
            if self.dead {
                return None;
            }
            return self.get_elem(obj, key, site);
        }
        let elems = match &self.vals[obj as usize].def {
            Def::VirtualArray(elems, _) => Some(elems.clone()),
            _ => None,
        };
        if let Some(elems) = elems {
            if let Some(k) = self.cint(key)
                && k >= 0
                && (k as usize) < elems.len()
            {
                let ev = elems[k as usize];
                let hole = matches!(
                    self.vals[ev as usize].def,
                    Def::Const(b) if b == Value::EMPTY.to_bits()
                );
                if !hole {
                    return Some(ev);
                }
            }
            // A small array with a dynamic integer key: guard once, then `select` one element.
            if elems.len() <= 8
                && (self.ty(key) == T_INT || site.b == T_INT)
                && elems.iter().all(|&e| {
                    self.cbits(e) != Some(Value::EMPTY.to_bits())
                        && !described(&self.vals[e as usize].def)
                })
            {
                let idx = self.int(key);
                if self.dead {
                    return None;
                }
                self.push(idx, Rep::Int);
                self.i32c(elems.len() as i32);
                self.e(&[0x4F]);
                self.guard("index past the array");
                if elems.len() == 1 {
                    return Some(elems[0]);
                }
                if !elems.is_empty() {
                    let all_int = elems.iter().all(|&e| self.ty(e) == T_INT);
                    let ty = if all_int {
                        T_INT
                    } else {
                        elems.iter().fold(0, |acc, &e| acc | self.ty(e)) & !T_EMPTY
                    };
                    let (rep, wasm) = if all_int {
                        (Rep::Int, I32)
                    } else {
                        (Rep::Tagged, I64)
                    };
                    let out = self.local(wasm);
                    self.push(elems[elems.len() - 1], rep);
                    self.set(out);
                    for k in 0..elems.len() - 1 {
                        self.push(elems[k], rep);
                        self.get(out);
                        self.push(idx, Rep::Int);
                        self.i32c(k as i32);
                        self.e(&[0x46, 0x1B]);
                        self.set(out);
                    }
                    self.get(out);
                    return Some(self.take(rep, ty));
                }
            }
            let obj = self.make_real(obj);
            return self.get_elem(obj, key, site);
        }
        if let Def::Keys(rec) = self.vals[obj as usize].def {
            let key = self.int(key);
            if self.dead {
                return None;
            }
            self.push(key, Rep::Int);
            self.get(rec);
            self.load32(0);
            self.e(&[0x4F]);
            self.guard("index past the names");
            self.get(rec);
            self.load32(4);
            self.push(key, Rep::Int);
            self.e(&[0x41, 3, 0x74, 0x6A]);
            self.load64(0);
            let v = self.take(Rep::Tagged, T_STR);
            self.st.canon.insert(v, v);
            let at = self.local(I32);
            self.push(key, Rep::Int);
            self.set(at);
            self.st.names.insert(v, (rec, at));
            return Some(v);
        }
        if let Def::VirtualMatchCap { index, val } = self.vals[obj as usize].def {
            if self.cint(key) == Some(index as i32) {
                if self.st.truth.get(&obj) != Some(&true) {
                    self.tagged(val);
                    self.i64c(Value::EMPTY.to_bits());
                    self.e(&[0x51]);
                    self.guard("null match needs the interpreter");
                }
                return Some(val);
            }
            self.bail("match needs the interpreter");
            return None;
        }
        if let Def::VirtualSplit { text, sep } = self.vals[obj as usize].def {
            if self.ty(key) == T_INT || site.b == T_INT {
                let key = self.int(key);
                if self.dead {
                    return None;
                }
                self.tagged(text);
                self.tagged(sep);
                self.push(key, Rep::Int);
                self.call("h_str_split_at");
                let v = self.take(Rep::Tagged, T_STR | T_UNDEF);
                self.tagged(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.guard("split needs the interpreter");
                return Some(v);
            }
            let obj = self.make_real(obj);
            if self.dead {
                return None;
            }
            return self.get_elem(obj, key, site);
        }
        if site.a == T_STR && site.b == T_INT && self.cx.opt.alloc {
            if !self.is_string(obj) {
                return None;
            }
            let key = self.int(key);
            if self.dead {
                return None;
            }
            let out = site.r & R_OUT != 0;
            let v = self.local(I64);
            self.i64c(if out {
                Value::UNDEFINED.to_bits()
            } else {
                SENTINEL
            });
            self.set(v);
            self.char_at_flat(obj, key, v, "h_char_at");
            if out {
                self.get(v);
                self.i64c(SENTINEL);
                self.e(&[0x51]);
                self.if_(VOID);
                self.i64c(Value::UNDEFINED.to_bits());
                self.set(v);
                self.end();
                self.get(v);
                return Some(self.take(Rep::Tagged, T_STR | T_UNDEF));
            }
            self.get(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("no such character");
            self.get(v);
            return Some(self.take(Rep::Tagged, T_STR));
        }
        let out = site.r & R_OUT != 0;
        // Without elements an array has kind 9 here, like those of other kinds, which fail below.
        let seen_kinds: Vec<ArrayKind> = site
            .targets
            .iter()
            .filter_map(ArrayKind::from_target)
            .collect();
        let only_dense = (!seen_kinds.is_empty() || (out && site.targets == [Target::Native(9)]))
            && site
                .targets
                .iter()
                .all(|t| ArrayKind::from_target(t).is_some() || (out && *t == Target::Native(9)));
        let objects = site.a == T_OBJ && !site.maps.is_empty();
        let dense = self.maps_for(obj, site).filter(|maps| {
            maps.iter().all(|m| {
                m.0 != 1
                    && !(2..5).contains(&m.0)
                    && (meta_kind(*m) == 2
                        || (!seen_kinds.is_empty()
                            && meta_kind(*m) == 1
                            && m.1 & (0b110 | u32::from(wind::heap::FLAG_EXOTIC)) == 0))
            })
        });
        if objects
            && !site.many
            && site.b == T_INT
            && only_dense
            && let Some(maps) = dense
        {
            self.check_maps(obj, &maps);
            if self.dead {
                return None;
            }
            let key = self.int(key);
            if self.dead {
                return None;
            }
            return match seen_kinds[..] {
                [ArrayKind::Float] if site.r & R_OBJECTS != 0 => {
                    self.get_dense_poly(obj, key, &[ArrayKind::Float, ArrayKind::Int], out)
                }
                [kind] => self.get_dense_one(obj, key, kind, out),
                [] => {
                    let el = self.cx.el;
                    let (e, tag, v) = (self.local(I32), self.local(I32), self.local(I64));
                    self.elements(obj, e);
                    self.get(e);
                    self.load8(el.tag);
                    self.tee(tag);
                    self.if_(VOID);
                    self.get(tag);
                    self.i32c(0);
                    self.e(&[0x47]);
                    self.guard("array of another kind");
                    self.end();
                    self.end();
                    self.tagged(obj);
                    self.push(key, Rep::Int);
                    self.call("h_no_element");
                    self.tee(v);
                    self.i64c(SENTINEL);
                    self.e(&[0x51]);
                    self.guard("array needs the interpreter");
                    self.get(v);
                    Some(self.take(Rep::Tagged, T_ANY & !T_EMPTY))
                }
                _ => self.get_dense_poly(obj, key, &seen_kinds, out),
            };
        }
        // Dictionaries and many shapes still read dense elements directly once the receiver is
        // an ordinary object or a dense array.
        if objects
            && site.b == T_INT
            && !out
            && only_dense
            && !seen_kinds.is_empty()
            && site.maps.iter().all(|m| {
                (meta_kind(*m) == 2 && m.0 == ShapeId::DENSE_ARRAY.0)
                    || (meta_kind(*m) == 1 && m.1 & u32::from(wind::heap::FLAG_EXOTIC) == 0)
            })
        {
            self.object(obj);
            if self.dead {
                return None;
            }
            let a = self.addr(obj);
            let meta = self.local(I32);
            // The word at 24 holds flags, kind and capacity; split the two cases without joins.
            self.get(a);
            self.load32(24);
            self.tee(meta);
            self.i32c((0xFF << 16) | i32::from(wind::heap::FLAG_EXOTIC));
            self.e(&[0x71]);
            self.i32c(i32::from(ObjectKind::Ordinary.as_u8()) << 16);
            self.e(&[0x46]);
            self.if_(VOID);
            self.else_();
            self.get(meta);
            self.i32c(0xFF << 16);
            self.e(&[0x71]);
            self.i32c(i32::from(ObjectKind::Array.as_u8()) << 16);
            self.e(&[0x47]);
            self.guard("other map");
            self.get(a);
            self.load32(0);
            self.i32c(ShapeId::DENSE_ARRAY.0 as i32);
            self.e(&[0x47]);
            self.guard("other map");
            self.end();
            let key = self.int(key);
            if self.dead {
                return None;
            }
            return match seen_kinds[..] {
                [ArrayKind::Float] if site.r & R_OBJECTS != 0 => {
                    self.get_dense_poly(obj, key, &[ArrayKind::Float, ArrayKind::Int], false)
                }
                [kind] => self.get_dense_one(obj, key, kind, false),
                _ => self.get_dense_poly(obj, key, &seen_kinds, false),
            };
        }
        let seen_typed: Vec<TypedKind> = site
            .targets
            .iter()
            .filter_map(TypedKind::from_target)
            .collect();
        let typed_maps = self
            .maps_for(obj, site)
            .filter(|maps| maps.iter().all(|m| meta_kind(*m) == 19 && m.0 != 1));
        if objects
            && !site.many
            && site.b == T_INT
            && seen_typed.len() == 1
            && site.targets.len() == 1
            && let Some(maps) = typed_maps
        {
            self.check_maps(obj, &maps);
            if self.dead {
                return None;
            }
            let key = self.int(key);
            if self.dead {
                return None;
            }
            return self.get_typed(obj, key, seen_typed[0], out);
        }
        if let (Some(&(rec, index)), true) = (
            self.st.names.get(&key),
            objects && site.b & T_STR != 0 && site.r & R_ENGINE == 0,
        ) {
            return self.get_named(obj, key, rec, index);
        }
        let keyed = site.b == T_STR || site.b == T_SYM || site.b == (T_STR | T_SYM);
        let mixed = site.b == (T_INT | T_STR);
        let undef_keyed = site.b == (T_UNDEF | T_STR);
        let dict_only = !site.maps.is_empty() && site.maps.iter().all(|m| m.0 == 1);
        if objects
            && (keyed || mixed || undef_keyed)
            && site.r & R_ENGINE == 0
            && self.cx.opt.alloc
            && site.maps.iter().all(|m| meta_kind(*m) == 1)
        {
            self.object(obj);
            if self.dead {
                return None;
            }
            if undef_keyed {
                return self.get_keyed_undef(obj, key);
            }
            if keyed {
                return self.get_keyed_inline(obj, key);
            }
            let before = self.st.clone();
            let out = self.local(I64);
            self.tag_is(key, 0xFFFA);
            self.if_(VOID);
            if let Some(v) = self.get_keyed_inline(obj, key) {
                self.tagged(v);
                self.set(out);
            }
            self.st = State {
                ckpt: self.st.ckpt,
                ..before.clone()
            };
            self.else_();
            if self.improve {
                self.spoiled();
            }
            self.tagged(obj);
            self.tagged(key);
            if dict_only {
                self.call("h_get_elem");
            } else {
                self.op1(0x10, self.cx.call_any + 2);
            }
            let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
            self.tagged(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("keyed read needs the interpreter");
            if !self.dead {
                self.tagged(v);
                self.set(out);
            }
            self.st = State {
                ckpt: self.st.ckpt,
                ..before
            };
            self.end();
            if self.dead {
                return None;
            }
            self.get(out);
            return Some(self.take(Rep::Tagged, T_ANY));
        }
        if site.r & R_ENGINE == 0
            && self.cx.opt.alloc
            && (site.b & T_SYM != 0 && site.b & !(T_SYM | T_NULL | T_UNDEF) == 0
                || self.ty(key) == T_SYM)
        {
            let out = self.local(I64);
            self.tagged(obj);
            self.tagged(key);
            self.call("h_get_sym_fast");
            self.set(out);
            self.get(out);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.if_(VOID);
            self.tagged(obj);
            self.tagged(key);
            self.call("h_get_elem");
            self.set(out);
            self.end();
            self.get(out);
            let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
            self.tagged(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("keyed read needs the interpreter");
            return Some(v);
        }
        if objects
            && site.b == T_INT
            && site.r & R_ENGINE == 0
            && self.cx.opt.alloc
            && let Some(maps) = self.maps_for(obj, site).filter(|maps| {
                !maps.is_empty()
                    && maps.iter().all(|m| {
                        m.0 >= 6
                            && meta_kind(*m) == 1
                            && m.1 & u32::from(wind::heap::FLAG_EXOTIC) == 0
                    })
            })
        {
            self.check_maps(obj, &maps);
            if self.dead {
                return None;
            }
            let key = self.int(key);
            if self.dead {
                return None;
            }
            return self.get_int_named(obj, key, site);
        }
        if site.r & R_ENGINE == 0 && self.cx.opt.alloc {
            if let Some(v) = self.get_elem_string_mixed(obj, key, site, dict_only) {
                return Some(v);
            }
            if self.dead {
                return None;
            }
            if let Some(v) = self.get_elem_key_mixed(obj, key, site, dict_only) {
                return Some(v);
            }
            if self.dead {
                return None;
            }
            self.tagged(obj);
            self.tagged(key);
            if site.b & T_INT != 0 && !dict_only {
                self.op1(0x10, self.cx.call_any + 2);
            } else {
                self.call("h_get_elem");
            }
            let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
            self.tagged(v);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.guard("keyed read needs the interpreter");
            return Some(v);
        }
        None
    }
    /// Reads an integer-keyed element where the receiver may be a string or another type.
    fn get_elem_string_mixed(&mut self, obj: V, key: V, site: &Site, dict_only: bool) -> Option<V> {
        let kt = self.ty(key);
        let int_key = kt == T_INT || (site.b == T_INT && kt & T_INT != 0);
        if !int_key || site.a & T_STR == 0 || (site.a == T_STR && site.b == T_INT) {
            return None;
        }
        let key = self.int(key);
        if self.dead {
            return None;
        }
        let before = self.st.clone();
        let out = self.local(I64);
        self.i64c(SENTINEL);
        self.set(out);
        self.tag_is(obj, 0xFFFA);
        self.if_(VOID);
        self.st.ty.insert(obj, T_STR);
        self.char_at_flat(obj, key, out, "h_char_at");
        if site.r & R_OUT != 0 {
            self.get(out);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.if_(VOID);
            self.i64c(Value::UNDEFINED.to_bits());
            self.set(out);
            self.end();
        }
        self.st = State {
            ckpt: self.st.ckpt,
            ..before.clone()
        };
        self.else_();
        self.tagged(obj);
        self.tagged(key);
        if (site.b & T_INT != 0 || kt == T_INT) && !dict_only {
            self.op1(0x10, self.cx.call_any + 2);
        } else {
            self.call("h_get_elem");
        }
        self.set(out);
        self.st = State {
            ckpt: self.st.ckpt,
            ..before
        };
        self.end();
        if self.dead {
            return None;
        }
        self.get(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("keyed read needs the interpreter");
        self.get(out);
        Some(self.take(Rep::Tagged, T_ANY & !T_EMPTY))
    }
    /// `obj[key]` when the key is text or undefined: an undefined key names `"undefined"`.
    fn get_keyed_undef(&mut self, obj: V, key: V) -> Option<V> {
        let obj = if matches!(
            self.vals[obj as usize].def,
            Def::VirtualObj { .. } | Def::VirtualRegExp { .. }
        ) {
            self.make_real(obj)
        } else {
            obj
        };
        if self.dead {
            return None;
        }
        self.tag_is(key, 0xFFFA);
        self.tagged(key);
        self.i64c(Value::UNDEFINED.to_bits());
        self.e(&[0x51, 0x72, 0x45]);
        self.guard("keyed read needs the interpreter");
        let before = self.st.clone();
        let out = self.local(I64);
        self.i64c(SENTINEL);
        self.set(out);
        self.tag_is(key, 0xFFFA);
        self.if_(VOID);
        let v = self.get_keyed_inline_raw(obj, key);
        self.push(v, Rep::Tagged);
        self.set(out);
        self.st = State {
            ckpt: self.st.ckpt,
            ..before.clone()
        };
        self.else_();
        let name = self.cx.name_id(Rc::from("undefined"));
        self.tagged(obj);
        self.i32c(name as i32);
        self.op1(0x10, self.cx.call_any + 6);
        self.set(out);
        self.st = State {
            ckpt: self.st.ckpt,
            ..before
        };
        self.end();
        if self.dead {
            return None;
        }
        self.get(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("keyed read needs the interpreter");
        self.get(out);
        Some(self.take(Rep::Tagged, T_ANY & !T_EMPTY))
    }
    /// `obj[key]` when the receiver or the key mixes text with objects or numbers.
    fn get_elem_key_mixed(&mut self, obj: V, key: V, site: &Site, dict_only: bool) -> Option<V> {
        let recv = site.a;
        let mixed = recv & T_STR != 0 && recv & T_OBJ != 0;
        let object_only = recv == T_OBJ;
        let recv_ok = object_only || (mixed && recv & !(T_STR | T_OBJ | T_INT) == 0);
        let key_ok = site.b & T_STR != 0 && site.b & !(T_STR | T_INT | T_F64) == 0;
        if !recv_ok || !key_ok || site.r & R_ENGINE != 0 || !self.cx.opt.alloc {
            return None;
        }
        let obj = if matches!(
            self.vals[obj as usize].def,
            Def::VirtualObj { .. } | Def::VirtualRegExp { .. }
        ) {
            self.make_real(obj)
        } else {
            obj
        };
        if self.dead {
            return None;
        }
        let all_ord = !site.maps.is_empty() && site.maps.iter().all(|m| meta_kind(*m) == 1);
        let int_recv = mixed && recv & T_INT != 0;
        if mixed {
            self.tag_is(obj, 0xFFFA);
            self.is_object(obj);
            self.e(&[0x72]);
            if int_recv {
                self.is_number(obj);
                self.e(&[0x72]);
            }
            self.e(&[0x45]);
            self.guard("keyed read needs the interpreter");
        } else {
            self.object(obj);
        }
        if self.dead {
            return None;
        }
        let before = self.st.clone();
        let out = self.local(I64);
        self.i64c(SENTINEL);
        self.set(out);
        if mixed {
            self.tag_is(obj, 0xFFFA);
            self.if_(VOID);
            self.st.ty.insert(obj, T_STR);
            self.elem_str_key(obj, key, site, out);
            self.st = State {
                ckpt: self.st.ckpt,
                ..before.clone()
            };
            self.else_();
            self.object_elem_any(obj, key, site, dict_only, all_ord, out);
            self.st = State {
                ckpt: self.st.ckpt,
                ..before
            };
            self.end();
        } else {
            self.object_elem_any(obj, key, site, dict_only, all_ord, out);
        }
        if self.dead {
            return None;
        }
        self.get(out);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("keyed read needs the interpreter");
        self.get(out);
        Some(self.take(Rep::Tagged, T_ANY & !T_EMPTY))
    }
    /// Reads a key on an object when the receiver may also be a number primitive.
    fn object_elem_any(
        &mut self,
        obj: V,
        key: V,
        site: &Site,
        dict_only: bool,
        all_ord: bool,
        out: u32,
    ) {
        let int_recv = site.a & T_STR != 0 && site.a & T_OBJ != 0 && site.a & T_INT != 0;
        let may_obj = self.ty(obj) & T_OBJ != 0;
        if !int_recv {
            if may_obj {
                self.object_elem_key(obj, key, site, dict_only, all_ord, out);
            }
            return;
        }
        let before = self.st.clone();
        self.is_object(obj);
        self.if_(VOID);
        if may_obj {
            self.object_elem_key(obj, key, site, dict_only, all_ord, out);
        }
        self.st = State {
            ckpt: self.st.ckpt,
            ..before.clone()
        };
        self.else_();
        self.tagged(obj);
        self.tagged(key);
        self.call("h_get_elem");
        self.set(out);
        self.st = State {
            ckpt: self.st.ckpt,
            ..before
        };
        self.end();
    }
    /// Reads a text, integer or double key on an object receiver.
    fn object_elem_key(
        &mut self,
        obj: V,
        key: V,
        site: &Site,
        dict_only: bool,
        all_ord: bool,
        out: u32,
    ) {
        let before = self.st.clone();
        // Closure and NativeFn receivers can hold function properties by name.
        let fn_names = site.maps.iter().any(|m| matches!(meta_kind(*m), 3 | 4));
        self.tag_is(key, 0xFFFA);
        self.if_(VOID);
        self.elem_text_obj(obj, key, all_ord, fn_names, out);
        self.st = State {
            ckpt: self.st.ckpt,
            ..before.clone()
        };
        self.else_();
        if site.b & T_INT != 0 {
            self.tag_is(key, 0xFFFF);
            self.if_(VOID);
            self.elem_int_obj(obj, key, dict_only, out);
            self.st = State {
                ckpt: self.st.ckpt,
                ..before.clone()
            };
            self.else_();
            self.elem_num_obj(obj, key, all_ord, out);
            self.st = State {
                ckpt: self.st.ckpt,
                ..before
            };
            self.end();
        } else if site.b & T_F64 != 0 {
            self.elem_num_obj(obj, key, all_ord, out);
            self.st = State {
                ckpt: self.st.ckpt,
                ..before
            };
        }
        self.end();
    }
    /// Reads a key on a string receiver, with an inline character for integer keys.
    fn elem_str_key(&mut self, obj: V, key: V, site: &Site, out: u32) {
        let int_key = site.b & T_INT != 0 || self.ty(key) & T_INT != 0;
        if !int_key {
            self.tagged(obj);
            self.tagged(key);
            self.call("h_get_elem");
            self.set(out);
            return;
        }
        let before = self.st.clone();
        self.tag_is(key, 0xFFFF);
        self.if_(VOID);
        self.tagged(key);
        self.e(&[0xA7]);
        let at = self.take(Rep::Int, T_INT);
        self.char_at_flat(obj, at, out, "h_char_at");
        if site.r & R_OUT != 0 {
            self.get(out);
            self.i64c(SENTINEL);
            self.e(&[0x51]);
            self.if_(VOID);
            self.i64c(Value::UNDEFINED.to_bits());
            self.set(out);
            self.end();
        }
        self.st = State {
            ckpt: self.st.ckpt,
            ..before.clone()
        };
        self.else_();
        self.tagged(obj);
        self.tagged(key);
        self.call("h_get_elem");
        self.set(out);
        self.st = State {
            ckpt: self.st.ckpt,
            ..before
        };
        self.end();
    }
    /// Reads a function's `name`, `length` or `prototype` by text, else `h_get_elem`.
    fn fn_named_get(&mut self, obj: V, key: V, a: u32, out: u32) {
        self.kind_is_at(a, ObjectKind::Closure);
        self.kind_is_at(a, ObjectKind::NativeFn);
        self.e(&[0x72]);
        self.if_(VOID);
        let names = ["prototype", "name", "length"];
        for name in names {
            let id = self.cx.name_id(Rc::from(name)) as i32;
            self.str_is_ascii(key, name.as_bytes());
            self.if_(VOID);
            self.tagged(obj);
            self.i32c(id);
            self.op1(0x10, self.cx.call_any + 6);
            self.set(out);
            self.else_();
        }
        self.tagged(obj);
        self.tagged(key);
        self.call("h_get_elem");
        self.set(out);
        for _ in names {
            self.end();
        }
        self.else_();
        self.tagged(obj);
        self.tagged(key);
        self.call("h_get_elem");
        self.set(out);
        self.end();
    }
    /// Reads a text key on an object receiver.
    fn elem_text_obj(&mut self, obj: V, key: V, all_ord: bool, fn_names: bool, out: u32) {
        if all_ord {
            let v = self.get_keyed_inline_raw(obj, key);
            self.push(v, Rep::Tagged);
            self.set(out);
            return;
        }
        let a = self.addr(obj);
        let before = self.st.clone();
        self.kind_is_at(a, ObjectKind::Ordinary);
        self.if_(VOID);
        let v = self.get_keyed_inline_raw(obj, key);
        self.push(v, Rep::Tagged);
        self.set(out);
        self.st = State {
            ckpt: self.st.ckpt,
            ..before.clone()
        };
        self.else_();
        self.kind_is_at(a, ObjectKind::Array);
        self.str_is_ascii(key, b"length");
        self.e(&[0x71]);
        self.if_(VOID);
        let len = self.array_len(obj);
        self.get(len);
        self.e(&[0xAD]);
        self.i64c(TAG_INT32);
        self.e(&[0x84]);
        self.set(out);
        self.st = State {
            ckpt: self.st.ckpt,
            ..before.clone()
        };
        self.else_();
        self.kind_is_at(a, ObjectKind::TypedArray);
        self.if_(VOID);
        self.tagged(obj);
        self.tagged(key);
        self.op1(0x10, self.cx.call_any + 5);
        self.set(out);
        self.st = State {
            ckpt: self.st.ckpt,
            ..before.clone()
        };
        self.else_();
        if fn_names {
            self.fn_named_get(obj, key, a, out);
        } else {
            self.tagged(obj);
            self.tagged(key);
            self.call("h_get_elem");
            self.set(out);
        }
        self.st = State {
            ckpt: self.st.ckpt,
            ..before
        };
        self.end();
        self.end();
        self.end();
    }
    /// Reads an integer key on an object receiver.
    fn elem_int_obj(&mut self, obj: V, key: V, dict_only: bool, out: u32) {
        self.tagged(obj);
        self.tagged(key);
        if dict_only {
            self.call("h_get_elem");
        } else {
            self.op1(0x10, self.cx.call_any + 2);
        }
        self.set(out);
    }
    /// Reads an object property named by the string of a number key.
    fn elem_num_obj(&mut self, obj: V, key: V, all_ord: bool, out: u32) {
        let before = self.st.clone();
        self.is_number(key);
        self.if_(VOID);
        self.tagged(key);
        self.i32c(10);
        self.call("h_num_to_string");
        let text = self.take(Rep::Tagged, T_STR);
        self.tagged(text);
        self.i64c(SENTINEL);
        self.e(&[0x51, 0x45]);
        self.if_(VOID);
        self.elem_text_obj(obj, text, all_ord, false, out);
        self.end();
        self.st = State {
            ckpt: self.st.ckpt,
            ..before
        };
        self.end();
    }
    /// Pushes whether the object at cell address `a` has `kind`.
    fn kind_is_at(&mut self, a: u32, kind: ObjectKind) {
        self.get(a);
        self.load8(26);
        self.i32c(i32::from(kind.as_u8()));
        self.e(&[0x46]);
    }
    /// Pushes 1 when the string `v` is the flat one-byte text `lit`, else 0.
    fn str_is_ascii(&mut self, v: V, lit: &[u8]) {
        let abs = self.cx.abs;
        let (raw, slot, tag) = (self.local(I32), self.local(I32), self.local(I32));
        let (ptr, len) = (self.local(I32), self.local(I32));
        self.i32c(-1);
        self.set(len);
        self.tag_is(v, 0xFFFA);
        self.if_(I32);
        self.tagged(v);
        self.e(&[0xA7]);
        self.tee(raw);
        self.i32c(129);
        self.e(&[0x4F]);
        self.if_(VOID);
        self.abs32(abs.strings);
        self.get(raw);
        self.i32c(128);
        self.e(&[0x6B]);
        self.i32c(abs.string_stride as i32);
        self.e(&[0x6C, 0x6A]);
        self.tee(slot);
        self.load8(abs.string_tag);
        self.tee(tag);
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
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_long));
        self.e(&[0x46]);
        self.get(tag);
        self.i32c(i32::from(abs.string_tag_latin1));
        self.e(&[0x46, 0x72]);
        self.if_(VOID);
        self.get(slot);
        self.load32(abs.string_ptr);
        self.set(ptr);
        self.get(slot);
        self.load32(abs.string_len);
        self.set(len);
        self.end();
        self.end();
        self.end();
        self.get(len);
        self.i32c(lit.len() as i32);
        self.e(&[0x46]);
        self.if_(I32);
        self.match_lit(ptr, lit);
        self.else_();
        self.i32c(0);
        self.end();
        self.else_();
        self.i32c(0);
        self.end();
    }
    /// Pushes 1 when the bytes at `ptr` equal `lit`.
    fn match_lit(&mut self, ptr: u32, lit: &[u8]) {
        if lit.is_empty() {
            self.i32c(1);
            return;
        }
        let mut off = 0usize;
        let mut parts = 0usize;
        while off < lit.len() {
            let left = lit.len() - off;
            self.get(ptr);
            if left >= 8 {
                let mut b = [0u8; 8];
                b.copy_from_slice(&lit[off..off + 8]);
                self.load64(off as u32);
                self.i64c(u64::from_le_bytes(b));
                self.e(&[0x51]);
                off += 8;
            } else if left >= 4 {
                let mut b = [0u8; 4];
                b.copy_from_slice(&lit[off..off + 4]);
                self.load32(off as u32);
                self.i32c(i32::from_le_bytes(b));
                self.e(&[0x46]);
                off += 4;
            } else if left >= 2 {
                let mut b = [0u8; 2];
                b.copy_from_slice(&lit[off..off + 2]);
                self.mem(0x2F, 1, off as u32);
                self.i32c(i32::from(u16::from_le_bytes(b)));
                self.e(&[0x46]);
                off += 2;
            } else {
                self.load8(off as u32);
                self.i32c(i32::from(lit[off]));
                self.e(&[0x46]);
                off += 1;
            }
            if parts > 0 {
                self.e(&[0x71]);
            }
            parts += 1;
        }
    }
    /// `obj[key]` for a string or symbol key, through the site's cache of the last hit.
    fn get_keyed_inline(&mut self, obj: V, key: V) -> Option<V> {
        let out = self.get_keyed_inline_raw(obj, key);
        self.push(out, Rep::Tagged);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("keyed read needs the interpreter");
        Some(out)
    }
    /// `get_keyed_inline` without its guard: the result is `SENTINEL` when it cannot read.
    fn get_keyed_inline_raw(&mut self, obj: V, key: V) -> V {
        let cell = self.cx.cell(24);
        let a = self.addr(obj);
        let out = self.val(Rep::Tagged, T_ANY, Def::Plain);
        let outl = self.vals[out as usize].local;
        let miss = |b: &mut Self| {
            if b.improve {
                b.spoiled();
            }
            b.i32c(cell as i32);
            b.tagged(obj);
            b.tagged(key);
            b.op1(0x10, b.cx.call_any + 4);
            b.set(outl);
        };
        self.tagged(key);
        self.i32c(0);
        self.load64(cell);
        self.e(&[0x51]);
        self.if_(VOID);
        self.get(a);
        self.load32(0);
        self.abs32(cell + 8);
        self.e(&[0x46]);
        self.if_(VOID);
        self.abs32(cell + 16);
        self.abs32(self.cx.abs.gc_count);
        self.e(&[0x46]);
        self.if_(VOID);
        // The same shape with another inline capacity has the slot elsewhere.
        self.get(a);
        self.load8(27);
        self.abs32(cell + 20);
        self.e(&[0x46]);
        self.if_(VOID);
        let off = self.local(I32);
        self.abs32(cell + 12);
        self.tee(off);
        self.i32c(0);
        self.e(&[0x48]);
        self.if_(I32);
        let had = self.st.over.get(&obj).copied();
        let over = self.over(obj);
        if had.is_none() {
            self.st.over.remove(&obj); // Loaded on this path only.
        }
        self.get(over);
        self.get(off);
        self.i32c(0x7FFF_FFFF);
        self.e(&[0x71, 0x6A]);
        self.else_();
        self.get(a);
        self.get(off);
        self.e(&[0x6A]);
        self.end();
        self.load64(0);
        self.set(outl);
        self.else_();
        miss(self);
        self.end();
        self.else_();
        miss(self);
        self.end();
        self.else_();
        miss(self);
        self.end();
        self.else_();
        miss(self);
        self.end();
        out
    }
    /// `obj[key] = val` for a string or symbol key, through the site's cache of the last hit.
    pub(super) fn set_keyed_inline(&mut self, obj: V, key: V, val: V, stub_idx: u32) {
        let cell = self.cx.cell(24);
        let (a, ok) = (self.addr(obj), self.local(I32));
        self.i32c(0);
        self.set(ok);
        self.tagged(key);
        self.i32c(0);
        self.load64(cell);
        self.e(&[0x51]);
        self.if_(VOID);
        self.get(a);
        self.load32(0);
        self.abs32(cell + 8);
        self.e(&[0x46]);
        self.if_(VOID);
        self.abs32(cell + 16);
        self.abs32(self.cx.abs.gc_count);
        self.e(&[0x46]);
        self.if_(VOID);
        // A primitive written to an old object needs no write barrier.
        let clean = if self.ty(val) & (T_GC | T_EMPTY) == 0 {
            0
        } else {
            CLEAN
        };
        let mask = IS_PROTO
            | u32::from(wind::heap::FLAG_EXOTIC)
            | u32::from(wind::heap::FLAG_SHARED_ELEMENTS)
            | 0b110
            | clean
            | 0x00FF_0000
            | 0xFF00_0000;
        self.get(a);
        self.load32(24);
        self.i32c(mask as i32);
        self.e(&[0x71]);
        self.i32c(i32::from(ObjectKind::Ordinary.as_u8()) << 16);
        self.abs32(cell + 20);
        self.i32c(24);
        self.e(&[0x74]);
        self.e(&[0x72]);
        self.e(&[0x46]);
        self.if_(VOID);
        let off = self.local(I32);
        self.abs32(cell + 12);
        self.tee(off);
        self.i32c(0);
        self.e(&[0x48]);
        self.if_(VOID);
        let had = self.st.over.get(&obj).copied();
        let over = self.over(obj);
        if had.is_none() {
            self.st.over.remove(&obj); // Loaded on this path only.
        }
        self.get(over);
        self.get(off);
        self.i32c(0x7FFF_FFFF);
        self.e(&[0x71, 0x6A]);
        self.tagged(val);
        self.store64(0);
        self.else_();
        self.get(a);
        self.get(off);
        self.e(&[0x6A]);
        self.tagged(val);
        self.store64(0);
        self.end();
        self.i32c(1);
        self.set(ok);
        self.end();
        self.end();
        self.end();
        self.end();
        self.i32c(0);
        self.get(ok);
        self.e(&[0x46]);
        self.if_(VOID);
        if self.improve {
            self.spoiled();
        }
        self.i32c(cell as i32);
        self.tagged(obj);
        self.tagged(key);
        self.tagged(val);
        self.op1(0x10, stub_idx);
        self.set(ok);
        self.end();
        self.get(ok);
        self.e(&[0x45]);
        self.guard("keyed write needs the interpreter");
        self.effect();
        let s = &mut self.st;
        s.maps.clear();
        s.loads.retain(|k, _| k.0 == CELL);
        s.moved();
        s.arrays.clear();
        s.typed.clear();
    }
    /// `obj[name]` where the name came from the names of some shape. Objects of that shape have it
    /// at a known place.
    pub(super) fn get_named(&mut self, obj: V, key: V, rec: u32, index: u32) -> Option<V> {
        self.object(obj);
        if self.dead {
            return None;
        }
        let a = self.addr(obj);
        let (slot, cap, out) = (self.local(I32), self.local(I32), self.local(I64));
        self.get(a);
        self.load32(0);
        self.get(rec);
        self.load32(8);
        self.e(&[0x46]);
        self.if_(VOID);
        self.get(rec);
        self.load32(12);
        self.get(index);
        self.e(&[0x41, 2, 0x74, 0x6A]);
        self.load32(0);
        self.tee(slot);
        self.get(a);
        self.load8(27);
        self.tee(cap);
        self.e(&[0x49]);
        self.if_(VOID);
        self.get(a);
        self.get(slot);
        self.e(&[0x41, 3, 0x74, 0x6A]);
        self.load64(32);
        self.set(out);
        self.else_();
        let had = self.st.over.get(&obj).copied();
        let over = self.over(obj);
        if had.is_none() {
            self.st.over.remove(&obj); // Loaded on this path only.
        }
        self.get(over);
        self.get(slot);
        self.get(cap);
        self.e(&[0x6B, 0x41, 3, 0x74, 0x6A]);
        self.load64(0);
        self.set(out);
        self.end();
        self.else_();
        if self.improve {
            self.spoiled();
        }
        self.tagged(obj);
        self.tagged(key);
        self.op1(0x10, self.cx.call_any + 5);
        self.set(out);
        self.end();
        self.get(out);
        let v = self.take(Rep::Tagged, T_ANY & !T_EMPTY);
        self.tagged(v);
        self.i64c(SENTINEL);
        self.e(&[0x51]);
        self.guard("keyed read needs the interpreter");
        Some(v)
    }
    /// Whether `Object.prototype` has no `name` property and no prototype above it.
    fn object_proto_lacks(&mut self, proto: u32, name: &str) -> bool {
        let Some(id) = ObjectId::from_raw(proto) else {
            return false;
        };
        let atom = self.cx.vm.atoms.intern(name);
        let oh = self.cx.vm.heap.header(id);
        oh.kind == ObjectKind::Ordinary
            && oh.flags & wind::heap::FLAG_IS_PROTO != 0
            && oh.shape != ShapeId::PROXY
            && oh.proto.is_none()
            && {
                if oh.shape == ShapeId::DICT {
                    let mut host = wind::DefaultHost;
                    wind::vm::has_property(self.cx.vm, &mut host, Value::from_object(id), atom)
                        .is_ok_and(|has| !has)
                } else {
                    self.cx.vm.heap.shapes.lookup(oh.shape, atom).is_none()
                }
            }
    }
    /// Whether `v` is held by no other live register, outer frame or virtual container.
    fn virtual_exclusive(&self, v: V) -> bool {
        if self.st.regs.iter().filter(|&&r| r == v).count() > 1 {
            return false;
        }
        let outer = self.frames.len().saturating_sub(1);
        if self.frames[..outer].iter().any(|f| f.saved.contains(&v)) {
            return false;
        }
        let live = self.st.regs.iter().copied().chain(
            self.frames[..outer]
                .iter()
                .flat_map(|f| f.saved.iter().copied()),
        );
        for c in live {
            match &self.vals[c as usize].def {
                Def::VirtualArray(elems, _) if elems.contains(&v) => return false,
                Def::VirtualSplit { text, sep } if *text == v || *sep == v => return false,
                Def::VirtualObj { props, .. } if props.iter().any(|(_, e)| *e == v) => {
                    return false;
                }
                _ => {}
            }
        }
        true
    }
    /// Sets or defines `name` on an exclusive virtual object literal without allocating it.
    fn set_virtual_prop(&mut self, i: &Ins, obj: V, v: V, name: &str) -> bool {
        let (class, shape, proto, mut props, cell) = match &self.vals[obj as usize].def {
            Def::VirtualObj {
                class,
                shape,
                proto,
                props,
                cell,
            } => (
                *class,
                *shape,
                *proto,
                props.to_vec().into_boxed_slice(),
                *cell,
            ),
            _ => return false,
        };
        if !self.virtual_exclusive(obj) || v == obj {
            return false;
        }
        let c = SlabClass::from_u8(class).unwrap_or(SlabClass::Class3);
        let cap = u32::from(c.inline_slots());
        let meta = EXTENSIBLE | u32::from(ObjectKind::Ordinary.as_u8()) << 16 | cap << 24;
        let existing = props.iter().position(|(k, _)| &**k == name);
        let next = if existing.is_none() {
            if i.op != Opcode::DefinePropIc || props.len() >= cap.min(8) as usize {
                return false;
            }
            let next = self.cx.next_shape(shape, name);
            if next < 6
                || self.cx.slot((next, meta), name) != Some(Place::Inline(props.len() as u32))
            {
                return false;
            }
            Some(next)
        } else {
            None
        };
        let is_virtual = matches!(
            self.vals[v as usize].def,
            Def::VirtualArray(..)
                | Def::VirtualSplit { .. }
                | Def::VirtualObj { .. }
                | Def::VirtualClosure { .. }
                | Def::VirtualBoundFn { .. }
        );
        let v = if is_virtual { self.make_real(v) } else { v };
        if let Some(idx) = existing {
            props[idx].1 = v;
            let nv = self.lazy(
                T_OBJ,
                Def::VirtualObj {
                    class,
                    shape,
                    proto,
                    props,
                    cell,
                },
            );
            self.st.maps.insert(nv, vec![(shape, meta)]);
            for r in self.st.regs.iter_mut() {
                if *r == obj {
                    *r = nv;
                }
            }
            return true;
        }
        let next = next.expect("checked for a new property");
        let mut next_props = props.into_vec();
        next_props.push((Rc::from(name), v));
        let cell = self.cx.array_scratch();
        let nv = self.lazy(
            T_OBJ,
            Def::VirtualObj {
                class,
                shape: next,
                proto,
                props: next_props.into_boxed_slice(),
                cell,
            },
        );
        self.st.maps.insert(nv, vec![(next, meta)]);
        for r in self.st.regs.iter_mut() {
            if *r == obj {
                *r = nv;
            }
        }
        true
    }
    /// Assigns a dense array's `length` when the helper can shrink it, else the engine.
    fn set_array_len(&mut self, obj: V, v: V) -> bool {
        self.tagged(obj);
        self.tagged(v);
        self.call("h_set_array_len");
        self.e(&[0x45]);
        self.guard("property write needs the interpreter");
        self.effect();
        self.st.arrays.clear();
        true
    }
    /// Writes a property in place or adds it. False when the engine has to do it.
    pub(super) fn set_prop(&mut self, i: &Ins, obj: V, v: V, site: &Site) -> bool {
        let Some(name) = self.name_at(i.c) else {
            let obj = if matches!(
                self.vals[obj as usize].def,
                Def::VirtualObj { .. } | Def::VirtualClosure { .. } | Def::VirtualBoundFn { .. }
            ) {
                self.make_real(obj)
            } else {
                obj
            };
            if i.op != Opcode::SetPropIc || !self.cx.opt.alloc || site.r & R_ENGINE != 0 {
                return false;
            }
            let Some(place) = self.private_place_at(i.c).filter(|&p| p >> 16 == 0) else {
                return false;
            };
            self.closure_id();
            self.tagged(obj);
            self.tagged(v);
            self.i32c(i32::from(place as u16));
            self.call("h_set_private");
            self.e(&[0x45]);
            self.guard("private write needs the interpreter");
            self.effect();
            self.st.loads.retain(|k, _| k.0 == CELL);
            return true;
        };
        let index_name = is_array_index(&name);
        if matches!(
            self.vals[obj as usize].def,
            Def::VirtualObj { .. } | Def::VirtualClosure { .. } | Def::VirtualBoundFn { .. }
        ) {
            if (site.a == T_OBJ || self.ty(obj) == T_OBJ)
                && site.r & R_ENGINE == 0
                && !index_name
                && self.set_virtual_prop(i, obj, v, &name)
            {
                return true;
            }
            let old = obj;
            let obj = self.make_real(old);
            let v = if v == old {
                obj
            } else if matches!(
                self.vals[v as usize].def,
                Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            ) {
                self.make_real(v)
            } else {
                v
            };
            return self.set_prop(i, obj, v, site);
        }
        if site.a != T_OBJ && self.ty(obj) != T_OBJ {
            return false;
        }
        // Definitions never call prototype setters, which elements may hold.
        if index_name && i.op != Opcode::DefinePropIc {
            return false;
        }
        if site.r & R_ENGINE != 0 {
            return false;
        }
        let Some(maps) = self.maps_for(obj, site) else {
            return false;
        };
        let ordinary = u32::from(ObjectKind::Ordinary.as_u8());
        let array = u32::from(ObjectKind::Array.as_u8());
        if index_name && maps.iter().any(|m| meta_kind(*m) != ordinary) {
            return false;
        }
        if &*name == "length" {
            let dense = maps.iter().all(|m| {
                meta_kind(*m) == array
                    && m.0 != 1
                    && m.1 & (IS_PROTO | 0b110 | u32::from(wind::heap::FLAG_SHARED_ELEMENTS)) == 0
            });
            if i.op == Opcode::SetPropIc && site.a == T_OBJ && !maps.is_empty() && dense {
                self.check_maps(obj, &maps);
                if self.dead {
                    return false;
                }
                self.not_proto_or_shared(obj);
                return self.set_array_len(obj, v);
            }
            if maps.iter().any(|m| meta_kind(*m) != ordinary) {
                return false;
            }
        }
        // RegExp, Array and Closure may overwrite own slots; adding needs Ordinary.
        let set_only = i.op == Opcode::SetPropIc;
        let closure = u32::from(ObjectKind::Closure.as_u8());
        let regexp = u32::from(ObjectKind::RegExp.as_u8());
        let bad = |m: &M| {
            let kind = meta_kind(*m);
            if m.0 == 1 || (2..5).contains(&m.0) || m.1 & IS_PROTO != 0 || m.1 & 0b110 != 0 {
                return true;
            }
            match kind {
                k if k == ordinary => false,
                k if k == array || k == regexp => !set_only,
                k if k == closure => !set_only || &*name == "name" || &*name == "prototype",
                _ => true,
            }
        };
        if maps.iter().any(bad) {
            return false;
        }
        let places: Vec<Option<Place>> = maps.iter().map(|m| self.cx.slot(*m, &name)).collect();
        for (m, p) in maps.iter().zip(&places) {
            if p.is_some() && !self.cx.writable(*m, &name)
                || p.is_none() && (m.1 & EXTENSIBLE == 0 || meta_kind(*m) != ordinary)
            {
                return false;
            }
        }
        // Instances of one constructor differ in room until Wind knows what they need. That does
        // not matter while the new property fits in all of them.
        let same_shape = maps.iter().all(|m| m.0 == maps[0].0);
        if places.iter().any(Option::is_none) && maps.len() > 1 && !same_shape {
            if index_name {
                return false;
            }
            return self.set_or_add(i, obj, v, &maps, &name);
        }
        let left = self.check_maps(obj, &maps);
        if self.dead {
            return false;
        }
        if index_name {
            let a = self.addr(obj);
            self.get(a);
            self.load32(8);
            self.guard("object has elements");
        }
        self.not_proto(obj);
        let pairs: Vec<(M, Option<Place>)> = maps
            .into_iter()
            .zip(places)
            .filter(|(m, _)| left.contains(m))
            .collect();
        if let (Some(p), true) = (pairs[0].1, pairs.iter().all(|(_, p)| *p == pairs[0].1)) {
            let (base, off) = self.place_ptr(obj, p);
            let key = Self::slot_key(p);
            // The slot holds this value already.
            if self.st.loads.get(&(obj, key)) == Some(&v) {
                return true;
            }
            self.note_write(obj, v);
            self.get(base);
            self.tagged(v);
            self.store64(off);
            self.effect();
            self.wrote(&[key]);
            if self.cx.opt.facts {
                self.st.loads.insert((obj, key), v);
            }
            return true;
        }
        if pairs[0].1.is_none() {
            let maps: Vec<M> = pairs.iter().map(|(m, _)| *m).collect();
            return self.add_prop(i, obj, v, &maps, &name);
        }
        let (a, shape) = (self.addr(obj), self.local(I32));
        self.note_write(obj, v);
        self.get(a);
        self.load32(0);
        self.set(shape);
        let place_of = |m: M| pairs.iter().find(|x| x.0 == m).and_then(|x| x.1);
        let groups = Self::by(&left, place_of);
        let n = groups.len();
        let before = self.st.clone();
        for (k, (p, maps)) in groups.iter().enumerate() {
            if k + 1 < n {
                self.map_is(a, shape, maps, &left);
                self.if_(VOID);
            }
            let (base, off) = self.place_ptr(obj, p.expect("own slot"));
            self.get(base);
            self.tagged(v);
            self.store64(off);
            self.st = before.clone();
            if k + 1 < n {
                self.else_();
            }
        }
        for _ in 1..n {
            self.end();
        }
        self.effect();
        let keys: Vec<u32> = pairs
            .iter()
            .filter_map(|(_, p)| p.map(Self::slot_key))
            .collect();
        self.wrote(&keys);
        true
    }
    /// Another value can name the object that was written, and with another inline capacity the
    /// same position has another key.
    pub(super) fn wrote(&mut self, keys: &[u32]) {
        self.st
            .loads
            .retain(|k, _| k.0 >= GLOBAL || !keys.contains(&k.1));
    }
    pub(super) fn add_prop(&mut self, i: &Ins, obj: V, v: V, maps: &[M], name: &str) -> bool {
        let next = self.cx.next_shape(maps[0].0, name);
        if next < 6 {
            return false;
        }
        let after: Vec<M> = maps.iter().map(|m| (next, m.1)).collect();
        let Some(place) = self.cx.slot(after[0], name) else {
            return false;
        };
        let mut keys: Vec<u32> = Vec::new();
        for &m in &after {
            if let Some(p) = self.cx.slot(m, name) {
                let key = Self::slot_key(p);
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
        let inline = match place {
            Place::Inline(s) if keys.len() == 1 => Some(s),
            _ => None,
        };
        let a = self.addr(obj);
        if i.op == Opcode::SetPropIc {
            // A setter or read-only property on a prototype would have to see the write.
            // A constructor adds the same ones to instances of many classes.
            const WAYS: u32 = 4;
            let (at, proto) = (self.cx.places(WAYS), self.local(I32));
            self.get(a);
            self.load32(4);
            self.tee(proto);
            self.abs32(at + 8);
            self.e(&[0x47]);
            self.if_(VOID);
            for k in 1..WAYS {
                self.get(proto);
                self.abs32(at + 8 + 16 * k);
                self.e(&[0x47]);
                self.if_(VOID);
            }
            self.i32c(at as i32);
            self.i32c(WAYS as i32);
            self.push(obj, Rep::Obj);
            let name = self.name_id(i.c).expect("named property");
            self.i32c(name);
            self.call("h_fill_add");
            self.e(&[0x45]);
            self.guard("a prototype intercepts the write");
            for _ in 0..WAYS {
                self.end();
            }
        }
        if let Some(s) = inline {
            self.note_write(obj, v);
            self.get(a);
            self.tagged(v);
            self.store64(32 + 8 * s);
            self.get(a);
            self.i32c(next as i32);
            self.store32(0);
        } else {
            self.push(obj, Rep::Obj);
            self.i32c(next as i32);
            self.tagged(v);
            self.call("h_push_slot");
            self.st.moved();
        }
        self.effect();
        // Any other value that could be this object no longer has the old map.
        self.st
            .maps
            .retain(|_, known| !known.iter().any(|m| maps.contains(m)));
        self.st.maps.insert(obj, after);
        if keys.len() == 1 {
            self.wrote(&keys);
            if self.cx.opt.facts {
                self.st.loads.insert((obj, keys[0]), v);
            }
        } else {
            self.st.loads.retain(|k, _| k.0 >= GLOBAL);
        }
        true
    }
    /// Writes a property that objects of some of these shapes have and others get, or that they get
    /// from different shapes.
    fn set_or_add(&mut self, i: &Ins, obj: V, v: V, maps: &[M], name: &str) -> bool {
        // Where it is afterwards, and for a new one also the shape that gets it.
        let mut to: Vec<(M, (Place, Option<u32>))> = Vec::new();
        for &m in maps {
            let found = if let Some(place) = self.cx.slot(m, name) {
                Some((place, None))
            } else {
                let next = self.cx.next_shape(m.0, name);
                let place = (next >= 6)
                    .then(|| self.cx.slot((next, m.1), name))
                    .flatten();
                place.map(|place| (place, Some(m.0)))
            };
            let Some(found) = found else {
                return false;
            };
            to.push((m, found));
        }
        let left = self.check_maps(obj, maps);
        if self.dead {
            return false;
        }
        let of = |m: M| to.iter().find(|x| x.0 == m).map(|x| x.1);
        let groups = Self::by(&left, of);
        let (a, shape) = (self.addr(obj), self.local(I32));
        self.get(a);
        self.load32(0);
        self.set(shape);
        let n = groups.len();
        let before = self.st.clone();
        let (mut after, mut keys) = (Vec::new(), Vec::new());
        for (k, (found, maps)) in groups.iter().enumerate() {
            let Some((place, new)) = *found else {
                continue;
            };
            if k + 1 < n {
                self.map_is(a, shape, maps, &left);
                self.if_(VOID);
            }
            keys.push(Self::slot_key(place));
            if new.is_some() {
                self.st.maps.insert(obj, maps.clone());
                let added = self.add_prop(i, obj, v, maps, name);
                assert!(added, "looked at above");
                after.extend(self.st.maps.get(&obj).into_iter().flatten());
            } else {
                self.note_write(obj, v);
                let (base, off) = self.place_ptr(obj, place);
                self.get(base);
                self.tagged(v);
                self.store64(off);
                after.extend(maps);
            }
            self.st = before.clone();
            if k + 1 < n {
                self.else_();
            }
        }
        for _ in 1..n {
            self.end();
        }
        self.effect();
        self.st.moved();
        self.st
            .maps
            .retain(|_, known| !known.iter().any(|m| left.contains(m)));
        if self.cx.opt.facts && shapes_in(&after) <= 4 {
            self.st.maps.insert(obj, after);
        }
        self.wrote(&keys);
        true
    }
    fn count_made(&mut self, class: u8) {
        let made = self.cx.abs.made + 4 * u32::from(class);
        self.i32c(0);
        self.abs32(made);
        self.i32c(1);
        self.e(&[0x6A]);
        self.store32(made);
    }
    /// Reserves a cell of `class`: its value, address local and inline capacity.
    fn new_cell(&mut self, class: u8) -> (V, u32, u32) {
        let c = SlabClass::from_u8(class).unwrap_or(SlabClass::Class3);
        let cap = u32::from(c.inline_slots());
        let head = self.cx.abs.free_heads + 4 * u32::from(class);
        let cells = self.cells();
        let v = self.val(Rep::Obj, T_OBJ, Def::Plain);
        let id = self.vals[v as usize].local;
        let a = self.local(I32);
        self.abs32(head);
        self.tee(id);
        self.if_(VOID);
        self.i32c(0);
        self.get(cells);
        self.get(id);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.load32(0);
        self.store32(head);
        self.count_made(class);
        self.else_();
        // The rest of a page that was never used.
        let (next, end) = (
            self.cx.abs.bump_next + 4 * u32::from(class),
            self.cx.abs.bump_end + 4 * u32::from(class),
        );
        self.abs32(next);
        self.tee(id);
        self.i32c(c.granules_per_cell() as i32);
        self.e(&[0x6A]);
        self.tee(a);
        self.abs32(end);
        self.e(&[0x4D]);
        self.if_(VOID);
        self.i32c(0);
        self.get(a);
        self.store32(next);
        self.count_made(class);
        self.else_();
        self.i32c(i32::from(class));
        self.call("h_alloc");
        self.set(id);
        self.abs32(self.cx.abs.cells_ptr);
        self.set(cells);
        self.end();
        self.end();
        self.get(cells);
        self.get(id);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.set(a);
        // The cells may have moved on the slow path. The shared local follows them, addresses taken
        // before do not.
        self.st.moved();
        self.st.cells = true;
        self.st.fresh.insert(v);
        (v, a, cap)
    }
    /// A new ordinary object without properties. `proto` pushes the prototype's id.
    pub(super) fn alloc(&mut self, class: u8, proto: impl FnOnce(&mut Self)) -> V {
        let (v, a, cap) = self.new_cell(class);
        self.get(a);
        proto(self);
        self.e(&[0xAD, 0x42, 32, 0x86]);
        self.store64(0);
        for off in [8, 16] {
            self.get(a);
            self.i64c(0);
            self.store64(off);
        }
        let meta = EXTENSIBLE | u32::from(ObjectKind::Ordinary.as_u8()) << 16 | cap << 24;
        self.get(a);
        self.i64c(u64::from(meta));
        self.store64(24);
        let undef = Value::UNDEFINED.to_bits().to_le_bytes();
        for s in (0..cap).step_by(2) {
            self.get(a);
            self.e(&[0xFD, 0x0C]);
            self.e(&undef);
            self.e(&undef);
            self.e(&[0xFD, 0x0B, 3]);
            let off = u64::from(32 + 8 * s);
            uleb(&mut self.blocks[self.cur].code, off);
        }
        self.st.addrs.insert(v, a);
        self.st.maps.insert(v, vec![(0, meta)]);
        v
    }
    /// Allocates an ordinary object with `shape`, `proto` and inline properties at `props`.
    pub(super) fn alloc_virtual_obj(
        &mut self,
        class: u8,
        shape: u32,
        proto: u32,
        props: &[(Rc<str>, V)],
    ) -> V {
        let mut seen: Vec<(V, V)> = Vec::new();
        let mut vals: Vec<V> = Vec::with_capacity(props.len());
        for (_, ev) in props {
            let ev = *ev;
            let lazy = matches!(
                self.vals[ev as usize].def,
                Def::Keys(_)
                    | Def::ForIn { .. }
                    | Def::TypeOf(_)
                    | Def::VirtualArray(..)
                    | Def::VirtualSplit { .. }
                    | Def::VirtualObj { .. }
                    | Def::VirtualClosure { .. }
                    | Def::VirtualBoundFn { .. }
            );
            let val = if lazy {
                if let Some(&(_, w)) = seen.iter().find(|&&(x, _)| x == ev) {
                    w
                } else {
                    let w = self.make_real(ev);
                    seen.push((ev, w));
                    w
                }
            } else {
                ev
            };
            vals.push(val);
        }
        let (v, a, cap) = self.new_cell(class);
        let meta = EXTENSIBLE | u32::from(ObjectKind::Ordinary.as_u8()) << 16 | cap << 24;
        self.get(a);
        self.i64c(u64::from(shape) | u64::from(proto) << 32);
        self.store64(0);
        for off in [8, 16] {
            self.get(a);
            self.i64c(0);
            self.store64(off);
        }
        self.get(a);
        self.i64c(u64::from(meta));
        self.store64(24);
        let count = vals.len().min(cap as usize);
        for (k, &val) in vals.iter().take(count).enumerate() {
            self.get(a);
            self.tagged(val);
            self.store64(32 + 8 * k as u32);
        }
        let mut k = count;
        if k % 2 == 1 && k < cap as usize {
            self.get(a);
            self.i64c(Value::UNDEFINED.to_bits());
            self.store64(32 + 8 * k as u32);
            k += 1;
        }
        if k < cap as usize {
            let undef = Value::UNDEFINED.to_bits().to_le_bytes();
            while k + 1 < cap as usize {
                self.get(a);
                self.e(&[0xFD, 0x0C]);
                self.e(&undef);
                self.e(&undef);
                self.e(&[0xFD, 0x0B, 3]);
                let off = u64::from(32 + 8 * k as u32);
                uleb(&mut self.blocks[self.cur].code, off);
                k += 2;
            }
        }
        self.st.addrs.insert(v, a);
        self.st.maps.insert(v, vec![(shape, meta)]);
        v
    }
    /// A new empty array: a `Class0` cell with `DENSE_ARRAY` shape and no elements storage.
    pub(super) fn alloc_empty_array(&mut self) -> V {
        let c = SlabClass::Class0;
        let class = c as u8;
        let head = self.cx.abs.free_heads + 4 * u32::from(class);
        let cells = self.cells();
        let v = self.val(Rep::Obj, T_OBJ, Def::Plain);
        let id = self.vals[v as usize].local;
        let a = self.local(I32);
        self.abs32(head);
        self.tee(id);
        self.if_(VOID);
        self.i32c(0);
        self.get(cells);
        self.get(id);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.load32(0);
        self.store32(head);
        self.count_made(class);
        self.else_();
        // The rest of a page that was never used.
        let (next, end) = (
            self.cx.abs.bump_next + 4 * u32::from(class),
            self.cx.abs.bump_end + 4 * u32::from(class),
        );
        self.abs32(next);
        self.tee(id);
        self.i32c(c.granules_per_cell() as i32);
        self.e(&[0x6A]);
        self.tee(a);
        self.abs32(end);
        self.e(&[0x4D]);
        self.if_(VOID);
        self.i32c(0);
        self.get(a);
        self.store32(next);
        self.count_made(class);
        self.else_();
        self.i32c(i32::from(class));
        self.call("h_alloc");
        self.set(id);
        self.abs32(self.cx.abs.cells_ptr);
        self.set(cells);
        self.end();
        self.end();
        self.get(cells);
        self.get(id);
        self.e(&[0x41, 4, 0x74, 0x6A]);
        self.set(a);
        // The cells may have moved on the slow path. The shared local follows them, addresses taken
        // before do not.
        self.st.moved();
        self.st.cells = true;
        self.st.fresh.insert(v);
        self.get(a);
        self.abs32(area() + AREA_ARRAY_PROTO);
        self.e(&[0xAD, 0x42, 32, 0x86]);
        self.i64c(u64::from(ShapeId::DENSE_ARRAY.0));
        self.e(&[0x84]);
        self.store64(0);
        for off in [8, 16] {
            self.get(a);
            self.i64c(0);
            self.store64(off);
        }
        let meta = EXTENSIBLE | u32::from(ObjectKind::Array.as_u8()) << 16;
        self.get(a);
        self.i64c(u64::from(meta));
        self.store64(24);
        self.st.addrs.insert(v, a);
        if self.cx.opt.facts {
            self.st.maps.insert(v, vec![(5, meta)]);
        }
        v
    }
}
/// The place of a private member in an IC atom: the upvalue of its key and how it is used.
fn private_place_atom(atom: wind::Atom) -> Option<u32> {
    const PRIVATE_NAME: u32 = 0x6800_0000;
    let name = atom.symbol_id()?.0;
    (name & PRIVATE_NAME == PRIVATE_NAME).then_some(name & !PRIVATE_NAME)
}
