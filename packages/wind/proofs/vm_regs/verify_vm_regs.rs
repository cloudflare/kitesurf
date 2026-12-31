// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![feature(optimize_attribute)]
#![allow(dead_code, unused_imports)]

extern crate alloc;

#[path = "../../src/error.rs"]
pub mod error;
#[path = "../../src/value.rs"]
pub mod value;

// Provide only the bytecode and platform layout items that vm/frame.rs references.
// All frame fields, flags, and register helpers compile straight from the real engine files.
pub mod compiler {
    pub mod bytecode {
        pub(crate) const WIDE_SLOT_BASE: u16 = 256;
    }
}

pub mod platform {
    #[repr(C)]
    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct PairPtr {
        lo: usize,
        hi: usize,
    }

    impl PairPtr {
        #[inline(always)]
        pub(crate) const fn new(lo: usize, hi: usize) -> Self {
            Self { lo, hi }
        }

        #[inline(always)]
        pub(crate) const fn lo(self) -> usize {
            self.lo
        }

        #[inline(always)]
        pub(crate) const fn hi(self) -> usize {
            self.hi
        }
    }
}

#[path = "../../src/vm/frame.rs"]
pub mod frame_real;

// Minimal VM shell hosting the real drop_unused_registers and visit_data_roots methods.
// Non-register root collections are empty zero-length stubs so CBMC checks frame slots only.
pub mod vm {
    use alloc::vec::Vec;

    pub use crate::frame_real as frame;
    use crate::value::{ObjectId, Value};
    use frame::{CallFrame, CallFrameCold};

    #[derive(Clone, Copy, Default)]
    pub(crate) struct ParkedSlot {
        frame: Option<CallFrame>,
    }

    impl ParkedSlot {
        pub(crate) fn with_frame(frame: CallFrame) -> Self {
            Self { frame: Some(frame) }
        }

        pub(crate) fn parked_frame(&self) -> Option<&CallFrame> {
            self.frame.as_ref()
        }

        pub(crate) fn clear(&mut self) {
            self.frame = None;
        }
    }

    pub(crate) struct GlobalBinding {
        pub(crate) value: Value,
    }

    #[derive(Default)]
    pub(crate) struct EmptyValueMap;

    impl EmptyValueMap {
        pub(crate) fn values(&self) -> core::slice::Iter<'_, Value> {
            [].iter()
        }
    }

    #[derive(Default)]
    pub(crate) struct EmptyValueIter;

    impl EmptyValueIter {
        pub(crate) fn iter(&self) -> core::iter::Empty<Value> {
            core::iter::empty()
        }
    }

    #[derive(Clone, Copy)]
    pub(crate) struct EmptyJob;

    impl EmptyJob {
        pub(crate) fn visit(&self, _visit: &mut impl FnMut(Value)) {}
    }

    pub(crate) struct OpenUpval {
        pub(crate) slot: u32,
    }

    #[derive(Default)]
    pub(crate) struct EmptyIntrinsics;

    impl EmptyIntrinsics {
        pub(crate) fn visit_roots(&self, _visit: &mut impl FnMut(ObjectId)) {}
    }

    pub struct Vm {
        pub(crate) regs: Vec<Value>,
        pub(crate) regs_limit: usize,
        pub(crate) frames: Vec<CallFrame>,
        pub(crate) parked_gen: ParkedSlot,
        pub(crate) spilled_parked: bool,
        pub(crate) handle_stack: [Value; 0],
        pub(crate) kept_targets: [Value; 0],
        pub(crate) cold_frames: [CallFrameCold; 0],
        pub(crate) pending_thrown_value: Option<Value>,
        pub(crate) pending_throw: Option<Value>,
        pub(crate) pending_rejection: Option<ObjectId>,
        pub(crate) global_object: Option<ObjectId>,
        pub(crate) symbol_registry: Option<ObjectId>,
        pub(crate) globals: [GlobalBinding; 0],
        pub(crate) hidden_globals: EmptyValueMap,
        pub(crate) type_names: [Option<Value>; 0],
        pub(crate) to_string_tags: [Option<Value>; 0],
        pub(crate) native_objects: [Value; 0],
        pub(crate) host_roots: EmptyValueIter,
        pub(crate) module_roots: EmptyValueIter,
        pub(crate) microtasks: [EmptyJob; 0],
        pub(crate) host_microtasks: [EmptyJob; 0],
        pub(crate) active_job: Option<EmptyJob>,
        pub(crate) open_upvals: [OpenUpval; 0],
        pub(crate) intrinsics: EmptyIntrinsics,
    }

    impl Vm {
        pub(crate) fn new(
            regs: Vec<Value>,
            frames: Vec<CallFrame>,
            parked_gen: ParkedSlot,
        ) -> Self {
            let regs_limit = regs.len();
            Self {
                regs,
                regs_limit,
                frames,
                parked_gen,
                spilled_parked: false,
                handle_stack: [],
                kept_targets: [],
                cold_frames: [],
                pending_thrown_value: None,
                pending_throw: None,
                pending_rejection: None,
                global_object: None,
                symbol_registry: None,
                globals: [],
                hidden_globals: EmptyValueMap,
                type_names: [],
                to_string_tags: [],
                native_objects: [],
                host_roots: EmptyValueIter,
                module_roots: EmptyValueIter,
                microtasks: [],
                host_microtasks: [],
                active_job: None,
                open_upvals: [],
                intrinsics: EmptyIntrinsics,
            }
        }

        // Proof harnesses assert the full root-set and gap-clearing contract directly.
        // Keeping this debug hook a no-op lets mutant targets fail on the contract assertions.
        pub(crate) fn assert_register_layout(&self) {}
    }

    pub mod iter {
        use super::Vm;

        pub(crate) fn spill_parked(vm: &mut Vm) {
            vm.parked_gen.clear();
            vm.spilled_parked = true;
        }
    }

    pub mod raw_check {
        use super::Vm;

        pub(crate) fn note_regs_change(_vm: &mut Vm) {}
    }

    pub mod call {
        pub mod start {
            use super::super::Vm;
            use super::super::frame::FRAME_IS_GENERATOR;
            use crate::value::Value;

            include!(env!("WIND_DROP_UNUSED_REGS"));
        }
    }

    pub mod collect {
        use super::Vm;
        use super::frame::{FRAME_IS_GENERATOR, PendingCompletion};
        use crate::value::Value;

        include!(env!("WIND_VISIT_DATA_ROOTS"));
    }

    pub(crate) fn visit_data_roots(vm: &Vm, visit: &mut impl FnMut(Value)) {
        vm.visit_data_roots(visit);
    }
}

mod proof {
    include!("harnesses.inc.rs");
}

#[allow(dead_code)]
fn main() {}
