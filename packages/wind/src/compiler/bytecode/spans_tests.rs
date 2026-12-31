// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The packed list must answer like the plain one that it was made of, and those who read it must
//! find the same as before.

use alloc::{format, vec};
use alloc::boxed::Box;
use alloc::vec::Vec;

use super::{INDEXED_RUNS, LARGE_SPAN_RUNS, MANY_WORDS, SpanTable, SpanWriter};
use crate::compiler::bytecode::ChunkId;
use crate::error::Span;
use crate::{DefaultHost, Engine};

/// Runs of all lengths that are stored differently, with near and far distances in both
/// directions, and spans that the compiler gives to code of its own.
fn samples() -> Vec<Vec<Span>> {
    let odd = [
        Span::default(),
        Span::new(0, u32::MAX),
        Span::new(u32::MAX, u32::MAX),
        Span::new(5_000_000, 5_000_090),
        Span::new(4_999_990, 5_000_000),
        Span::new(7, 3),
    ];
    let repeated = |counts: &[usize]| {
        let runs = counts.iter().zip(odd.iter().cycle());
        let runs = runs.flat_map(|(&count, &span)| core::iter::repeat_n(span, count));
        runs.collect::<Vec<Span>>()
    };
    let long = (0..5 * INDEXED_RUNS as u32).flat_map(|at| {
        let start = 1_000 + at * 7 % 300 + at;
        core::iter::repeat_n(Span::new(start, start + at % 200), at as usize % 5)
    });
    vec![
        Vec::new(),
        repeated(&[1]),
        repeated(&[1, 2, 3, 4, 5, 127, 128, 300, 1, 1]),
        repeated(&[3; 40]),
        repeated(&[1; INDEXED_RUNS]),
        repeated(&[1; INDEXED_RUNS + 1]),
        long.collect(),
    ]
}

#[test]
fn a_packed_list_answers_like_the_plain_one() {
    for spans in samples() {
        let table = SpanTable::pack(&spans);
        assert_eq!(table.unpack(), spans);
        assert_eq!(
            (table.len(), table.is_empty()),
            (spans.len(), spans.is_empty())
        );
        let mut reader = table.reader();
        for (word, &span) in spans.iter().enumerate() {
            assert_eq!(table.get(word), Some(span), "{word} of {}", spans.len());
            assert_eq!(reader.at(word), span, "{word} of {}", spans.len());
        }
        assert_eq!(table.get(spans.len()), None);
        assert_eq!(reader.at(spans.len()), Span::default());
        for (word, &span) in spans.iter().enumerate().rev().step_by(3) {
            assert_eq!(reader.at(word), span, "back to {word} of {}", spans.len());
        }
    }
}

#[test]
fn only_long_lists_have_an_index() {
    let lengths = samples()
        .iter()
        .map(|spans| SpanTable::pack_indexed(spans).1.len())
        .collect::<Vec<_>>();
    assert_eq!(lengths[..6], [0, 0, 0, 0, 0, 1]);
    assert!(lengths[6] >= 3);
}

#[test]
fn moved_lists_are_the_same_as_lists_of_moved_spans() {
    let spans: Vec<Span> = (0..600)
        .map(|at| Span::new(50 + at % 90, 60 + at))
        .collect();
    for delta in [0, 1, -50, 4_000_000_000] {
        let mut table = SpanTable::pack(&spans);
        assert!(table.shift(delta));
        let place = |position: u32| (i64::from(position) + delta) as u32;
        let moved = spans
            .iter()
            .map(|span| Span::new(place(span.start), place(span.end)));
        assert_eq!(
            table,
            SpanTable::pack(&moved.collect::<Vec<_>>()),
            "{delta}"
        );
    }
    for delta in [-51, i64::from(u32::MAX) - 100] {
        let mut table = SpanTable::pack(&spans);
        assert!(!table.shift(delta));
        assert_eq!(table, SpanTable::pack(&spans));
    }
}

#[test]
fn bytes_that_make_no_sense_end_the_list() {
    let good = SpanTable::pack(&[Span::new(1, 200); 5]);
    for len in 0..good.runs.len() {
        let table = SpanTable {
            runs: good.runs[..len].into(),
            ..good.clone()
        };
        assert_eq!(table.get(2), Some(Span::default()));
        assert!(table.unpack().is_empty());
    }
    let endless = SpanTable {
        runs: [0xFF; 40].into(),
        ..good
    };
    assert_eq!(endless.get(2), Some(Span::default()));
}

