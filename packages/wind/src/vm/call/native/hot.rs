        let _ = exact;
/// Calls an unmarked stateless built-in directly from the caller's window.
#[inline(never)]
fn run_general_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    site_bits: u64,
    win_sc: u64,
    let Some(id) = callee.as_object() else {
    };
    let Some(native) = super::Native::find(vm, id) else {
    };
    let argc = (site_bits >> 8) as u8;
    if native.forwards() || native.has_state || usize::from(argc) > super::FAST_ARGS {
    }
    let window = win_sc as u32 as usize;
    let Some(entry) = vm.natives.get(native.index as usize).copied() else {
    };
    let resume_pc = (site_bits >> 32) as u32;
    let instr_pc = resume_pc.wrapping_sub(u32::from((site_bits >> 16) as u8));
    let caller_base = window - usize::from(site_bits as u8);
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    super::super::set_reg(vm, window, callee);
    vm.safe_point(host);
    let (this, first, second) = super::read_operands(vm, window, argc);
    let extra = window + 4;
    let get = |at: usize| vm.regs.get(at).copied().unwrap_or_default();
    let few = [first, second, get(extra), get(extra + 1)];
    match entry.invoke(vm, host, this, &few[..usize::from(argc)]) {
        Err(error) => {
            let site = super::super::CallSite {
                caller_base,
                a: site_bits as u8,
                argc,
                instr_pc,
                resume_pc,
            };
        }
    }
}

