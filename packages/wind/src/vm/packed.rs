use super::{CallOutcome, OpResult, Vm, arguments, dispatch_cold, ext, ic, ops};
        #[cold]
    read_global(word: u32, pc: u32) in ext;
    write_global(reg: u8, name: u16, pc: u32) in ext;
