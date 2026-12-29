
#[test]
fn convert_to_dict_does_not_retain_overwritten_inline_properties() {
    let mut engine = Engine::new().expect("engine");
    engine
        .eval_script(
            r#"var holder = JSON.parse('{"a":1,"b":2,"keep":3}');
             holder.a = { tag: 1 };
             holder.b = { tag: 2 };
             holder.keep = { tag: 3 };
             var refA = new WeakRef(holder.a);
             var refB = new WeakRef(holder.b);
             var refKeep = new WeakRef(holder.keep);
             delete holder.b;
             holder.a = null;"#,
        )
        .expect("setup");
    let vm = &mut engine.realm_mut().vm;
    let holder_atom = vm.intern("holder");
    let holder_id = vm
        .global_binding(holder_atom)
        .expect("holder")
        .value
        .as_object()
        .expect("holder obj");
    assert!(vm.heap.inline_cap(holder_id) >= 3);
    assert_eq!(vm.heap.shape_of(holder_id), crate::value::ShapeId::DICT);
    vm.collect_garbage(&mut crate::DefaultHost);
    assert_eq!(
        engine
            .eval_script(
                "String(refA.deref()) + '|' + String(refB.deref()) + '|' + refKeep.deref().tag"
            )
            .expect("after gc"),
        "undefined|undefined|3"
    );
}

/// Boxed primitives and collection iterators have the shape of a dictionary, but keep what they
/// hold in an inline slot.
#[test]
fn values_in_inline_slots_of_dictionary_objects_survive() {
    let cases = [
        (
            "(() => new Map([['key' + 1, 'val' + 2]]).entries())()",
            "x.next().value.join()",
            "key1,val2",
        ),
        (
            "(() => new Set(['key' + 1]).values())()",
            "x.next().value",
            "key1",
        ),
        ("Object('boxed' + 1)", "x.valueOf()", "boxed1"),
        (
            "Object(98765432109876543210n * 3n)",
            "String(x.valueOf())",
            "296296296329629629630",
        ),
        (
            "Object(Symbol('desc' + 1))",
            "x.valueOf().description",
            "desc1",
        ),
    ];
    let reuse_freed_memory = "for (let i = 0, kept = []; i < 3000; i++) {
        kept.push(new Map([['k' + i, 'v' + i]]), Object('s' + i), 10n ** 20n + BigInt(i), Symbol('d' + i));
    }";
    for (create, read, expected) in cases {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script(&format!("var x = {create}; 0"))
            .expect("setup");
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        engine.eval_script(reuse_freed_memory).expect("allocations");
        assert_eq!(engine.eval_script(read).expect(read), expected, "{create}");
    }
}
