use crate::bigint::BigInt;
            var o = {{ valueOf: hit }}; var k = {{ toString: hit }}; \
        ("Object.create(P)", "'toString'", "k in x", "true"),

struct RootedInstanceHost {
    proto: Value,
}

impl HostHooks<Vm> for RootedInstanceHost {
    fn host_instanceof(
        &mut self,
        vm: &mut Vm,
        _lhs: Value,
        _h: HostHandle,
    ) -> Option<Result<bool, JsError>> {
        let _ = vm.collect_garbage(&mut crate::DefaultHost);
        None
    }

    fn host_get_prop(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
        _recv: Value,
        _key: Atom,
    ) -> Result<Value, JsError> {
        let _ = vm.collect_garbage(&mut crate::DefaultHost);
        Ok(self.proto)
    }

    fn host_get_proto(
        &mut self,
        vm: &mut Vm,
        _h: HostHandle,
    ) -> Result<Option<crate::value::ObjectId>, JsError> {
        let _ = vm.collect_garbage(&mut crate::DefaultHost);
        Ok(self.proto.as_object())
    }
}

#[test]
fn instance_of_roots_operands_across_host_hooks() {
    let mut vm = Vm::new();
    let proto = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    vm.root_temp(proto);
    let host_obj = vm.alloc_host_object(HostHandle::new(10), false);
    vm.root_temp(host_obj);
    let ctor = vm.alloc_host_object(HostHandle::new(9), true);
    vm.root_temp(ctor);
    let left = vm.alloc_plain_object(SlabClass::Class0, ShapeId::EMPTY);
    let left_id = left.as_object().expect("left");
    let mut header = vm.heap.header(left_id);
    header.proto = host_obj.as_object();
    vm.heap.set_header(left_id, &header);
    let mut host = RootedInstanceHost { proto };
    let result = ops::instance_of(&mut vm, &mut host, left, ctor);
    assert_eq!(result.ok(), Some(true));
    assert_eq!(vm.heap.kind_of(left_id), crate::heap::ObjectKind::Ordinary);
}
