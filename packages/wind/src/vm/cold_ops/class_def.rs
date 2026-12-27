// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::builtins::function::FLAG_BOUND;
use crate::builtins::object::CLOSURE_META_FLAG;
use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::compiler::bytecode::{
    CLASS_DEF_CTOR_HOME, CLASS_DEF_FIELDS_HOME, CLASS_DEF_IMPLICIT, ChunkBody, ClassMember,
    ClassMemberKind,
};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CTOR, FLAG_IS_PROTO, ObjHeader, ObjectKind, SlabClass};
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, Value};

use crate::host::HostHooks;
use crate::vm::{Vm, call_cold, instance_of, property, property_errors, upvalue};

use super::super::{read_reg, set_dest};

struct ResolvedMember {
    atom: Atom,
    flags: PropertyFlags,
    kind: ResolvedKind,
}

enum ResolvedKind {
    Method {
        chunk: ChunkId,
        needs_home: bool,
    },
    Getter {
        chunk: ChunkId,
        needs_home: bool,
    },
    AccessorPair {
        get: Option<(ChunkId, bool)>,
        set: Option<(ChunkId, bool)>,
    },
    ConstField {
        value: Value,
    },
}

struct ClassSnapshot {
    ctor_chunk: ChunkId,
    ctor_length: u16,
    name_val: Value,
    fields_chunk: Option<ChunkId>,
    flags: u8,
    proto_shape: ShapeId,
    ctor_shape: ShapeId,
    proto_members: Vec<ResolvedMember>,
    static_members: Vec<ResolvedMember>,
}

#[derive(Clone, Copy)]
struct FixedSlot {
    atom: Atom,
    flags: PropertyFlags,
}

const CTOR_FIXED: [FixedSlot; 3] = [
    FixedSlot {
        atom: Atom::LENGTH,
        flags: PropertyFlags::CONFIGURABLE,
    },
    FixedSlot {
        atom: Atom::NAME,
        flags: PropertyFlags::CONFIGURABLE,
    },
    FixedSlot {
        atom: Atom::PROTOTYPE,
        flags: PropertyFlags::NONE,
    },
];

#[optimize(size)]
fn internal_error(message: &'static str) -> JsError {
    JsError::new(ErrorKind::InternalError, message)
}

#[optimize(size)]
fn resolve_members(
    body: &ChunkBody,
    members: &[ClassMember],
) -> Result<Vec<ResolvedMember>, JsError> {
    let mut out = Vec::new();
    for member in members {
        let flags = member.kind.property_flags();
        let kind = match member.kind {
            ClassMemberKind::Method {
                child_idx,
                needs_home,
            } => ResolvedKind::Method {
                chunk: member_child(body, child_idx)?,
                needs_home,
            },
            ClassMemberKind::Getter {
                get_idx,
                needs_home,
            } => ResolvedKind::Getter {
                chunk: member_child(body, get_idx)?,
                needs_home,
            },
            ClassMemberKind::AccessorPair {
                get_idx,
                set_idx,
                get_needs_home,
                set_needs_home,
            } => {
                let get = if get_idx == u16::MAX {
                    None
                } else {
                    Some((member_child(body, get_idx)?, get_needs_home))
                };
                let set = if set_idx == u16::MAX {
                    None
                } else {
                    Some((member_child(body, set_idx)?, set_needs_home))
                };
                ResolvedKind::AccessorPair { get, set }
            }
            ClassMemberKind::ConstField { const_idx } => {
                let value = *body
                    .consts
                    .get(usize::from(const_idx))
                    .ok_or_else(|| internal_error("class member constant out of range"))?;
                ResolvedKind::ConstField { value }
            }
        };
        out.push(ResolvedMember {
            atom: member.atom,
            flags,
            kind,
        });
    }
    Ok(out)
}

#[optimize(size)]
fn member_child(body: &ChunkBody, index: u16) -> Result<ChunkId, JsError> {
    if index == u16::MAX {
        return Err(internal_error("class member child is missing"));
    }
    body.child_chunks()
        .get(usize::from(index))
        .copied()
        .ok_or_else(|| internal_error("class member child out of range"))
}

