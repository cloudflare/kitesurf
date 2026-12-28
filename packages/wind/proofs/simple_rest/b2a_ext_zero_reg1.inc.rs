// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

verify_ext_proof!(
    prove_ext_nop,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_nop,
    {
        prove_ext_zero_op(ExtOp::Nop);
    }
);

verify_ext_proof!(
    prove_ext_debugger,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_debugger,
    {
        prove_ext_zero_op(ExtOp::Debugger);
    }
);

verify_ext_proof!(
    prove_ext_init_fields,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_init_fields,
    {
        prove_ext_zero_op(ExtOp::InitFields);
    }
);

verify_ext_proof!(
    prove_ext_seal_tail,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_seal_tail,
    {
        prove_ext_zero_op(ExtOp::SealTail);
    }
);

verify_ext_proof!(
    prove_ext_scope_this,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_scope_this,
    {
        prove_ext_reg1(ExtOp::ScopeThis);
    }
);

verify_ext_proof!(
    prove_ext_check_tdz,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_check_tdz,
    {
        prove_ext_reg1(ExtOp::CheckTdz);
    }
);

verify_ext_proof!(
    prove_ext_check_object,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_check_object,
    {
        prove_ext_reg1(ExtOp::CheckObject);
    }
);
