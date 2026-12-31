// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The part of `Array.prototype.join` that appends runs of primitive dense elements without
//! the property protocol or temporary heap strings.

use crate::builtins::number_ops::{INT_DIGITS, int_digits};
use crate::heap::{DenseView, ElementsKind, Heap, ObjectKind, SparseElements};
use crate::string::{StringArena, Text, TextBuilder};
use crate::value::{ElementsId, ObjectId, ShapeId, StringId, Value};
use crate::vm::{ELEMENT_ACCESS_WORK, Vm};

/// Work a dense run does before returning to be charged, so a join overruns its fuel by at
/// most this much plus one element instead of the one element its per-element charge allowed.
const RUN_WORK: u64 = 4096;

pub(super) const COMMA: Text<'static> = Text::Latin1(b",");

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

/// Appends array `id`'s stored primitives from `start`, where no user code can run, and returns
/// the next index and the work done; a hole or an object stops it for the `[[Get]]` path.
pub(super) fn push_dense_run(
    heap: &Heap,
    id: ObjectId,
    start: u64,
    len: u64,
    sep: Text<'_>,
    out: &mut TextBuilder,
) -> (u64, u64) {
    let Some(kind) = heap.elements_of(id).and_then(|e| heap.elements.get(e)) else {
        return (start, 0);
    };
    let end = len.min(u64::from(kind.len()));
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
    }
}

/// Longer arrays take so long to join that the call makes no difference, and starting over at an
/// object near their end would cost more than the shortcut saves.
const SHORT_ARRAY: u32 = 64;

/// Joins a short array of strings and numbers, which needs no roots because it creates nothing
/// but the result. `Value::EMPTY` leaves the rest to the complete function.
#[inline(never)]
pub(crate) fn join_plain(vm: &mut Vm, array: Value, separator: Value) -> Value {
    let Some(id) = array.as_object() else {
        return Value::EMPTY;
    };
    let Some((word0, word1, word3)) = vm.heap.array_header_words(id) else {
        return Value::EMPTY;
    };
    if ((word3 >> 16) & 0xFF) != ObjectKind::Array as u64 || word0 as u32 != ShapeId::DENSE_ARRAY.0
    {
        return Value::EMPTY;
    }
    if ((word3 >> 16) & 0xFF) == ObjectKind::Array as u64
        && word3 & u64::from(crate::heap::FLAG_INLINE_ELEMENTS) != 0
    {
        let len = (word3 >> 32) as u32;
        if len > SHORT_ARRAY {
            return Value::EMPTY;
        }
        let separator = if separator.is_undefined() {
            COMMA
        } else {
            let Some(text) = separator.as_string().and_then(|s| vm.heap.strings.text(s)) else {
                return Value::EMPTY;
            };
            text
        };
        let sep = Separator::new(separator);
        let mut buf = [Value::EMPTY; 4];
        let values = vm.heap.copy_inline_elements(id, len, &mut buf);
        let mut out = TextBuilder::from_pooled(vm.scratch.take_bytes());
        let (end, work) =
            push_values_run(&vm.heap.strings, values, 0, u64::from(len), sep, &mut out);
        if end != u64::from(len) {
            vm.scratch.put_bytes(out.into_pooled_bytes());
            return Value::EMPTY;
        }
        if vm.fuel != u64::MAX && vm.charge_work(work).is_err() {
            vm.scratch.put_bytes(out.into_pooled_bytes());
            return Value::EMPTY;
        }
        let Some((id, buf)) = out.finish_pooled_if_ok(&mut vm.heap.strings) else {
            return Value::EMPTY;
        };
        vm.scratch.put_bytes(buf);
        return Value::from_string(id);
    }
    let Some(elements) = ElementsId::from_raw(word1 as u32) else {
        return if separator.is_undefined() || separator.is_string() {
            Value::from_string(StringId::EMPTY)
        } else {
            Value::EMPTY
        };
    };
    let Some(kind) = vm.heap.elements.get(elements) else {
        return Value::EMPTY;
    };
    let len = kind.len();
    if len > SHORT_ARRAY {
        return Value::EMPTY;
    }
    if let Some((result, written)) = vm.heap.strings.join_short_ascii(kind, separator) {
        if vm.fuel != u64::MAX {
            let work = u64::from(len) * ELEMENT_ACCESS_WORK + written as u64;
            if vm.charge_work(work).is_err() {
                return Value::EMPTY;
            }
        }
        return Value::from_string(result);
    }
    join_plain_builder(vm, id, len, separator)
}

