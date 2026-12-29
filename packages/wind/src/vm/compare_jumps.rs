    let _ = exception::fuel_exhausted(vm, pc);
    false
    }
}

    // The interpreter keeps the running code resident, so this read does not fail in practice.
    if let Some(frame) = vm.top_frame().copied()
    {
        return u32::MAX;
    }
        fuel: vm.fuel,
        remainder: vm.work_remainder,
    };
    vm.fuel = charge.fuel;
    vm.work_remainder = charge.remainder;
        CompareTest::StrictEq => match ops::strict_eq_checked(vm, left, right) {
            Ok(equal) => OpResult::Value(super::dispatch::bool_value(equal)),
            Err(error) => exception::raise_error(vm, pc, error),
        },
