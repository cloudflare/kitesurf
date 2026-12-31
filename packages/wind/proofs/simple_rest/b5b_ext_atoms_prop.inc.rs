// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

verify_ext_proof!(
    prove_ext_delete_prop,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_delete_prop,
    {
        prove_ext_prop_atom_shift8(ExtOp::DeleteProp);
    }
);

verify_ext_proof!(
    prove_ext_get_super_prop,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_get_super_prop,
    {
        prove_ext_prop_atom_shift8(ExtOp::GetSuperProp);
    }
);

verify_ext_proof!(
    prove_ext_define_data_prop,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_define_data_prop,
    {
        prove_ext_define_atom_shift16(ExtOp::DefineDataProp);
    }
);

verify_ext_proof!(
    prove_ext_define_getter,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_define_getter,
    {
        prove_ext_define_atom_shift16(ExtOp::DefineGetter);
    }
);

verify_ext_proof!(
    prove_ext_define_setter,
    unwind = 3,
    ext_stub = crate::compiler::verify::proof::stub_extop_ext_define_setter,
    {
        prove_ext_define_atom_shift16(ExtOp::DefineSetter);
    }
);
