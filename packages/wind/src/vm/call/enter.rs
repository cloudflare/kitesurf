        ApplyArgs::More(elements, count) => {
            super::copy_elements_to_regs(vm, elements, first, count);
