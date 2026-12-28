// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

verify_ext_proof!(
    prove_ext_global_delete,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_global_delete,
    {
        prove_ext_global_atom(ExtOp::GlobalDelete, true);
    }
);

verify_ext_proof!(
    prove_ext_type_of_global,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_type_of_global,
    {
        prove_ext_global_atom(ExtOp::TypeOfGlobal, true);
    }
);

verify_ext_proof!(
    prove_ext_set_global_ic,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_set_global_ic,
    {
        prove_ext_global_atom(ExtOp::SetGlobalIc, true);
    }
);

verify_ext_proof!(
    prove_ext_declare_global_var,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_declare_global_var,
    {
        prove_ext_global_atom(ExtOp::DeclareGlobalVar, false);
    }
);

verify_ext_proof!(
    prove_ext_declare_global_lex,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_declare_global_lex,
    {
        prove_ext_global_atom(ExtOp::DeclareGlobalLex, false);
    }
);