/// Written like the output of a bundler. A plain list takes eight bytes per word, and more while
/// it has room to grow.
#[test]
fn a_bundle_needs_less_than_three_bytes_per_word() {
    let module = "function(e,t,n){\"use strict\";var r=n(12),o=n(7);function i(e){return e&&e.__esModule?e:{default:e}}\
        t.render=function(e,t){if(!e)return null;var n=e.props.children;return n.map(function(e,i){\
        return o.createElement(r.Item,{key:i,name:e.name||t.fallback,onClick:function(){return t.select(e.id)}})})};\
        t.sum=function(e){for(var t=0,n=0;n<e.length;n++)t+=e[n].value*(e[n].count||1);return t>1e3?t-t%10:t}}";
    let mut engine = Engine::new().expect("engine");
    // A stub has no spans until its function is called.
    // One of the test builds compiles all functions late.
    engine.realm_mut().vm.lazy_enabled = false;
    let first = engine.realm().vm.chunks.len();
    let source = format!("var modules=[{}];", [module; 20].join(","));
    engine.eval_script(&source).expect("bundle");
    let chunks = &engine.realm().vm.chunks;
    let bodies =
        (first..chunks.len()).filter_map(|at| chunks.get(ChunkId::from_index(at))?.as_resident());
    let (words, bytes) = bodies.fold((0, 0), |(words, bytes), body| {
        assert_eq!(body.spans.len(), body.code.len());
        (words + body.code.len(), bytes + body.span_bytes())
    });
    assert!(
        words > 1000 && bytes < words * 3,
        "{bytes} bytes for {words} words"
    );
}

/// The failing instruction is far behind the first entry of the index.
#[test]
fn errors_name_the_place_that_failed() {
    let padding = "count = count + list[1] * 2; ".repeat(200);
    let body = format!("{padding} return broken.deep");
    for source in [
        format!("var broken, count = 0, list = [1, 2]; (() => {{ {body} }})()"),
        format!("var broken, count = 0, list = [1, 2]; function late() {{ {body} }} late()"),
        format!("var broken, count = 0, list = [1, 2]; {padding} broken.deep; {padding}"),
    ] {
        for lazy in [false, true] {
            let mut engine = Engine::new().expect("engine");
            if lazy {
                engine.realm_mut().vm.enable_lazy_compilation_forced();
            }
            let vm = &mut engine.realm_mut().vm;
            let error = vm
                .eval_source(&source, &mut DefaultHost)
                .expect_err("no object");
            let span = error.span.expect("a place");
            let text = &source[span.start as usize..span.end as usize];
            assert!(
                text.contains("deep") && text.len() < 20,
                "{text}, lazy: {lazy}"
            );
        }
    }
}

#[test]
fn classes_know_whether_their_constructor_is_implicit() {
    let padding = "count = count + list[1] * 2; ".repeat(200);
    for (class, is_implicit) in [
        ("class { }", true),
        ("class { constructor() {} }", false),
        ("class { a = 1; static b = 2; #c = 3; m() {} }", true),
        ("class { a = 1; constructor() {} }", false),
        ("class extends Array { }", true),
        ("class extends Array { a = 1 }", true),
        (
            "class extends Array { a = 1; constructor() { super() } }",
            false,
        ),
    ] {
        for source in [
            class.replacen("class", "(class", 1) + ")",
            format!("var count = 0, list = [1, 2]; (() => {{ {padding} return {class} }})()"),
        ] {
            let mut engine = Engine::new().expect("engine");
            let value = engine.eval_value(&source).expect(class);
            let id = value.as_object().expect("a class");
            let mark = engine.realm().vm.heap.header(id).aux_u32;
            assert_eq!(mark == 1, is_implicit, "{class}");
        }
    }
}

#[test]
fn generators_find_the_end_of_their_parameters() {
    let padding = "count = count + list[1] * 2; ".repeat(200);
    let source = format!(
        "var log = [], count = 0, list = [1, 2]; const note = (value) => (log.push(value), value);
         function* long(a = note(1), {{ b = note(2) }} = {{}}, ...rest) {{ {padding} note('body'); yield a + b + rest.length }}
         function* short(a = note(3)) {{ yield a }}
         const first = long(), second = short(); log.push('made');
         [first.next().value, second.next().value, log.join()].join('|')"
    );
    let expected = "3|3|1,2,3,made,body";
    assert_eq!(crate::eval_fresh(&source).expect("generators"), expected);
}

#[test]
fn pack_indexed_covers_empty_single_byte_multibyte_and_stack_spill() {
    let (empty, idx) = SpanTable::pack_indexed(&[]);
    assert!(empty.is_empty() && empty.runs.is_empty() && idx.is_empty());
    assert_eq!(empty.verify_indexed(&idx), Ok(()));

    let stack_spans: Vec<Span> = [
        (Span::new(10, 12), 1),
        (Span::new(50_000, 50_200), 2),
        (Span::new(20, 21), 3),
        (Span::new(10, 12), 5),
    ]
    .into_iter()
    .flat_map(|(span, count)| core::iter::repeat_n(span, count))
    .collect();
    let (table, index) = SpanTable::pack_indexed(&stack_spans);
    assert!(table.runs.len() < 256);
    assert_eq!(table.verify_indexed(&index), Ok(()));
    assert_eq!(table.unpack(), stack_spans);

    let spans: Vec<Span> = (0..300u32).map(|i| Span::new(i * 10, i * 10 + 4)).collect();
    let (table, index) = SpanTable::pack_indexed(&spans);
    assert!(table.runs.len() > 256);
    assert_eq!(index.len(), 1);
    assert_eq!(table.verify_indexed(&index), Ok(()));
    assert_eq!(table.unpack(), spans);
    assert_eq!(table.get_indexed(&index, 299), Some(spans[299]));
}

