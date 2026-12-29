use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::heap::{DenseView, ElementsKind, Heap, ObjectKind, SparseElements};
use crate::string::{StringArena, Text, TextBuilder};
/// A separator classified once so the dense loop skips empty text and single bytes.
#[derive(Clone, Copy)]
struct Separator<'a> {
    text: Text<'a>,
    byte: Option<u8>,
    empty: bool,
}

impl<'a> Separator<'a> {
    fn new(text: Text<'a>) -> Self {
        let byte = match text {
            Text::Latin1(&[byte]) => Some(byte),
            _ => None,
        };
        Self {
            text,
            byte,
            empty: text.len() == 0,
        }
    }

    #[inline(always)]
    fn push(self, out: &mut TextBuilder) {
        if let Some(byte) = self.byte {
            out.push_byte(byte);
        } else {
            out.push_text(self.text);
        }
    }
}
fn push_values_run(
    strings: &StringArena,
    items: &[Value],
    start: u64,
    end: u64,
    sep: Separator<'_>,
    out: &mut TextBuilder,
) -> (u64, u64) {
    let end = end.min(items.len() as u64);
    if start >= end {
        return (start, 0);
    }
    let mut index = start;
    let mut work = 0;
    let mut written = out.len();
    for &value in &items[start as usize..end as usize] {
        if work >= RUN_WORK {
            break;
        }
        if !sep.empty && index > 0 {
            sep.push(out);
        }
        if value.is_empty() {
            out.truncate(written);
            break;
        }
        if let Some(id) = value.as_string() {
            out.push_string(strings, id);
        } else if !value.is_nullish() && !out.push_primitive(strings, value) {
            out.truncate(written);
            break;
        }
        let now = out.len();
        work += ELEMENT_ACCESS_WORK + (now - written) as u64;
        written = now;
        index += 1;
    }
    (index, work)
}

fn push_i32_run(
    items: &[i32],
    start: u64,
    end: u64,
    sep: Separator<'_>,
    out: &mut TextBuilder,
) -> (u64, u64) {
    let end = end.min(items.len() as u64);
    if start >= end {
        return (start, 0);
    }
    let mut index = start;
    let mut work = 0;
    let mut written = out.len();
    let mut buffer = [0u8; INT_DIGITS];
    for &value in &items[start as usize..end as usize] {
        if work >= RUN_WORK {
            break;
        }
        if !sep.empty && index > 0 {
            sep.push(out);
        }
        out.push_ascii(int_digits(value, 10, &mut buffer));
        let now = out.len();
        work += ELEMENT_ACCESS_WORK + (now - written) as u64;
        written = now;
        index += 1;
    }
    (index, work)
}

fn push_f64_run(
    strings: &StringArena,
    items: &[f64],
    start: u64,
    end: u64,
    sep: Separator<'_>,
    out: &mut TextBuilder,
) -> (u64, u64) {
    let end = end.min(items.len() as u64);
    if start >= end {
        return (start, 0);
    }
    let mut index = start;
    let mut work = 0;
    let mut written = out.len();
    for &value in &items[start as usize..end as usize] {
        if work >= RUN_WORK {
            break;
        }
        if !sep.empty && index > 0 {
            sep.push(out);
        }
        out.push_primitive(strings, Value::from_f64(value));
        let now = out.len();
        work += ELEMENT_ACCESS_WORK + (now - written) as u64;
        written = now;
        index += 1;
    }
    (index, work)
}

