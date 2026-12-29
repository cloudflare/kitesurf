fn new_target_cold(vm: &mut Vm, target: &Target, new_target: Value) -> Option<(u16, u16)> {
        let cold_idx = vm.alloc_cold_frame(cold)?.raw();
        Some((FRAME_HAS_COLD, cold_idx))
        Some((0, u16::MAX))
        let trivial = slot_class & CTOR_TRIVIAL_BIT != 0;
        let target = if trivial {
            None
        } else {
            match ctor_cache_target(vm, cache_slot) {
                Some(parts) => Some(parts),
                None => return PackedResume::NONE,
            }
        };
        let Some((chunk, entry, body, code, upvals, upvals_len)) = target else {
    let Ok(value) = crate::builtins::array_with_len_proto(vm, len, vm.intrinsics.array_proto)
    else {
        return PackedResume::NONE;
    };
/// Returning `NONE` leaves state untouched so `ext::cold_step` takes over.
    let Some((cold_flag, cold_idx)) = new_target_cold(vm, &target, new_target) else {
        return PackedResume::NONE;
    };
        };
        callee = parent;
    let Some((cold_flag, cold_idx)) = new_target_cold(vm, &target, start.new_target) else {
        return PushOutcome::Fallback;
    };
