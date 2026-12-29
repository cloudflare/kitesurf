
#[test]
fn shape_table_caps_total_shapes() {
    use crate::atom::Atom;
    use crate::shape::{MAX_TOTAL_SHAPES, PropertyFlags, ShapeTable};
    use crate::value::ShapeId;

    let mut table = ShapeTable::new();
    let mut raw = 1_000_000u32;
    while table.len() < MAX_TOTAL_SHAPES {
        let shape = table.transition(ShapeId::EMPTY, Atom(raw), PropertyFlags::DEFAULT);
        assert!(shape.is_dynamic());
        raw += 1;
    }
    assert_eq!(table.len(), MAX_TOTAL_SHAPES);
    let first = table.transition(ShapeId::EMPTY, Atom(1_000_000), PropertyFlags::DEFAULT);
    assert_eq!(
        table.transition_bounded(ShapeId::EMPTY, Atom(1_000_000), PropertyFlags::DEFAULT),
        first
    );
    let new_atom = Atom(raw + 1);
    assert_eq!(
        table.transition_bounded(ShapeId::EMPTY, new_atom, PropertyFlags::DEFAULT),
        ShapeId::DICT
    );
    assert_eq!(
        table.transition_computed(ShapeId::EMPTY, new_atom),
        ShapeId::DICT
    );
    let before = table.len();
    table.prepare_named(ShapeId::EMPTY, new_atom);
    assert_eq!(table.len(), before);
    assert_eq!(
        table.with_attributes(first, |_, _| PropertyFlags::ENUMERABLE),
        None
    );
    assert_eq!(table.with_attributes(first, |_, old| old), Some(first));
}

#[test]
fn full_shape_table_falls_back_to_dictionaries() {
    use crate::atom::Atom;
    use crate::heap::{FLAG_IS_PROTO, SlabClass};
    use crate::shape::{MAX_TOTAL_SHAPES, PropertyFlags};
    use crate::value::{ShapeId, Value};

    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let target = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    let target_id = target.as_object().expect("target id");
    let mut header = vm.heap.header(target_id);
    header.flags |= FLAG_IS_PROTO;
    vm.heap.set_header(target_id, &header);
    let attr = vm.alloc_plain_object(SlabClass::for_prop_count(1), ShapeId::EMPTY);
    let attr_id = attr.as_object().expect("attr id");
    let prop_atom = vm.intern("capAttribute");
    crate::vm::property::add_property(
        vm,
        attr_id,
        prop_atom,
        PropertyFlags::DEFAULT,
        Value::from_i32(1),
    )
    .expect("initial property");
    let target_atom = vm.intern("capTarget");
    vm.declare_global(target_atom, target, true);
    let attr_atom = vm.intern("capAttr");
    vm.declare_global(attr_atom, attr, true);
    let mut raw = 1_000_000u32;
    while vm.heap.shapes.len() < MAX_TOTAL_SHAPES {
        vm.heap
            .shapes
            .transition(ShapeId::EMPTY, Atom(raw), PropertyFlags::DEFAULT);
        raw += 1;
    }
    let header = vm.heap.header(target_id);
    crate::vm::property::add_computed(vm, target_id, header, Atom(2_000_000), Value::from_i32(7))
        .expect("computed write");
    assert_eq!(vm.heap.header(target_id).shape, ShapeId::DICT);
    let key = Value::from_string(vm.heap.strings.intern_str("capAttribute"));
    let desc = crate::host::PropDesc::data(Value::from_i32(2), false, true, true);
    let mut host = crate::DefaultHost;
    assert!(
        crate::vm::define_own_property(vm, &mut host, attr, key, &desc).expect("define property")
    );
    assert_eq!(vm.heap.header(attr_id).shape, ShapeId::DICT);
}