#[optimize(size)]
fn snapshot_class(vm: &mut Vm, chunk: ChunkId, def_idx: u16) -> Result<ClassSnapshot, JsError> {
    let body = vm.chunk_body(chunk)?;
    let def = body
        .class_defs()
        .get(usize::from(def_idx))
        .ok_or_else(|| internal_error("class definition out of range"))?;
    let name_val = if def.name_const == u16::MAX {
        Value::from_string(StringId::EMPTY)
    } else {
        *body
            .consts
            .get(usize::from(def.name_const))
            .ok_or_else(|| internal_error("class name constant out of range"))?
    };
    let ctor_chunk = *body
        .child_chunks()
        .get(usize::from(def.ctor_child))
        .ok_or_else(|| internal_error("class constructor child out of range"))?;
    let fields_chunk = if def.fields_child == u16::MAX {
        None
    } else {
        Some(
            *body
                .child_chunks()
                .get(usize::from(def.fields_child))
                .ok_or_else(|| internal_error("class fields child out of range"))?,
        )
    };
    let proto_members = resolve_members(body, &def.proto_members)?;
    let static_members = resolve_members(body, &def.static_members)?;
    Ok(ClassSnapshot {
        ctor_chunk,
        ctor_length: def.ctor_length,
        name_val,
        fields_chunk,
        flags: def.flags,
        proto_shape: def.proto_shape,
        ctor_shape: def.ctor_shape,
        proto_members,
        static_members,
    })
}

#[optimize(size)]
fn extend_shape(vm: &mut Vm, start: ShapeId, fields: bool, members: &[ResolvedMember]) -> ShapeId {
    let mut shape = start;
    if fields {
        let atom = crate::compiler::private_atom(Atom::FIELD_INIT);
        let flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
        shape = vm.heap.shapes.transition_named(shape, atom, flags);
    }
    for member in members {
        if shape == ShapeId::DICT {
            break;
        }
        shape = vm
            .heap
            .shapes
            .transition_named(shape, member.atom, member.flags);
    }
    shape
}

#[optimize(size)]
fn cache_class_shapes(
    vm: &mut Vm,
    chunk: ChunkId,
    def_idx: u16,
    proto: Option<ShapeId>,
    ctor: Option<ShapeId>,
) {
    let Some(def) = vm
        .chunks
        .get_mut(chunk)
        .and_then(|entry| entry.as_resident_mut())
        .and_then(|body| body.class_defs_mut().get_mut(usize::from(def_idx)))
    else {
        return;
    };
    if let Some(shape) = proto {
        def.proto_shape = shape;
    }
    if let Some(shape) = ctor {
        def.ctor_shape = shape;
    }
}

#[optimize(size)]
fn rooted_closure_with_home(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
    home: Option<ObjectId>,
) -> Result<Value, JsError> {
    let id = upvalue::create_closure_with(
        vm,
        reg_base,
        parent_closure,
        chunk,
        None,
        home,
        SlabClass::Class0,
    )?;
    let value = Value::from_object(id);
    vm.root_temp(value);
    Ok(value)
}

#[optimize(size)]
fn member_closure(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    chunk: ChunkId,
    needs_home: bool,
    home_obj: ObjectId,
) -> Result<Value, JsError> {
    rooted_closure_with_home(
        vm,
        reg_base,
        parent_closure,
        chunk,
        needs_home.then_some(home_obj),
    )
}

#[optimize(size)]
fn member_value(
    vm: &mut Vm,
    reg_base: u32,
    parent_closure: ObjectId,
    member: &ResolvedMember,
    home_obj: ObjectId,
) -> Result<Value, JsError> {
    match member.kind {
        ResolvedKind::Method { chunk, needs_home } | ResolvedKind::Getter { chunk, needs_home } => {
            member_closure(vm, reg_base, parent_closure, chunk, needs_home, home_obj)
        }
        ResolvedKind::AccessorPair { get, set } => {
            let get_val = match get {
                Some((chunk, needs_home)) => {
                    member_closure(vm, reg_base, parent_closure, chunk, needs_home, home_obj)?
                }
                None => Value::UNDEFINED,
            };
            let set_val = match set {
                Some((chunk, needs_home)) => {
                    member_closure(vm, reg_base, parent_closure, chunk, needs_home, home_obj)?
                }
                None => Value::UNDEFINED,
            };
            let pair = property::alloc_accessor_pair(vm, get_val, set_val);
            let value = Value::from_object(pair);
            vm.root_temp(value);
            Ok(value)
        }
        ResolvedKind::ConstField { value } => Ok(value),
    }
}