fn push_sparse_run(
    strings: &StringArena,
    map: &SparseElements,
    start: u64,
    end: u64,
    sep: Separator<'_>,
    out: &mut TextBuilder,
) -> (u64, u64) {
    let end = end.min(u64::from(map.length()));
    if start >= end {
        return (start, 0);
    }
    let mut index = start;
    let mut work = 0;
    let mut written = out.len();
    while index < end && work < RUN_WORK {
        if !sep.empty && index > 0 {
            sep.push(out);
        }
        let Some(value) = map.get(&(index as u32)).copied() else {
            out.truncate(written);
            break;
        };
        if value.is_empty() {
            out.truncate(written);
            break;
        }
        if let Some(id) = value.as_string() {
            out.push_string(strings, id);
        } else if !value.is_nullish() && !out.push_primitive(strings, value) {
            out.truncate(written);
            break;
        }
        let now = out.len();
        work += ELEMENT_ACCESS_WORK + (now - written) as u64;
        written = now;
        index += 1;
    }
    (index, work)
}

    let Some(kind) = heap.elements_of(id).and_then(|e| heap.elements.get(e)) else {
    if start >= end {
        return (start, 0);
    }
    let sep = Separator::new(sep);
    let Some(dense) = kind.as_dense() else {
        let ElementsKind::Sparse(map) = kind else {
            return (start, 0);
        };
        return push_sparse_run(&heap.strings, map, start, end, sep, out);
    };
    match dense {
        DenseView::I32(items) => push_i32_run(items, start, end, sep, out),
        DenseView::F64(items) => push_f64_run(&heap.strings, items, start, end, sep, out),
        DenseView::Values(items) => push_values_run(&heap.strings, items, start, end, sep, out),
        DenseView::Empty => (start, 0),
    let mut out = TextBuilder::from_pooled(vm.scratch.take_bytes());
        return Value::EMPTY;
    };
    vm.scratch.put_bytes(buf);
    Value::from_string(id)
    #[test]
    fn reentrant_join_and_json_reuse_scratch_safely() {
        let source = r#"(function(){
            const inner = ['x'.repeat(70), 'y'.repeat(70)].join('-');
            const outer = [
                'L'.repeat(80),
                { toString: function(){ return ['m'.repeat(70), 'n'.repeat(70)].join(':'); } },
                'R'.repeat(80)
            ].join('|');
            const jinner = JSON.stringify({ pad: 'p'.repeat(120), list: [1,2,3] });
            const jouter = JSON.stringify({
                head: 'h'.repeat(90),
                mid: { toJSON: function(){
                    return JSON.parse(JSON.stringify({ pad: 'q'.repeat(120), nested: { k: 'v' } }));
                } },
                tail: 't'.repeat(90)
            });
            return [inner, outer, jinner, jouter].join('\n');
        })()"#;
        let inner = format!("{}-{}", "x".repeat(70), "y".repeat(70));
        let outer = format!(
            "{}|{}:{}|{}",
            "L".repeat(80),
            "m".repeat(70),
            "n".repeat(70),
            "R".repeat(80)
        );
        let jinner = format!(r#"{{"pad":"{}","list":[1,2,3]}}"#, "p".repeat(120));
        let jouter = format!(
            r#"{{"head":"{}","mid":{{"pad":"{}","nested":{{"k":"v"}}}},"tail":"{}"}}"#,
            "h".repeat(90),
            "q".repeat(120),
            "t".repeat(90)
        );
        let expected = [inner, outer, jinner, jouter].join("\n");
        assert_eq!(eval(source), expected);
    }

    #[test]
    fn join_holes_does_not_intern_index_atoms() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script("var a = []; a.length = 100000; Array.prototype[5] = 'p';")
            .expect("setup");
        let before = engine.realm().vm.atoms.len();
        let out = engine.eval_script("a.join(',')").expect("join");
        assert!(engine.realm().vm.atoms.len() - before < 100);
        assert_eq!(out.split(',').nth(5), Some("p"));
    }

    #[test]
    fn join_past_max_string_length_throws_range_error() {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.heap.strings.set_max_string_units(11);
        let err = engine
            .eval_script(r#"["aaaaaaaa", "bbbbbbbb"].join("")"#)
            .expect_err("join past the string limit must throw");
        assert_eq!(err.kind, crate::error::ErrorKind::RangeError);
        assert_eq!(err.message, "Invalid string length");
        let caught = engine
            .eval_script(
                r#"(function(){try { ["aaaaaaaa", "bbbbbbbb"].join(""); return "ok"; } catch (e) { return (e instanceof RangeError) + "|" + e.message; }})()"#,
            )
            .expect("catchable");
        assert_eq!(caught, "true|Invalid string length");
    }