#[test]
fn large_span_table_roundtrips_with_in_place_runs_shrink() {
    let spans: Vec<Span> = (0..100_000u32)
        .map(|i| Span::new(i * 100, i * 100 + 3))
        .collect();
    let table = SpanTable::pack_with_hint(&spans, 1);
    let copied = SpanTable::pack_with_hint(&spans, 0);
    assert!(table.runs.len() >= LARGE_SPAN_RUNS);
    assert_eq!(table.verify(), Ok(()));
    assert_eq!(table, copied);
    assert_eq!(table.unpack(), spans);
}

#[test]
fn span_writer_matches_pack_indexed_across_runs_checkpoints_and_insert() {
    let mut empty = SpanWriter::new();
    assert_eq!(empty.finish(false), (SpanTable::default(), Box::default()));
    let mut empty = SpanWriter::new();
    assert_eq!(empty.finish(true), (SpanTable::default(), Box::default()));

    let mut runs = Vec::new();
    let mut expected = Vec::new();
    for i in 0..600u32 {
        let span = if i % 20 == 0 {
            Span::new(1000 - i, 1005 - i)
        } else {
            Span::new(2000 + i * 7, 2003 + i * 7)
        };
        let count = (i % 5 + 1) as usize;
        runs.push((span, count));
        expected.extend(core::iter::repeat_n(span, count));
    }
    let mut streamed = SpanWriter::new();
    let mut indexed = SpanWriter::try_with_capacity(4096).expect("capacity");
    for (i, &(span, count)) in runs.iter().enumerate() {
        match i % 3 {
            0 => {
                for _ in 0..count {
                    streamed.push(span);
                }
            }
            1 => streamed.push_n(span, count),
            _ => {
                let new_len = streamed.len() + count;
                streamed.resize(new_len, span);
            }
        }
        indexed.push_n(span, count);
    }
    let expected_table = SpanTable::pack_indexed(&expected);
    let (streamed_table, streamed_index) = streamed.finish(false);
    assert_eq!(streamed_table, expected_table.0);
    assert_eq!(streamed_index, expected_table.1);
    assert_eq!(streamed_table.verify_indexed(&streamed_index), Ok(()));
    let (indexed_table, indexed_index) = indexed.finish(true);
    assert_eq!(indexed_table, expected_table.0);
    assert_eq!(indexed_index, expected_table.1);
    assert_eq!(indexed_table.verify_indexed(&indexed_index), Ok(()));

    let mut w = SpanWriter::try_with_capacity(4096).expect("capacity");
    w.push(Span::new(10, 12));
    w.push(Span::new(10, 12));
    w.push(Span::new(20, 25));
    let ptr = w.runs_ptr();
    w.insert(0, Span::new(1, 2));
    w.insert(2, Span::new(15, 18));
    w.insert(5, Span::new(30, 31));
    assert_eq!(w.runs_ptr(), ptr);
    let inserted = [
        Span::new(1, 2),
        Span::new(10, 12),
        Span::new(15, 18),
        Span::new(10, 12),
        Span::new(20, 25),
        Span::new(30, 31),
    ];
    let expected_inserted = SpanTable::pack_indexed(&inserted);
    let (inserted_table, inserted_index) = w.finish(false);
    assert_eq!(inserted_table, expected_inserted.0);
    assert_eq!(inserted_index, expected_inserted.1);

    let mut w = SpanWriter::new();
    for &span in &expected {
        w.push(span);
    }
    let table = w.take_table();
    assert_eq!(w.len(), 0);
    assert_eq!(table.unpack(), expected);
}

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

#[test]
fn span_writer_fast_shift_and_second_shift_match_pack() {
    let mut writer = SpanWriter::new();
    for i in 0..300u32 {
        writer.push(Span::new(10 + i, 20 + i));
    }
    let (mut table, _) = writer.finish(false);
    assert_eq!(table.len(), 300);
    assert!(table.shift(0));
    assert!(table.shift(1_000));
    let shifted_by_1000: Vec<Span> = (0..300u32)
        .map(|i| Span::new(10 + i + 1_000, 20 + i + 1_000))
        .collect();
    assert_eq!(table, SpanTable::pack(&shifted_by_1000));
    assert!(!table.shift(i64::from(u32::MAX) - 1_200));
    assert_eq!(table, SpanTable::pack(&shifted_by_1000));

    let mut writer = SpanWriter::new();
    writer.push(Span::new(u32::MAX - 10, u32::MAX - 2));
    let (mut near_max, _) = writer.finish(false);
    assert!(!near_max.shift(20));
    assert!(near_max.shift(2));
    assert_eq!(
        near_max,
        SpanTable::pack(&[Span::new(u32::MAX - 8, u32::MAX)])
    );

    let mut empty = SpanTable::default();
    assert!(empty.shift(50));
    assert!(empty.is_empty());
}