#[optimize(size)]
fn dict_insert_slot(vm: &mut Vm, raw: u32, atom: Atom, flags: PropertyFlags, value: Value) {
    let (value, setter, stored) = if flags.is_accessor() {
        let (getter, setter) = property::read_shaped_accessor(vm, flags, value);
        (getter, setter, flags.without_accessor_pair())
    } else {
        (value, Value::UNDEFINED, flags)
    };
    if let Some(mut dict) = vm.heap.dicts.get_raw_mut(raw) {
        let _ = dict.insert(atom, stored, value, setter);
    }
}

#[optimize(size)]
fn write_shaped_object(vm: &mut Vm, id: ObjectId, shape: ShapeId, values: &[Value]) {
    let mut header = vm.heap.header(id);
    let cap = usize::from(header.inline_cap);
    for (slot, &value) in values.iter().take(cap).enumerate() {
        vm.heap.set_inline_value(id, slot as u8, value);
    }
    if values.len() > cap {
        let buffer = vm.heap.alloc_overflow(&values[cap..]);
        header.aux = buffer.raw();
    }
    header.shape = shape;
    vm.heap.set_header(id, &header);
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn finish_dict_object(
    vm: &mut Vm,
    id: ObjectId,
    values: &[Value],
    fixed: &[FixedSlot],
    members: &[ResolvedMember],
) {
    let Ok(raw) = crate::builtins::reflect::ensure_dict(vm, id) else {
        return;
    };
    let mut index = 0usize;
    for slot in fixed {
        dict_insert_slot(vm, raw, slot.atom, slot.flags, values[index]);
        index += 1;
    }
    for member in members {
        dict_insert_slot(vm, raw, member.atom, member.flags, values[index]);
        index += 1;
    }
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn finish_proto_dict(
    vm: &mut Vm,
    id: ObjectId,
    values: &[Value],
    has_fields: bool,
    members: &[ResolvedMember],
) {
    let flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    let mut fixed: Vec<FixedSlot> = Vec::new();
    fixed.push(FixedSlot {
        atom: Atom::CONSTRUCTOR,
        flags,
    });
    if has_fields {
        fixed.push(FixedSlot {
            atom: crate::compiler::private_atom(Atom::FIELD_INIT),
            flags,
        });
    }
    finish_dict_object(vm, id, values, &fixed, members);
}

#[optimize(size)]
fn resolve_heritage(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    heritage_reg: u16,
) -> Result<(Option<ObjectId>, Option<ObjectId>), JsError> {
    if heritage_reg == 0xFFFF {
        return Ok((vm.intrinsics.function_proto, vm.intrinsics.object_proto));
    }
    let heritage = read_reg(vm, base, heritage_reg as u8);
    if heritage.is_null() {
        return Ok((vm.intrinsics.function_proto, None));
    }
    if let Some(parent_id) = heritage.as_object() {
        let header = vm.heap.header(parent_id);
        let ctor = header.flags & (FLAG_CTOR | FLAG_NON_CONSTRUCTIBLE | FLAG_BOUND) == FLAG_CTOR;
        if header.kind == ObjectKind::Closure
            && ctor
            && let Some(Some(proto_id)) = instance_of::constructor_prototype(vm, parent_id)
        {
            return Ok((Some(parent_id), Some(proto_id)));
        }
    }
    if !call_cold::value_is_constructor(vm, heritage) {
        return Err(property_errors::not_a_base_class(vm, heritage));
    }
    let value = property::get_property(vm, host, heritage, vm.atom_prototype)?;
    if value.is_null() {
        return Ok((heritage.as_object(), None));
    }
    if let Some(proto_id) = value.as_object() {
        return Ok((heritage.as_object(), Some(proto_id)));
    }
    Err(property_errors::base_without_prototype(vm, value))
}

#[optimize(size)]
fn define_class_rooted(
    vm: &mut Vm,
    base: usize,
    dest_reg: u8,
    def_idx: u16,
    ctor_proto: Option<ObjectId>,
    parent_proto: Option<ObjectId>,
) -> Result<(), JsError> {
    let Some(frame) = vm.frames.last().copied() else {
        return Err(internal_error("no active frame for class"));
    };
    let (reg_base, parent_closure, chunk) = (frame.reg_base(), frame.closure(), frame.chunk());
    let snap = snapshot_class(vm, chunk, def_idx)?;
    if snap.name_val.is_gc_managed() {
        vm.root_temp(snap.name_val);
    }
    let mut proto_shape = snap.proto_shape;
    if proto_shape == ShapeId::EMPTY {
        let start = instance_of::fn_proto_shape(vm);
        proto_shape = extend_shape(vm, start, snap.fields_chunk.is_some(), &snap.proto_members);
        if proto_shape != ShapeId::DICT {
            cache_class_shapes(vm, chunk, def_idx, Some(proto_shape), None);
        }
    }
    let mut ctor_shape = snap.ctor_shape;
    if ctor_shape == ShapeId::EMPTY {
        let start = instance_of::class_ctor_shape(vm);
        ctor_shape = extend_shape(vm, start, false, &snap.static_members);
        if ctor_shape != ShapeId::DICT {
            cache_class_shapes(vm, chunk, def_idx, None, Some(ctor_shape));
        }
    }
    let proto_count = 1 + usize::from(snap.fields_chunk.is_some()) + snap.proto_members.len();
    let ctor_count = 3 + snap.static_members.len();
    let mut proto_header = ObjHeader::new(ObjectKind::Ordinary);
    proto_header.shape = ShapeId::EMPTY;
    proto_header.proto = parent_proto;
    proto_header.flags |= FLAG_IS_PROTO;
    let proto_slab = SlabClass::for_prop_count(proto_count.min(u16::MAX as usize) as u16);
    let proto_id = vm.rooted_alloc_object(proto_slab, proto_header);
    let proto_value = Value::from_object(proto_id);
    vm.root_temp(proto_value);
    let ctor_home = (snap.flags & CLASS_DEF_CTOR_HOME != 0).then_some(proto_id);
    let ctor_slab = SlabClass::for_prop_count(ctor_count.min(u16::MAX as usize) as u16);
    let ctor_id = upvalue::create_closure_with(
        vm,
        reg_base,
        parent_closure,
        snap.ctor_chunk,
        Some(ctor_proto),
        ctor_home,
        ctor_slab,
    )?;
    let mut ctor_header = vm.heap.header(ctor_id);
    ctor_header.flags |= FLAG_CTOR | CLOSURE_META_FLAG;
    ctor_header.aux_u32 = u32::from(snap.flags & CLASS_DEF_IMPLICIT != 0);
    vm.heap.set_header(ctor_id, &ctor_header);
    let ctor_value = Value::from_object(ctor_id);
    vm.root_temp(ctor_value);
    let mut proto_values: SmallVec<[Value; 8]> = SmallVec::new();
    proto_values.push(ctor_value);
    if let Some(fields_chunk) = snap.fields_chunk {
        let home = (snap.flags & CLASS_DEF_FIELDS_HOME != 0).then_some(proto_id);
        let value = rooted_closure_with_home(vm, reg_base, parent_closure, fields_chunk, home)?;
        proto_values.push(value);
    }
    for member in &snap.proto_members {
        let value = member_value(vm, reg_base, parent_closure, member, proto_id)?;
        proto_values.push(value);
    }
    let mut ctor_values: SmallVec<[Value; 8]> = SmallVec::new();
    ctor_values.push(Value::from_i32(i32::from(snap.ctor_length)));
    ctor_values.push(snap.name_val);
    ctor_values.push(proto_value);
    for member in &snap.static_members {
        let value = member_value(vm, reg_base, parent_closure, member, ctor_id)?;
        ctor_values.push(value);
    }
    if proto_shape == ShapeId::DICT {
        finish_proto_dict(
            vm,
            proto_id,
            &proto_values,
            snap.fields_chunk.is_some(),
            &snap.proto_members,
        );
    } else {
        write_shaped_object(vm, proto_id, proto_shape, &proto_values);
    }
    if ctor_shape == ShapeId::DICT {
        finish_dict_object(vm, ctor_id, &ctor_values, &CTOR_FIXED, &snap.static_members);
    } else {
        write_shaped_object(vm, ctor_id, ctor_shape, &ctor_values);
    }
    set_dest(vm, base + usize::from(dest_reg), ctor_value);
    Ok(())
}

#[optimize(size)]
pub(crate) fn define_class(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    dest_reg: u8,
    def_idx: u16,
    heritage_reg: u16,
) -> Result<(), JsError> {
    let (ctor_proto, parent_proto) = resolve_heritage(vm, host, base, heritage_reg)?;
    let root_base = vm.enter_roots();
    if let Some(id) = ctor_proto {
        vm.root_temp(Value::from_object(id));
    }
    if let Some(id) = parent_proto {
        vm.root_temp(Value::from_object(id));
    }
    let result = define_class_rooted(vm, base, dest_reg, def_idx, ctor_proto, parent_proto);
    vm.exit_roots(root_base);
    result
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use crate::Engine;
    use crate::compiler::{deserialize_chunk, serialize_chunk, verify_chunk};
    use crate::host::CodeStore;
    use crate::value::ChunkId;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn define_class_shapes_order_descriptors_and_inheritance() {
        let source = r#"(() => {
          class Base {
            static s = 10;
            static neg = -0;
            static tag = "ok";
            constructor(a) { this.a = a; }
            init() {}
            get val() { return this._v; }
            set val(v) { this._v = v; }
            add(x) { return this.a + x; }
            static make(a) { return new this(a); }
          }
          class Sub extends Base {
            x = 1;
            #p = 2;
            add(x) { return super.add(x); }
            get p() { return this.#p; }
            static get kind() { return this._kind; }
            static set kind(v) { this._kind = v; }
            static both() { return super.make(5) instanceof Sub ? "sub" : "no"; }
            static _k = 7;
          }
          const d = (o, k) => Object.getOwnPropertyDescriptor(o, k);
          const flags = (x) => [typeof x.value, typeof x.get, typeof x.set,
            x.writable, x.enumerable, x.configurable].join("/");
          const subNames = Object.getOwnPropertyNames(Sub).join(",");
          const sub = new Sub(5);
          Sub.kind = "set";
          return [
            Object.getOwnPropertyNames(Base).join(","),
            Object.getOwnPropertyNames(Base.prototype).join(","),
            subNames,
            Object.getOwnPropertyNames(Sub.prototype).join(","),
            sub instanceof Base,
            Base.s,
            Base.tag,
            new Base(5).a,
            sub.add(11),
            sub.p,
            Sub.both(),
            Sub.kind,
            Base.prototype.init.name,
            Base.prototype.init.length,
            d(Base.prototype, "val").get.name,
            d(Base.prototype, "val").set.name,
            d(Sub, "kind").get.name,
            flags(d(Base, "prototype")),
            flags(d(Base, "s")),
            flags(d(Base.prototype, "val")),
            flags(d(Sub, "kind")),
          ].join("|");
        })()"#;
        let expected = "length,name,prototype,make,s,neg,tag|constructor,init,val,add|\
length,name,prototype,kind,both,_k|constructor,add,p|true|10|ok|5|16|2|sub|set|\
init|0|get val|set val|get kind|object/undefined/undefined/false/false/false|\
number/undefined/undefined/true/true/true|undefined/function/function//false/true|\
undefined/function/function//false/true";
        assert_eq!(eval(source), expected);
    }

    #[test]
    fn define_class_traps_heritage_order_eval_and_generator() {
        let source = r#"(() => {
          const log = [];
          const NullProtoBase = new Proxy(function() {}, {
            get(t, k) { if (k === "prototype") { log.push("nullp"); return null; } return t[k]; }
          });
          const BadProtoBase = new Proxy(function() {}, {
            get(t, k) { if (k === "prototype") { log.push("bad"); return 42; } return t[k]; }
          });
          const proxyTarget = function() {};
          const proxyProto = {};
          proxyTarget.prototype = proxyProto;
          const ProxyBase = new Proxy(proxyTarget, {
            get(t, k) { log.push("p:" + String(k)); return t[k]; }
          });
          const BoundNoProto = (function() {}).bind(null);
          const BoundWithProto = (function() {}).bind(null);
          BoundWithProto.prototype = { m() { return 7; } };
          const nullClass = class extends null {};
          const r0 = (class extends null {}).name;
          const r1 = Object.getPrototypeOf(nullClass) === Function.prototype;
          let r2;
          try { (class extends BoundNoProto {}); } catch (e) { r2 = e.name; }
          const r3 = new (class extends BoundWithProto {})().m();
          const r4 = new (class extends ProxyBase {})() instanceof proxyTarget;
          let r5;
          try { (class extends 42 {}); } catch (e) { r5 = e.name; }
          const r7 = new (class extends NullProtoBase {})().constructor.name;
          class Order {
            set a(v) { this._a = v; }
            b() {}
            get a() { return this._a; }
          }
          const order = new Order();
          order.a = 11;
          const r8 = Object.getOwnPropertyNames(Order.prototype).join(",");
          const r9 = order.a;
          class StaticOrder {
            static first = 1;
            static second = (() => { log.push("s2:1"); return 2; })();
            static third = 3;
            static name = "Custom";
          }
          const r10 = StaticOrder.first;
          const r11 = StaticOrder.second;
          const r12 = StaticOrder.third;
          const r13 = StaticOrder.name;
          const r14 = Object.getOwnPropertyNames(StaticOrder).join(",");
          let r6;
          try { (class extends BadProtoBase {}); } catch (e) { r6 = e.name; }
          class EvalPriv {
            #v = 9;
            get v() { return eval("this.#v"); }
          }
          const r15 = new EvalPriv().v;
          function* genClass(C = class { #x = 4; read(o) { return o.#x; } }) {
            yield new C().read(new C());
          }
          const r16 = genClass().next().value;
          return [r0, r1, r2, r3, r4, r5, r6, r7, r8, r9, r10, r11, r12, r13, r14,
            r15, r16, log.join(",")].join("|");
        })()"#;
        let expected = "|true|TypeError|7|true|TypeError|TypeError||constructor,a,b|11|1|2|3|\
Custom|length,name,prototype,first,second,third|9|4|p:prototype,nullp,s2:1,bad";
        assert_eq!(eval(source), expected);
    }

    #[test]
    fn define_class_uses_no_computed_branches_and_survives_swap() {
        let mut engine = Engine::new().expect("engine");
        let before = engine.realm().vm.heap.shapes.computed_branches_in_use();
        let classes: String = (0..140)
            .map(|i| {
                format!(
                    "class C{i} {{ m{i}() {{ return {i}; }} get g{i}() {{ return {i}; }} \
                     set g{i}(v) {{}} get h{i}() {{ return 1; }} set h{i}(v) {{}} \
                     static s{i} = {i}; }}\n"
                )
            })
            .collect();
        engine.eval_script(&classes).expect("classes");
        assert_eq!(
            engine.realm().vm.heap.shapes.computed_branches_in_use(),
            before
        );

        struct MemStore {
            entries: Mutex<Vec<Vec<u8>>>,
        }
        impl CodeStore for MemStore {
            fn min_bytes(&self) -> usize {
                1
            }
            fn put(&self, bytes: &[u8]) -> Option<u32> {
                let mut entries = self.entries.lock().expect("entries");
                entries.push(bytes.to_vec());
                Some(entries.len() as u32)
            }
            fn read(&self, key: u32, _offset: usize, _len: usize, out: &mut Vec<u8>) -> bool {
                out.clear();
                out.extend_from_slice(&self.entries.lock().expect("entries")[key as usize - 1]);
                true
            }
            fn release(&self, _key: u32, _len: usize) {}
        }
        let mut engine = Engine::new().expect("engine");
        let first_index = engine.realm().vm.chunks.len();
        let store = Arc::new(MemStore {
            entries: Mutex::new(Vec::new()),
        });
        engine.realm_mut().vm.set_code_store(store.clone());
        let source = r#"
          function runClass() {
            class C {
              x = 1;
              m() { return this.x + 2; }
              get g() { return 4; }
              get h() { return 5; }
              set h(v) { this._h = v; }
              static s = 6;
            }
            const c = new C();
            c.h = 7;
            return [c.m(), c.g, c._h, C.s,
              Object.getOwnPropertyNames(C).join(",")].join("/");
          }
          runClass()
        "#;
        let first = engine.eval_script(source).expect("first");
        let first_chunk = {
            let vm = &engine.realm().vm;
            (first_index..vm.chunks.len())
                .map(ChunkId::from_index)
                .find(|&id| {
                    vm.chunks
                        .get(id)
                        .and_then(|chunk| chunk.as_resident())
                        .is_some_and(|body| !body.class_defs().is_empty())
                })
                .expect("class chunk")
        };
        let (bytes, defs) = {
            let body = engine
                .realm()
                .vm
                .chunks
                .get(first_chunk)
                .and_then(|chunk| chunk.as_resident())
                .expect("body");
            (serialize_chunk(body), body.class_defs().len())
        };
        let decoded = deserialize_chunk(&bytes).expect("decode");
        verify_chunk(&decoded).expect("verify");
        assert_eq!(decoded.class_defs().len(), defs);
        let vm = &mut engine.realm_mut().vm;
        assert!(vm.evict_chunk(first_chunk, store.as_ref()).expect("evict"));
        assert_eq!(engine.eval_script("runClass()").expect("restored"), first);
    }

    #[test]
    fn compiled_create_class_and_object_proto_mutation_invalidation() {
        let source = r#"(() => {
          function _defineProperties(target, props) {
            for (let i = 0; i < props.length; i++) {
              const descriptor = props[i];
              descriptor.enumerable = descriptor.enumerable || false;
              descriptor.configurable = true;
              if ("value" in descriptor) descriptor.writable = true;
              Object.defineProperty(target, descriptor.key, descriptor);
            }
          }
          function _createClass(Constructor, protoProps) {
            if (protoProps) _defineProperties(Constructor.prototype, protoProps);
            return Constructor;
          }
          function X() {}
          const C1 = _createClass(X, [
            { key: "a", value: function() { return 1; } },
            { key: "b", get: function() { return 2; } },
          ]);
          const C2 = _createClass(function X() {}, [
            { key: "a", value: function() { return 3; } },
            { key: "b", get: function() { return 4; } },
          ]);
          const name = C1.name;
          const length = C1.length;
          const a1 = new C1().a();
          const b1 = new C1().b;
          const a2 = new C2().a();
          const b2 = new C2().b;
          const hasA = "a" in C1.prototype;
          const hasZ = "z" in C1.prototype;
          Object.prototype.writable = true;
          const o = Object.defineProperty({}, "k", { value: 2 });
          const writable = Object.getOwnPropertyDescriptor(o, "k").writable;
          const before = o.k;
          o.k = 9;
          const after = o.k;
          Object.defineProperty(Object.prototype, "ro_inherited", {
            value: 1, writable: false, configurable: true,
          });
          const q = {};
          let err = "";
          try {
            (function() { "use strict"; q.ro_inherited = 7; })();
          } catch (e) {
            err = e.name;
          }
          const own = Object.hasOwn(q, "ro_inherited") ? "own" : "";
          return [name, length, a1, b1, a2, b2, hasA, hasZ, writable, before, after,
            err, own].join("|");
        })()"#;
        assert_eq!(eval(source), "X|0|1|2|3|4|true|false|true|2|9|TypeError|");
    }

    #[test]
    fn gc_clears_root_shape_and_addition_caches() {
        let mut engine = Engine::new().expect("engine");
        let warm = r#"
          var nullRoot = Object.create(null);
          var child = Object.create(nullRoot);
          child.warmRoot = 1;
          var plain = {};
          plain.warmObjectProto = 1;
          var descriptor = {};
          Object.defineProperty({}, "probe", descriptor);
          var dead = {};
          for (var i = 0; i < 40; i++) dead["gcshape" + i] = i;
          var key = ["dead", "key"].join("_");
          dead[key] = 1;
          delete dead[key];
          dead = null;
          "ok"
        "#;
        assert_eq!(engine.eval_script(warm).expect("warm"), "ok");
        let shapes = "for (let i = 0; i < 40; i++) { \
                      let p = Object.create(null); p['many' + i] = i; } 0";
        engine.eval_script(shapes).expect("shapes");
        let vm = &mut engine.realm_mut().vm;
        vm.collect_garbage(&mut crate::DefaultHost);
        while vm.heap.unswept.is_some() {
            vm.heap.sweep_step();
        }
        let probe = vm.atoms.intern("__ks_gc_cache_probe");
        assert!(vm.reclaim_atoms(0) > 0);
        assert!(vm.atoms.resolve(probe).is_none());
        let after = r#"
          var nullRoot2 = Object.create(null);
          Object.defineProperty(nullRoot2, "warmRoot", {
            value: 1, writable: false, configurable: true,
          });
          var child2 = Object.create(nullRoot2);
          var threw = "";
          try {
            (function() { "use strict"; child2.warmRoot = 2; })();
          } catch (e) {
            threw = e.name;
          }
          var plain2 = {};
          plain2.warmObjectProto2 = 1;
          [threw, Object.hasOwn(child2, "warmRoot"), plain2.warmObjectProto2].join("|")
        "#;
        assert_eq!(
            engine.eval_script(after).expect("after"),
            "TypeError|false|1"
        );
    }

    #[test]
    fn root_addition_hit_watches_sibling_null_prototype() {
        let source = r#"
      const log = [];
      function writeSloppy(o, v) { o.x = v; }
      function writeStrict(o, v) { "use strict"; o.x = v; }
      const p1 = Object.create(null);
      const p2 = Object.create(null);
      for (let i = 0; i < 10; i++) writeSloppy(Object.create(p1), i);
      for (let i = 0; i < 10; i++) writeSloppy(Object.create(p2), i);
      Object.defineProperty(p2, "x", {
        set(v) { log.push("set:" + v); },
        configurable: true,
      });
      const oSetter = Object.create(p2);
      writeSloppy(oSetter, 7);
      const p3 = Object.create(null);
      const p4 = Object.create(null);
      for (let i = 0; i < 10; i++) writeSloppy(Object.create(p3), i);
      for (let i = 0; i < 10; i++) writeSloppy(Object.create(p4), i);
      Object.defineProperty(p4, "x", { value: 99, writable: false, configurable: true });
      const oRoSloppy = Object.create(p4);
      writeSloppy(oRoSloppy, 12);
      const oRoStrict = Object.create(p4);
      let roErr = "";
      try { writeStrict(oRoStrict, 13); } catch (e) { roErr = e.name; }
      class C1 extends null {
        constructor() { return Object.create(new.target.prototype); }
      }
      class C2 extends null {
        constructor() { return Object.create(new.target.prototype); }
      }
      for (let i = 0; i < 10; i++) writeSloppy(new C1(), i);
      for (let i = 0; i < 10; i++) writeSloppy(new C2(), i);
      Object.defineProperty(C2.prototype, "x", {
        set(v) { log.push("c2:" + v); },
        configurable: true,
      });
      const oClass = new C2();
      writeSloppy(oClass, 42);
      [
        log.join(","),
        Object.hasOwn(oSetter, "x"),
        Object.hasOwn(oRoSloppy, "x"),
        oRoSloppy.x,
        Object.hasOwn(oRoStrict, "x"),
        roErr,
        Object.hasOwn(oClass, "x"),
      ].join("|")
    "#;
        assert_eq!(
            eval(source),
            "set:7,c2:42|false|false|99|false|TypeError|false"
        );
    }
}
