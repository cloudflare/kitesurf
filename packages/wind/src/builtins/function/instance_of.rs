use crate::builtins::to_bool;
                "Right-hand side of 'instanceof' is not callable",
        if !function || crate::builtins::object::own_entry(vm, id, handler).is_some() {
    mut constructor: Value,
    loop {
        if !is_callable(vm, constructor) {
            return Ok(Value::FALSE);
        }
        let Some(target) = bound_target(vm, constructor) else {
            break;
        };
        constructor = target;
        if !inherits_default_has_instance(vm, constructor) {
            return instance_of_operator(vm, host, value, constructor);
        }
            &format!(
                "Function has non-object prototype '{}' in instanceof check",
                crate::builtins::describe::value_text(vm, proto_value)
            ),
    with_roots(vm, |vm| {
        vm.root_temp(proto_value);
        loop {
            let header = vm.heap.header(current);
            let next = if header.kind == ObjectKind::Proxy {
                crate::builtins::proxy::proxy_get_prototype_of(vm, host, current)?
            } else if header.kind == ObjectKind::Host {
                host.host_get_proto(vm, header.host_handle())?
            } else {
                header.proto
            };
            let Some(next) = next else {
                return Ok(Value::FALSE);
            };
            if next == proto_id {
                return Ok(Value::TRUE);
            }
            current = next;
    })
