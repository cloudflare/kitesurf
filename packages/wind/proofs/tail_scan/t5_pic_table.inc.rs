// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[kani::proof]
#[kani::unwind(10)]
fn prove_verify_pic_table_full() {
    let table = PicTable {
        shape_aux: kani::any(),
        slot_or_target: kani::any(),
    };
    kani::assume(super::verify_pic_table(&table).is_ok());
    assert_valid_pic_table(&table);
    let entry0 = table.entry(0);
    let aux0 = entry0.aux();
    let kind0 = (aux0 & 0xFF) as u8;
    let meta0 = aux0 >> 8;
    let slot0 = entry0.slot_or_target;
    kani::cover!(table.len() == 0, "empty pic table is accepted");
    kani::cover!(table.len() == 8, "full eight-entry pic table is accepted");
    kani::cover!(table.len() == 3, "three-entry pic table is accepted");
    kani::cover!(
        kind0 == 1 && meta0 == 1 && slot0 == 0x7FFF,
        "OwnInline accepts max metadata and max inline slot"
    );
    kani::cover!(
        kind0 == 2 && meta0 <= 1 && (slot0 & (1 << 31)) != 0,
        "OwnOverflow accepts the high overflow bit"
    );
    kani::cover!(
        kind0 == 13 && meta0 == 2 && slot0 == 0,
        "TypedLength accepts max metadata with zero slot"
    );
    kani::cover!(
        kind0 == 18 && meta0 == 1 && slot0 == 0xFFFF,
        "OwnAccessor accepts max metadata and slot"
    );
    kani::cover!(
        kind0 == 19 && meta0 == 0 && slot0 == (METHOD_LEN - 1) as u32,
        "ProtoMethod accepts zero metadata and max method slot"
    );
}

#[kani::proof]
#[kani::unwind(10)]
#[kani::stub(
    String::with_capacity,
    crate::compiler::verify::proof::stub_string_with_capacity
)]
#[kani::stub(String::push_str, crate::compiler::verify::proof::stub_string_push_str)]
#[kani::stub(String::push, crate::compiler::verify::proof::stub_string_push)]
#[kani::stub(
    super::reg_oob_error,
    crate::compiler::verify::proof::stub_reg_oob_error
)]
#[kani::stub(
    super::window_oob_error,
    crate::compiler::verify::proof::stub_window_oob_error
)]
#[kani::stub(
    super::index_oob_error,
    crate::compiler::verify::proof::stub_index_oob_error
)]
#[kani::stub(super::invalid, crate::compiler::verify::proof::stub_invalid)]
#[kani::stub(super::jump_error, crate::compiler::verify::proof::stub_jump_error)]
#[kani::stub(
    super::handler_error,
    crate::compiler::verify::proof::stub_handler_error
)]
#[kani::stub(crate::error::push_u64, crate::compiler::verify::proof::no_digits)]
fn prove_verify_tail_pic_bounds() {
    let slot_or_pic: u32 = kani::any();
    let aux: u32 = kani::any();
    let shape_aux0: u64 = kani::any();
    let shape_aux1: u64 = kani::any();
    let slot_or_target0: u32 = kani::any();
    let slot_or_target1: u32 = kani::any();
    let mut table = PicTable::default();
    table.shape_aux[0] = shape_aux0;
    table.shape_aux[1] = shape_aux1;
    table.slot_or_target[0] = slot_or_target0;
    table.slot_or_target[1] = slot_or_target1;
    let body = ChunkBody {
        max_regs: 1,
        code: Box::new([with_op!(ret_undef(), Opcode::Return)]),
        ics: Box::new([InlineCache::with_fields(
            Atom(1),
            ShapeId::EMPTY,
            slot_or_pic,
            aux,
        )]),
        pics: Box::new([table]),
        ..ChunkBody::default()
    };
    let tail_res = super::verify_tail(&body, &[], |pc| pc == 0 || pc == 1);
    let pic_res = super::verify_pic_table(&body.pics[0]);
    if tail_res.is_ok() {
        assert!(pic_res.is_ok(), "accepted tail must have valid pic tables");
        assert_valid_pic_table(&body.pics[0]);
        assert!(
            body.ics[0].kind() != IcKind::Polymorphic
                || (body.ics[0].slot_or_pic() as usize) < body.pics.len(),
            "polymorphic inline cache pic index out of bounds"
        );
    }
    if pic_res.is_err() {
        assert!(
            tail_res.is_err(),
            "invalid pic table must reject the chunk tail"
        );
    }
    kani::cover!(
        tail_res.is_ok() && body.ics[0].kind() == IcKind::Polymorphic,
        "verify_tail accepts a polymorphic inline cache with a valid pic index"
    );
    kani::cover!(
        tail_res.is_err() && pic_res.is_err(),
        "verify_tail rejects an invalid pic table"
    );
    core::mem::forget(body);
}