#[inline(never)]
fn join_plain_builder(vm: &mut Vm, id: ObjectId, len: u32, separator: Value) -> Value {
    let separator = if separator.is_undefined() {
        COMMA
    } else {
        let Some(text) = separator.as_string().and_then(|s| vm.heap.strings.text(s)) else {
            return Value::EMPTY;
        };
        text
    };
    let len = u64::from(len);
    let mut out = TextBuilder::from_pooled(vm.scratch.take_bytes());
    let (end, work) = push_dense_run(&vm.heap, id, 0, len, separator, &mut out);
    if end != len {
        return Value::EMPTY;
    }
    if vm.fuel != u64::MAX && vm.charge_work(work).is_err() {
        return Value::EMPTY;
    }
    let Some((id, buf)) = out.finish_pooled_if_ok(&mut vm.heap.strings) else {
        return Value::EMPTY;
    };
    vm.scratch.put_bytes(buf);
    Value::from_string(id)
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::borrow::ToOwned;
    use alloc::string::String;

    use crate::counters::{Event, total};
    use crate::{Engine, eval_fresh};

    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn fuel_after(engine: &mut Engine, fuel: u64, source: &str) -> (String, u64) {
        engine.realm_mut().vm.reset_fuel(fuel);
        let text = match engine.eval_script(source) {
            Ok(text) => text,
            Err(error) => format!("{:?}", error.kind),
        };
        (text, engine.realm().vm.fuel)
    }

    #[test]
    fn primitives_format_like_to_string() {
        let ints = "[1,-2,2147483647,-2147483648,0].join()";
        assert_eq!(eval(ints), "1,-2,2147483647,-2147483648,0");
        let doubles = "[0.5,-0,1e21,NaN,-Infinity,1.5e-7,123456789.125].join(';')";
        assert_eq!(
            eval(doubles),
            "0.5;0;1e+21;NaN;-Infinity;1.5e-7;123456789.125"
        );
        assert_eq!(eval("[1.5,2,3].join('/')"), "1.5/2/3");
        let mixed = "[true,false,null,undefined,'s',10n].join('')";
        assert_eq!(eval(mixed), "truefalses10");
        let edges = "[].join()+'|'+[7].join('xyz')+'|'+[,].join()+'|'+[1,2].join(undefined)";
        assert_eq!(eval(edges), "|7||1,2");
        assert_eq!(eval("[1,2,3].join(12)"), "1122123");
        let nested = "[[1,[2,3]],4].join(';')+'|'+String([1,[2]])";
        assert_eq!(eval(nested), "1,2,3;4|1,2");
    }

    #[test]
    fn strings_ropes_and_slices_keep_their_units() {
        let ropes = "(function(){var a=[]; for(var i=0;i<3;i++) a.push('<'+i+'>'+'é'); \
                     return a.join('|')})()";
        assert_eq!(eval(ropes), "<0>é|<1>é|<2>é");
        let slices = "['abcdefgh'.slice(2,5),'xyz'.substring(1),'é€'.slice(1)].join('+')";
        assert_eq!(eval(slices), "cde+yz+€");
        assert_eq!(eval("['α','b','€'].join('–')"), "α–b–€");
        let widened = "(function(){var s=['é','x','€','ÿ'].join(''); return s+s.length})()";
        assert_eq!(eval(widened), "éx€ÿ4");
        let deep = "(function(){var s=''; for(var i=0;i<200;i++) s+='ab'; \
                    return [s,s].join('-')})()";
        assert_eq!(eval(deep), format!("{0}-{0}", "ab".repeat(200)));
    }

    #[test]
    fn nested_and_cyclic_arrays_match_v8() {
        for depth in [50, 200] {
            let source = format!(
                "let a = 1; for (let i = 0; i < {depth}; i++) a = [a]; \
                 [a.join(), a.toString(), String(a), `${{a}}`, '' + a, a + ''].join('|')"
            );
            assert_eq!(eval(&source), "1|1|1|1|1|1", "depth {depth}");
        }
        let cyclic = "let a = []; a.push(a); \
                      [a.join(), a.toString(), String(a), `${a}`, '' + a].join('|')";
        assert_eq!(eval(cyclic), "||||");
        let mutual = "let a = [1], b = [2, a]; a.push(b); a.join()";
        assert_eq!(eval(mutual), "1,2,");
    }

    #[test]
    fn lone_surrogates_survive_join() {
        let source = r#"(function(){
            var a = ['\uD83D', '\uDE00'].join(''), b = ['a', '\uD800'].join();
            var c = [1, 2].join('\uDC00'), d = [['\uD800']].join();
            var e = ['\uD800'].toLocaleString();
            return [a === '\uD83D\uDE00', b.charCodeAt(2), c.charCodeAt(1), d.charCodeAt(0),
                e.charCodeAt(0)].join();
        })()"#;
        assert_eq!(eval(source), "true,55296,56320,55296,55296");
    }

    #[test]
    fn holes_and_accessors_use_property_semantics() {
        let proto = "(function(){var a=[1,,3]; Array.prototype[1]='p'; return a.join()})()";
        assert_eq!(eval(proto), "1,p,3");
        let getter = "(function(){Object.defineProperty(Object.prototype,'1',\
                      {get:function(){return 'g'},configurable:true}); return [1,,3].join()})()";
        assert_eq!(eval(getter), "1,g,3");
        let own = "(function(){var a=[1,2,3]; Object.defineProperty(a,1,\
                   {get:function(){return 'G'}}); return a.join()})()";
        assert_eq!(eval(own), "1,G,3");
        let longer = "(function(){var a=[1,2,3]; a.length=5; return a.join('-')})()";
        assert_eq!(eval(longer), "1-2-3--");
        let like = "Array.prototype.join.call({length:3,0:'a',2:'c'},'+')";
        assert_eq!(eval(like), "a++c");
        let sparse = "(function(){var a=new Array(4); a[2]=7; return a.join('.')})()";
        assert_eq!(eval(sparse), "..7.");
        assert_eq!(eval("[undefined,null,,'x'].join('-')"), "---x");
    }

    #[test]
    fn reentrant_conversions_see_live_state() {
        let shrink = "(function(){var a=[1,{toString:function(){a.length=1; a.push('x'); \
                      return 'o'}},3,4]; return a.join()})()";
        assert_eq!(eval(shrink), "1,o,,");
        let retype = "(function(){var a=[{toString:function(){a[1]=2.5; a[2]='s'; \
                      return 'o'}},1,2]; return a.join()})()";
        assert_eq!(eval(retype), "o,2.5,s");
        let inherit = "(function(){var a=[{toString:function(){Array.prototype[2]='q'; \
                       return 'o'}},1,,4]; return a.join()})()";
        assert_eq!(eval(inherit), "o,1,q,4");
        let cycle = "(function(){var a=[1]; a.push(a,[a,2]); return a.join('-')})()";
        assert_eq!(eval(cycle), "1--,2");
        let fallback = "[{toString:function(){return {}},valueOf:function(){return 9}}].join()";
        assert_eq!(eval(fallback), "9");
        let locale = "[1,,'a',{toLocaleString:function(){return 'L'}}].toLocaleString()";
        assert_eq!(eval(locale), "1,,a,L");
    }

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
    fn conversion_errors_propagate() {
        for value in ["Symbol()", "Object.create(null)"] {
            let source = format!(
                "var r; try {{ [1, {value}].join() }} catch (e) {{ r = e instanceof TypeError }} r"
            );
            assert_eq!(eval(&source), "true", "{source}");
        }
        let thrown = "(function(){try{[1,{toString:function(){throw 7}}].join()}\
                      catch(e){return 'caught '+e}})()";
        assert_eq!(eval(thrown), "caught 7");
        let order = "(function(){var log=[]; var o={get length(){log.push('len'); return 1}}; \
                     try{Array.prototype.join.call(o,{toString:function(){log.push('sep'); \
                     throw 1}})}catch(e){log.push('threw')} return log.join()})()";
        assert_eq!(eval(order), "len,sep,threw");
        let hole = "(function(){var a=[1,,3]; Object.defineProperty(Array.prototype,1,\
                    {get:function(){throw 'g'},configurable:true}); \
                    try{a.join()}catch(e){return e}})()";
        assert_eq!(eval(hole), "g");
    }

    #[test]
    fn collections_during_conversion_keep_separator_and_receiver() {
        let grow = "var o={toString:function(){var t=[]; for(var i=0;i<8;i++) t.push({i:i}); \
                    return 'a'}}; var sep={toString:function(){return 'x'+'y'}};";
        assert_eq!(eval(&format!("{grow} [o,'b',o].join(12)")), "a12b12a");
        assert_eq!(eval(&format!("{grow} [o,'b'].join(sep)")), "axyb");
        let receiver = "Object.defineProperty(Boolean.prototype,'length',{value:2}); \
                        Boolean.prototype[0]=o; Boolean.prototype[1]='y'; \
                        Array.prototype.join.call(true,'-')";
        assert_eq!(eval(&format!("{grow} {receiver}")), "a-y");
    }

    #[test]
    fn short_ascii_join_matches_every_edge_case() {
        assert_eq!(eval("['a','b','c','d'].join(',')"), "a,b,c,d");
        assert_eq!(eval("['a','b','c','d'].join()"), "a,b,c,d");
        assert_eq!(eval("['a','b','c','d'].join('')"), "abcd");
        assert_eq!(eval("[].join(',') + '|' + [].join()"), "|");
        assert_eq!(eval("['only'].join(',')"), "only");
        assert_eq!(
            eval("['longer than fourteen chars'].join(',')"),
            "longer than fourteen chars"
        );
        assert_eq!(eval("[null].join(',') + '|' + [undefined].join(',')"), "|");
        assert_eq!(eval("[null, undefined].join(',')"), ",");
        assert_eq!(eval("['a', null, undefined, 'b'].join('-')"), "a---b");
        assert_eq!(eval("[1, -2, 0, true, false].join('')"), "1-20truefalse");
        assert_eq!(eval("[-2147483648].join(',')"), "-2147483648");
        assert_eq!(eval("[1, 2, 3, 4].join(',')"), "1,2,3,4");
        assert_eq!(
            eval("[1, 2, 3, 4, 5, 6, 7, 8].join(',')"),
            "1,2,3,4,5,6,7,8"
        );
        assert_eq!(eval("['a', 'b'].join('–')"), "a–b");
        assert_eq!(eval("['a', 'é'].join(',')"), "a,é");
        assert_eq!(
            eval(
                "(function(){ Object.defineProperty(Array.prototype, 0, \
                 { value: 'p', configurable: true }); var r = [,].join(','); \
                 delete Array.prototype[0]; return r })()"
            ),
            "p"
        );
        assert_eq!(
            eval(
                "(function(){ try { [].join({ toString: function(){ throw 'sep-err' } }); \
                 return 'no' } catch (e) { return e } })()"
            ),
            "sep-err"
        );
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script("var a = ['a', 'b', 'c', 'd'];")
            .expect("setup");
        let direct = fuel_after(&mut engine, 100, "a.join(',')");
        let called = fuel_after(
            &mut engine,
            100,
            "Reflect.apply(Array.prototype.join, a, [','])",
        );
        assert_eq!(direct, ("a,b,c,d".to_owned(), 99));
        assert_eq!(direct, called);
        assert_eq!(
            fuel_after(&mut engine, 1, "a.join(',')"),
            ("InternalError".to_owned(), 0)
        );
    }

    #[test]
    fn fuel_charges_each_access_and_output_unit() {
        let mut engine = Engine::new().expect("engine");
        let setup = "var a='x'.repeat(640).split(''); var n=[]; \
                     for(var i=0;i<300;i++) n.push(i*7);";
        engine.eval_script(setup).expect("setup");
        let strings = fuel_after(&mut engine, 10_000, "a.join('ab').length");
        assert_eq!(strings, ("1918".to_owned(), 10_000 - 219));
        let numbers = fuel_after(&mut engine, 10_000, "n.join().length");
        assert_eq!(numbers, ("1339".to_owned(), 10_000 - 116));
        let exhausted = fuel_after(&mut engine, 100, "a.join('ab')");
        assert_eq!(exhausted, ("InternalError".to_owned(), 0));
    }

    #[test]
    fn inline_lists_and_byte_sep_join_match_v8() {
        let source = r#"(function() {
            const a = [
                [1, 2, 3].join(),
                [1, 2, 3].join("-"),
                [1, 2, 3].join(""),
                [1, 2, 3].join(", "),
                [1, 2, 3].join("–"),
                [1000000, 2000000, 3000000].join(","),
            ].join("|");
            let sepErr = "none";
            try { ["a"].join({ toString() { throw "sep"; } }); } catch (e) { sepErr = e; }
            const b = [
                ["x"].join(","),
                ["long string over 14"].join(","),
                ["é"].join(","),
                [""].join(","),
                [null].join(","),
                [undefined].join(","),
                [true].join(","),
                [false].join(","),
                [1.5].join(","),
                [{ toString() { return "o"; } }].join(","),
                sepErr,
            ].join("|");
            Array.prototype[1] = "P";
            const holeMid = ["a", , "b"].join(",");
            delete Array.prototype[1];
            const c = [
                ["a", "", "b"].join(","),
                ["", null, undefined, "x"].join(","),
                ["a", "bc", "def", "g"].join("-"),
                ["abcd", "efgh", "ijkl", "m"].join(","),
                holeMid,
            ].join("|");
            return a + " || " + b + " || " + c;
        })()"#;
        assert_eq!(
            eval(source),
            "1,2,3|1-2-3|123|1, 2, 3|1–2–3|1000000,2000000,3000000 || \
             x|long string over 14|é||||true|false|1.5|o|sep || \
             a,,b|,,,x|a-bc-def-g|abcd,efgh,ijkl,m|a,P,b"
        );
        if !cfg!(feature = "gc_zeal") {
            let mut engine = Engine::new().expect("engine");
            engine
                .eval_script("var s = ['a', 'b', 'c', 'd'], n = [1, 2, 3], u = ['only'];")
                .expect("setup");
            let before = total(Event::BuiltinCall);
            let out = engine
                .eval_script(
                    "(function() { let sum = 0; for (let i = 0; i < 10; i++) { \
                     sum += s.join(',').length + n.join('-').length + u.join(',').length; \
                     } return sum; })()",
                )
                .expect("loop");
            assert_eq!(out, "160");
            assert_eq!(total(Event::BuiltinCall) - before, 0);
        }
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
}
