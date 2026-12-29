#[optimize(size)]
        let proto = {
            let header = vm.heap.header(id);
            if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
                crate::builtins::proxy::proxy_get_prototype_of(vm, host, id)?
            } else if header.kind == ObjectKind::Host {
                host.host_get_proto(vm, header.host_handle())?
            } else {
                header.proto
            }
        };
        let Some(proto) = proto else {
#[optimize(size)]
    let mut indices = SmallVec::<[u64; 8]>::new();
                Some(index) if shown => {
                    indices.push((u64::from(index) << 32) | u64::from(name.0));
                }
    crate::cold_sort::cold_sort_u64(&mut indices);
    names.insert_many(0, indices.into_iter().map(|packed| Atom(packed as u32)));
#[optimize(size)]
        crate::cold_sort::cold_sort_u32(&mut indices, &mut |left, right| left.cmp(&right));
        return Err(internal_error("invalid for-in state"));
    let (value, done) = match cursor.as_i32() {
        Some(pos) => {
            let target = vm.regs.get(slot).copied().unwrap_or(Value::UNDEFINED);
            let list = vm.regs.get(slot + 2).copied().unwrap_or(Value::UNDEFINED);
            let (value, done, next) = for_in_next_parts(vm, host, target, pos, list)?;
            if !done && let Some(reg) = vm.regs.get_mut(slot + 1) {
                *reg = Value::from_i32(next);
            }
            (value, done)
        None => (Value::UNDEFINED, true),
        clear_for_in_regs(vm, slot);
        None => vm.with_root(Value::from_string(text), |vm| {
            property_cold::has_property_full(vm, &mut *host, target, atom)
        })?,
