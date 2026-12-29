use crate::builtins::describe::value_text;
use crate::host::PropDesc;
use crate::builtins::proxy;
fn descriptor_from_object(
    vm: &mut Vm,
    host: Host<'_>,
    value: Value,
    detailed: bool,
) -> R<PropDesc> {
        let message = if detailed {
            format!(
                "Property description must be an object: {}",
                value_text(vm, value)
            )
        } else {
            "property description must be an object".to_owned()
        };
        return Err(err(ErrorKind::TypeError, &message));
    if let Some(result) = read_plain_desc(vm, id, detailed) {
        return result.map(|desc| PropDesc::from(&desc));
    let mut desc = PropDesc::default();
        vm.root_temp(found);
                if !detailed {
                    return Err(err(ErrorKind::TypeError, "accessor must be callable"));
                }
                let kind = if field == Atom::GET {
                    "Getter"
                } else {
                    "Setter"
                };
                let text = value_text(vm, found);
                return Err(err(
                    ErrorKind::TypeError,
                    &format!("{kind} must be a function: {text}"),
                ));
    if desc.is_accessor() && (desc.value.is_some() || desc.writable.is_some()) {
        if !detailed {
            return Err(err(
                ErrorKind::TypeError,
                "invalid descriptor with mixed fields",
            ));
        }
        let text = value_text(vm, Value::from_object(id));
        return Err(err(
            ErrorKind::TypeError,
            &format!(
                "Invalid property descriptor. Cannot both specify accessors and a value or writable attribute, {text}"
            ),
        ));
fn read_plain_desc(vm: &mut Vm, id: ObjectId, detailed: bool) -> Option<R<Desc>> {
    Some(validate_desc(vm, id, desc, detailed))
fn validate_desc(vm: &Vm, id: ObjectId, desc: Desc, detailed: bool) -> R<Desc> {
    for (value, label) in [(desc.get, "Getter"), (desc.set, "Setter")] {
        let Some(found) = value else {
            continue;
        };
        if found.is_undefined() || is_callable(vm, found) {
            continue;
        }
        if !detailed {
            return Err(err(ErrorKind::TypeError, "accessor must be callable"));
        }
        let text = value_text(vm, found);
            &format!("{label} must be a function: {text}"),
        if !detailed {
            return Err(err(
                ErrorKind::TypeError,
                "invalid descriptor with mixed fields",
            ));
        }
/// Defines a new non-index property directly in a plain ordinary object's shape.
    if let Some(result) = define_plain_new(vm, id, key, desc) {
fn define_plain_new(vm: &mut Vm, id: ObjectId, key: KeyKind, desc: &Desc) -> Option<R<bool>> {
    if vm.global_object == Some(id) {
    if header.kind != ObjectKind::Ordinary
        || matches!(header.shape, ShapeId::DICT | ShapeId::PROXY)
        || crate::vm::property_cold::atom_index(vm, atom).is_some()
        || (header.shape != ShapeId::EMPTY && vm.heap.shapes.lookup(header.shape, atom).is_some())
    {
    if desc.accessor() {
        let getter = desc.get.unwrap_or(Value::UNDEFINED);
        let setter = desc.set.unwrap_or(Value::UNDEFINED);
        let flags = flags.union(PropertyFlags::ACCESSOR);
        return store_accessor_in_shape(vm, id, atom, flags, getter, setter).then_some(Ok(true));
    }
    let next = vm.heap.shapes.transition_bounded(header.shape, atom, flags);
    if next == ShapeId::DICT {
        return None;
    }
    let offset = vm.heap.shapes.shape(next).map(|s| s.last_slot().offset)?;
    vm.heap.set_shape(id, next);
    let written = if offset < u16::from(header.inline_cap) {
        vm.heap.set_inline_value(id, offset as u8, value);
        true
    } else {
        write_own_slot(vm, id, offset, value).is_ok()
    };
    if !written {
        vm.heap.set_shape(id, header.shape);
        return None;
    }
    if header.flags & FLAG_IS_PROTO != 0 {
        vm.heap.shapes.bump_proto_for_object(id);
    }
    Some(Ok(true))
    vm: &mut Vm,
    id: ObjectId,
    atom: Atom,
    flags: PropertyFlags,
    getter: Value,
    setter: Value,
) -> bool {
    let header = vm.heap.header(id);
    if !suited
        || matches!(header.shape, ShapeId::DICT | ShapeId::PROXY)
        || vm.global_object == Some(id)
        || crate::vm::property_cold::atom_index(vm, atom).is_some()
    {
        return false;
    }
    let next = vm
        .heap
        .shapes
        .transition_bounded(header.shape, atom, stored);
    if next == ShapeId::DICT {
        return false;
    }
    let Some(offset) = vm.heap.shapes.shape(next).map(|s| s.last_slot().offset) else {
        return false;
    };
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(id));
    vm.root_temp(getter);
    vm.heap.set_shape(id, next);
    let ok = if offset < u16::from(header.inline_cap) {
        true
    } else {
    };
    if !ok {
        vm.heap.set_shape(id, header.shape);
    }
    vm.exit_roots(base);
    if ok {
        vm.heap.shapes.bump_own_accessor_epoch();
        if header.flags & FLAG_IS_PROTO != 0 {
            vm.heap.shapes.bump_proto_for_object(id);
        }
    }
    ok
}

/// Converts an object to a descriptor, which holds only the fields that the object has or
/// inherits. The caller has a root frame open, because a later field can run page code.
pub(super) fn to_desc(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Desc> {
    Ok(Desc::from(descriptor_from_object(vm, host, value, true)?))
}

/// Reads a property descriptor without the detailed messages that defineProperty uses.
pub(crate) fn to_property_descriptor(vm: &mut Vm, host: Host<'_>, value: Value) -> R<PropDesc> {
    descriptor_from_object(vm, host, value, false)
}

fn entry_to_prop(entry: OwnEntry) -> PropDesc {
    let flags = entry.flags;
    let (enumerable, configurable) = (
        flags.contains(PropertyFlags::ENUMERABLE),
        flags.contains(PropertyFlags::CONFIGURABLE),
    );
    if flags.is_accessor() {
        PropDesc::accessor(entry.value, entry.setter, enumerable, configurable)
    } else {
        PropDesc::data(entry.value, flags.is_writable(), enumerable, configurable)
    }
}
pub(crate) fn entry_from_desc(desc: &PropDesc) -> OwnEntry {
    let mut flags = PropertyFlags::NONE;
    if desc.enumerable == Some(true) {
        flags = flags.union(PropertyFlags::ENUMERABLE);
    }
    if desc.configurable == Some(true) {
        flags = flags.union(PropertyFlags::CONFIGURABLE);
    }
    if desc.is_accessor() {
        return OwnEntry {
            flags: flags.union(PropertyFlags::ACCESSOR),
            value: desc.get.unwrap_or(Value::UNDEFINED),
            setter: desc.set.unwrap_or(Value::UNDEFINED),
        };
    }
    if desc.writable == Some(true) {
        flags = flags.union(PropertyFlags::WRITABLE);
    }
    OwnEntry {
        flags,
        value: desc.value.unwrap_or(Value::UNDEFINED),
        setter: Value::UNDEFINED,
    }
}
pub(crate) fn merge_desc(vm: &Vm, cur: OwnEntry, desc: &Desc) -> Option<OwnEntry> {
    let current = entry_to_prop(cur);
    let incoming = PropDesc::from(desc);
    if !proxy::is_compatible_descriptor(vm, true, &incoming, Some(&current)) {
        return None;
    }
    Some(entry_from_desc(&proxy::merge_descriptor(
        &current, &incoming,
    )))
}
pub(super) fn fresh_entry(desc: &Desc) -> OwnEntry {
    entry_from_desc(&PropDesc::from(desc))
}
                .eval_script("var dpSym = Symbol.toStringTag;")

    #[test]
    fn define_accessor_keeps_plain_objects_in_shapes() {
        let source = r#"
            const out = [];
            const get = () => 7;
            const o = Object.defineProperty({}, "x", { get, enumerable: true, configurable: true });
            const d = Object.getOwnPropertyDescriptor(o, "x");
            out.push([o.x, d.enumerable, d.configurable, String(d.set)].join(","));

            const rp = {};
            Reflect.defineProperty(rp, "g", { get, set(v) {} });
            const rd = Object.getOwnPropertyDescriptor(rp, "g");
            out.push([rp.g, typeof rd.get, typeof rd.set].join(","));

            const c = Object.create(null, { y: { get, set(v) {}, configurable: true } });
            out.push([c.y, Object.getOwnPropertyDescriptor(c, "y").enumerable].join(","));

            const p = Object.defineProperties({}, { a: { value: 1 }, b: { get } });
            out.push([p.a, p.b, Object.keys(p).join("")].join(","));

            Object.defineProperty(o, "x", { get: () => 9, enumerable: true });
            out.push(o.x);

            let mixed = "ok";
            try { Object.defineProperty({}, "z", { get, value: 1 }); } catch (e) { mixed = e.name; }
            out.push(mixed);
            let bad = "ok";
            try { Object.defineProperty({}, "z", { get: 5 }); } catch (e) { bad = e.name; }
            out.push(bad);

            const gs = Object.defineProperty({}, "v", { get: () => 1, configurable: true });
            Object.defineProperty(gs, "v", {
                get: () => 3, set(x) { gs.n = x; }, configurable: true,
            });
            gs.v = 5;
            out.push([gs.v, gs.n].join(","));

            const f = Object.freeze(Object.defineProperty({}, "k", { get }));
            out.push([f.k, Object.isFrozen(f)].join(","));
            out.push(String(Object.getOwnPropertyDescriptor([1, 2], "length").value));
            out.join("|");
        "#;
        assert_eq!(
            eval(source),
            "7,true,true,undefined|7,function,function|7,false|1,7,|9|TypeError|TypeError|3,5|7,true|2",
        );
    }
