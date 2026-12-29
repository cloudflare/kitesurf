use super::{INDEXED_RUNS, LARGE_SPAN_RUNS, MANY_WORDS, SpanTable, SpanWriter};
fn push_varint(mut value: u64, out: &mut Vec<u8>) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

#[test]
fn span_reader_rejects_overflowing_run_lengths() {
    let mut runs = Vec::new();
    push_varint(MANY_WORDS, &mut runs);
    push_varint(1, &mut runs);
    push_varint(1u64 << 33, &mut runs);
    let table = SpanTable {
        words: 10,
        origin: 0,
        runs: runs.into_boxed_slice(),
    };
    let mut reader = table.reader();
    assert!(reader.step().is_none());
    assert!(table.reader().step_limited(10).is_none());

    let mut huge = Vec::new();
    push_varint(MANY_WORDS, &mut huge);
    push_varint(u64::MAX, &mut huge);
    push_varint(0, &mut huge);
    push_varint(MANY_WORDS, &mut huge);
    push_varint(u64::MAX, &mut huge);
    push_varint(0, &mut huge);
    let table = SpanTable {
        words: 10,
        origin: 0,
        runs: huge.into_boxed_slice(),
    };
    let mut reader = table.reader();
    let _ = reader.step();
    assert!(reader.step().is_none());
    assert!(table.reader().at(5).start == table.origin);
}

