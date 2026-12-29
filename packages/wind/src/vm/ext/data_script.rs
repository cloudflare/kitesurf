        && !vm.global_binding(atom).is_some_and(|b| b.defined)
            vm.declare_global(atom, value, true);
