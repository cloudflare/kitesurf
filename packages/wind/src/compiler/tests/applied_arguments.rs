// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A function that only passes its arguments on, with `x.apply(y, arguments)`, needs no object
//! for them. Every other use, and every other `apply`, must still see a real one.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::compile_source;
use crate::compiler::bytecode::{ExtOp, Opcode, decode_a, decode_op};
use crate::counters::{Event, total};
use crate::value::ChunkId;

/// Returns the result and how many `arguments` objects the script made. The engine is started
/// first, because the built-in scripts make some too.
fn run(source: &str) -> (String, u32) {
    let mut engine = crate::Engine::new().expect("engine");
    let before = total(Event::ArgumentsObject);
    let result = engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    (result, total(Event::ArgumentsObject) - before)
}

fn check(setup: &str, cases: &[(&str, &str, u32)]) {
    for &(source, expected, objects) in cases {
        let (result, made) = run(&format!("{setup}{source}"));
        assert_eq!(result, expected, "{source}");
        assert_eq!(made, objects, "objects of {source}");
    }
}

const TAKE: &str = "
    function take(...list) { return list.join() }
    const strict = function (a, b) { 'use strict'; return [String(this), a, b].join() };
";

/// Counts the functions that keep their arguments, the calls that use them, and the functions
/// that make an object at once.
fn instructions(source: &str) -> [usize; 3] {
    let (chunks, _, _) = compile_source(source).expect("compile");
    let mut counts = [0; 3];
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let chunk = chunks.get(ChunkId::new(raw)).expect("chunk");
        let code = &chunk.as_resident().expect("resident").code;
        let mut pc = 0;
        while let Some(&word) = code.get(pc) {
            pc += crate::compiler::instruction_words(word);
            match decode_op(word) {
                Opcode::KeepArguments => counts[0] += 1,
                Opcode::ApplyArguments => counts[1] += 1,
                Opcode::Ext if decode_a(word) == ExtOp::CreateArguments as u8 => counts[2] += 1,
                _ => {}
            }
        }
    }
    counts
}

fn count_ext(source: &str, wanted: ExtOp) -> usize {
    let (chunks, _, _) = compile_source(source).expect("compile");
    let mut count = 0;
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let chunk = chunks.get(ChunkId::new(raw)).expect("chunk");
        let code = &chunk.as_resident().expect("resident").code;
        let mut pc = 0;
        while let Some(&word) = code.get(pc) {
            pc += crate::compiler::instruction_words(word);
            if decode_op(word) == Opcode::Ext && decode_a(word) == wanted as u8 {
                count += 1;
            }
        }
    }
    count
}

#[test]
fn only_functions_that_only_read_arguments_length_skip_the_object() {
    for source in [
        "(function (a, b) { return arguments.length })",
        "(function (a, b) { 'use strict'; if (arguments.length === 3) return a; return b })",
        "(function (a) { a = 8; return arguments.length })",
        "(function () { return arguments.length + (arguments.length === 2 ? 1 : 0) })",
        "(function () { return arguments.length.toFixed(0) })",
        "(function () { return arguments.length?.toFixed(0) })",
    ] {
        assert_eq!(
            count_ext(source, ExtOp::GetArgumentsLength),
            1,
            "GetArgumentsLength of {source}"
        );
        assert_eq!(
            count_ext(source, ExtOp::CreateArguments),
            0,
            "CreateArguments of {source}"
        );
    }
    for source in [
        "(function () { return arguments.callee })",
        "(function () { return arguments })",
        "(function () { return arguments.length() })",
        "(function () { return arguments?.length })",
        "(function () { g.apply(this, arguments); return arguments.length })",
        "(function () { return () => arguments.length })",
        "(function () { return () => arguments })",
        "(function (arguments) { return arguments.length })",
        "(function arguments() { return arguments.length })",
        "(function () { var arguments; return arguments.length })",
        "(function () { { let arguments = [1]; return arguments.length } })",
        "(function () { const arguments = [1]; return arguments.length })",
        "(function () { function arguments() {} return arguments.length })",
        "(function () { class C { [arguments]() {} } return arguments.length })",
        "(function () { try { throw [1] } catch (arguments) { return arguments.length } })",
        "(function () { arguments = [1]; return arguments.length })",
        "(function () { arguments.length = 0 })",
        "(function () { arguments.length++ })",
        "(function () { delete arguments.length })",
        "(function () { eval(\"\"); return arguments.length })",
        "(function () { with (g) { return arguments.length } })",
        "(function (a = arguments.length) { return a })",
        "(function (a = 1) { return arguments.length })",
        "(function (...r) { return arguments.length })",
        "(function () { for (let arguments of [1]) {} return arguments.length })",
        "(function () { [arguments.length] = [1] })",
        "(function () { return (() => eval(\"arguments\"))() })",
        "(function* () { yield arguments.length })",
        "(async function () { return arguments.length })",
    ] {
        assert_eq!(
            count_ext(source, ExtOp::GetArgumentsLength),
            0,
            "GetArgumentsLength of {source}"
        );
    }
}

#[test]
fn virtual_arguments_length_counts_real_caller_arguments_without_objects() {
    for mode in ["", "'use strict';"] {
        let source = format!(
            "function count(a, b) {{ {mode} return arguments.length }}
             function C(a) {{ {mode} this.n = arguments.length }}
             function m(a) {{ {mode} a = 9; return arguments.length }}
             function outer(a, b) {{
                 {mode}
                 function inner(a, b, c, d) {{ {mode} return arguments.length }}
                 return arguments.length + ':' + inner(1, 2, 3, 4)
             }}
             [
                 count(), count(1), count(1, 2),
                 count(1, 2, 3, 4, 5, 6, 7, 8, 9, 10),
                 count.call(null, 1, 2, 3),
                 count.apply(null, [1, 2, 3, 4]),
                 count.bind(null, 1, 2)(3, 4, 5),
                 new C(1, 2, 3).n,
                 Reflect.construct(C, [1, 2, 3, 4]).n,
                 [10, 20].map(count).join(','),
                 [10, 20].reduce(count, 0),
                 outer(1, 2),
                 m(1, 2, 3),
             ].join('|')"
        );
        let (result, made) = run(&source);
        assert_eq!(result, "0|1|2|10|3|4|5|3|4|3,3|4|2:4|3", "mode {mode}");
        assert_eq!(made, 0, "arguments objects with mode {mode}");
    }
}

#[test]
fn only_functions_that_only_index_arguments_use_get_argument() {
    for source in [
        "(function (a) { return arguments[0] })",
        "(function (a) { 'use strict'; return arguments[0] })",
        "(function (a, b) { return arguments.length > 2 && arguments[2] !== undefined ? arguments[2] : 0 })",
        "(function () { var out = []; for (var i = 0; i < arguments.length; i++) out.push(arguments[i]); return out })",
        "(function () { return arguments[arguments.length - 1] })",
        "(function () { return arguments[0] | 0 })",
        "(function () { return arguments[0]?.x })",
        "(function () { return arguments[\"length\"] })",
    ] {
        assert!(
            count_ext(source, ExtOp::GetArgument) >= 1,
            "GetArgument of {source}"
        );
        assert_eq!(
            count_ext(source, ExtOp::CreateArguments),
            0,
            "CreateArguments of {source}"
        );
    }
    for source in [
        "(function (a) { a = 1; return arguments[0] })",
        "(function (a) { 'use strict'; a = 1; return arguments[0] })",
        "(function () { return arguments[0]() })",
        "(function () { return arguments?.[0] })",
        "(function () { return () => arguments[0] })",
        "(function () { arguments[0] = 1; return arguments[0] })",
        "(function () { delete arguments[0]; return arguments[0] })",
        "(function () { g.apply(this, arguments); return arguments[0] })",
        "(function () { return [].slice.call(arguments)[0] + arguments[0] })",
        "(function () { eval(\"\"); return arguments[0] })",
        "(function (o) { with (o) { return arguments[0] } })",
        "(function (arguments) { return arguments[0] })",
        "(function () { var arguments; return arguments[0] })",
        "(function () { { let arguments = [9]; return arguments[0] } })",
        "(function (a = 1) { return arguments[0] })",
        "(function (...r) { return arguments[0] })",
        "(function* () { yield arguments[0] })",
        "(async function () { return arguments[0] })",
    ] {
        assert_eq!(
            count_ext(source, ExtOp::GetArgument),
            0,
            "GetArgument of {source}"
        );
    }
}

#[test]
fn indexed_arguments_read_kept_registers_and_fall_back_cleanly() {
    for mode in ["", "'use strict';"] {
        let source = format!(
            "function def(a, b) {{ {mode} return arguments[0] + ':' + (arguments.length > 1 && arguments[1] !== undefined ? arguments[1] : 9) }}
             function sum() {{ {mode} var total = 0; for (var i = 0; i < arguments.length; i++) total += arguments[i]; return total }}
             function last() {{ {mode} return arguments[arguments.length - 1] }}
             function trunc() {{ {mode} return arguments[0] | 0 }}
             function opt() {{ {mode} return arguments[0]?.x }}
             function Box(a, b) {{ {mode} this.v = arguments[1] }}
             function pick1() {{ {mode} return arguments[1] }}
             [
                 def(1), def(1, undefined), def(1, 2),
                 sum(), sum(1, 2, 3), sum(1, 2, 3, 4, 5, 6, 7, 8),
                 last(4, 5, 6), trunc(7.9), opt({{ x: 3 }}),
                 sum.call(null, 2, 3), sum.apply(null, [4, 5]), sum.bind(null, 1, 2)(3),
                 new Box(8, 9).v, Reflect.construct(Box, [2, 6]).v,
                 [10, 20].map(pick1).join(','),
             ].join('|')"
        );
        let (result, made) = run(&source);
        assert_eq!(
            result, "1:9|1:9|1:2|0|6|36|6|7|3|5|9|6|9|6|0,1",
            "mode {mode}"
        );
        assert_eq!(made, 0, "arguments objects with mode {mode}");

        let big = format!(
            "function sum() {{ {mode} var total = 0; for (var i = 0; i < arguments.length; i++) total += arguments[i]; return total }}
             String(sum(1, 2, 3, 4, 5, 6, 7, 8, 9, 10))"
        );
        let (result, made) = run(&big);
        assert_eq!(result, "55", "mode {mode}");
        assert_eq!(made, 1, "arguments objects with mode {mode}");

        let keys = format!(
            "function keys(a) {{ {mode} return arguments[\"0\"] + ':' + arguments[\"length\"] }}
             keys(7, 8)"
        );
        let (result, _) = run(&keys);
        assert_eq!(result, "7:2", "fallback keys with mode {mode}");

        let oob = format!(
            "function oob() {{ {mode} return arguments[5] }}
             Object.prototype[5] = 'proto';
             try {{ oob(1) }} finally {{ delete Object.prototype[5] }}"
        );
        let (result, _) = run(&oob);
        assert_eq!(result, "proto", "oob with mode {mode}");

        let by_key = format!(
            "var log = [];
             var key = {{ toString() {{ log.push('k'); return '1' }} }};
             function byKey(a, b) {{ {mode} var v = arguments[key]; return v + ':' + log.join() }}
             byKey(10, 20)"
        );
        let (result, _) = run(&by_key);
        assert_eq!(result, "20:k", "dynamic key with mode {mode}");

        let throws = format!(
            "var badKey = {{ toString() {{ throw new Error('boom') }} }};
             function boom() {{ {mode} try {{ arguments[badKey] }} catch (e) {{ return e.message }} }}
             boom(1)"
        );
        let (result, _) = run(&throws);
        assert_eq!(result, "boom", "throwing key with mode {mode}");
    }
    let (result, made) = run(
        "function dup(a, a) { return arguments[0] + ':' + arguments[1] }
dup(4, 5)",
    );
    assert_eq!(result, "4:5");
    assert_eq!(made, 0);
    let (result, _) = run(
        "function callee() { 'use strict'; try { return arguments[\"callee\"] } catch (e) { return e.name } }
         callee(1)",
    );
    assert_eq!(result, "TypeError");
}

#[test]
fn only_functions_that_pass_their_arguments_on_keep_them() {
    for (body, expected) in [
        ("return g.apply(this, arguments)", [1, 1, 0]),
        ("'use strict'; g.apply(this, (arguments))", [1, 1, 0]),
        (
            "return s !== null && s.apply(this, arguments) || this",
            [1, 1, 0],
        ),
        ("return g.apply(this, arguments).h(1).i()", [1, 1, 0]),
        ("for (g.apply(this, arguments); 0;);", [1, 1, 0]),
        ("g.apply(h.apply(this, arguments), arguments)", [1, 2, 0]),
        ("g.apply(this, arguments, 1)", [0, 0, 1]),
        ("g.apply(arguments, arguments)", [0, 0, 1]),
        (
            "g.apply(this, arguments); return arguments.length",
            [0, 0, 1],
        ),
        ("g.apply(this, arguments); return arguments[0]", [0, 0, 1]),
        ("g.apply(this, [].slice.call(arguments))", [0, 0, 1]),
        ("g?.h.apply(this, arguments)", [0, 0, 1]),
        ("g.apply?.(this, arguments)", [0, 0, 1]),
        ("g['apply'](this, arguments)", [0, 0, 1]),
        ("g.apply(...[this], arguments)", [0, 0, 1]),
        ("return () => g.apply(this, arguments)", [0, 0, 1]),
        ("eval(''); g.apply(this, arguments)", [0, 0, 1]),
        ("with (g) {} g.apply(this, arguments)", [0, 0, 1]),
        ("'use strict'; a = 1; g.apply(this, arguments)", [0, 0, 1]),
        ("(() => a++)(); g.apply(this, arguments)", [0, 0, 1]),
    ] {
        let source = format!("(function (a) {{ {body} }})");
        assert_eq!(instructions(&source), expected, "{body}");
    }
    for source in [
        "(function* () { g.apply(this, arguments) })",
        "(async function () { g.apply(this, arguments) })",
        "(function (a = 1) { g.apply(this, arguments) })",
    ] {
        assert_eq!(instructions(source), [0, 0, 1], "{source}");
    }
    let hidden_eval = "(function () { class C { static { eval('') } } g.apply(this, arguments) })";
    assert_eq!(instructions(hidden_eval)[..2], [0, 0]);
}

#[test]
fn class_libraries_construct_without_objects_or_nested_loops() {
    let mut engine = crate::Engine::new().expect("engine");
    let count = || [Event::ArgumentsObject, Event::NestedRun].map(total);
    let before = count();
    let result = engine.eval_script(
        "const Color = function () { this.initialize.apply(this, arguments) };
         Color.prototype.initialize = function (r, g, b) { this.text = [r, g, b].join() };
         const Base = function (x) { this.x = x };
         const Child = (function (_super) {
             function Child() {
                 var _this = _super !== null && _super.apply(this, arguments) || this;
                 _this.y = 1;
                 return _this;
             }
             return Child;
         })(Base);
         const out = [];
         for (let i = 0; i < 3; i++) out.push(new Color(i, 2, 3).text, new Child(i).x);
         out.join()",
    );
    assert_eq!(result.expect("script"), "0,2,3,0,1,2,3,1,2,2,3,2");
    assert_eq!(count(), [before[0], before[1] + 1]);
}

#[test]
fn every_number_of_arguments_arrives_and_spares_the_variables() {
    const MOST: usize = 12;
    let given: Vec<String> = (0..=MOST)
        .map(|count| (0..count).map(|index| index.to_string()).collect())
        .map(|given: Vec<String>| given.join(","))
        .collect();
    let calls: Vec<String> = given.iter().map(|given| format!("pass({given})")).collect();
    let expected: Vec<String> = given.iter().map(|given| format!("|1|2|{given}")).collect();
    for (params, kept) in [("", 8), ("a, b", 8), ("a,b,c,d,e,f,g,h,i,j", 10)] {
        for mode in ["", "'use strict';"] {
            let source = format!(
                "function pass({params}) {{ {mode} var u, v = 1; let w = 2;
                     const list = take.apply(null, arguments);
                     return [u, v, w, list].join('|') }}
                 [{}].join(';')",
                calls.join(",")
            );
            check(
                TAKE,
                &[(&source, &expected.join(";"), (MOST - kept) as u32)],
            );
        }
    }
}

#[test]
fn long_lists_and_many_variables_work() {
    let names: Vec<String> = (0..300).map(|index| format!("v{index}")).collect();
    let wide = format!(
        "(function () {{ var {}; v299 = 7; return take.apply(null, arguments) + v299 }})(1, 2)",
        names.join(",")
    );
    check(
        TAKE,
        &[
            (&wide, "1,27", 0),
            (
                "(function () { return take.apply(null, arguments).length })(...Array(300).fill(1))",
                "599",
                1,
            ),
        ],
    );
}

#[test]
fn every_kind_of_target_gets_the_receiver_and_the_arguments() {
    let setup =
        format!("{TAKE} let target; function pass() {{ return target.apply(this, arguments) }}");
    check(
        &setup,
        &[
            (
                "target = strict; pass.call(target, 1, 2) === String(target) + ',1,2'",
                "true",
                0,
            ),
            ("target = strict; pass.call(6, 1)", "6,1,", 0),
            ("target = Math.max; pass(3, 9, 4)", "9", 0),
            ("target = strict.bind(5, 1); pass(2)", "5,1,2", 0),
            (
                "target = new Proxy(strict, {}); pass.call(6, 1, 2)",
                "6,1,2",
                0,
            ),
            (
                "target = function* (a, b) { yield a + b }; [...pass(1, 2)].join()",
                "3",
                0,
            ),
            (
                "target = async function () {}; pass() instanceof Promise",
                "true",
                0,
            ),
            (
                "target = Function.prototype.call; pass.call(strict, 5, 1)",
                "5,1,",
                0,
            ),
            (
                "target = Function.prototype.apply; pass.call(strict, 5, [1, 2])",
                "5,1,2",
                0,
            ),
            (
                "(function () {
                    return (function () { return this === globalThis }).apply(null, arguments)
                })()",
                "true",
                0,
            ),
            (
                "(function () {
                    return (function () { return typeof this }).apply('s', arguments)
                })()",
                "object",
                0,
            ),
        ],
    );
}

#[test]
fn a_target_that_cannot_be_called_throws_as_before() {
    check(
        "",
        &[(
            "const names = [];
             class A {}
             const uncallable = Object.create(Function.prototype);
             for (const target of [undefined, {}, { apply: 1 }, A, uncallable]) {
                 (function () {
                     try { target.apply(this, arguments) } catch (error) { names.push(error.name) }
                 })(1);
             }
             names.join()",
            "TypeError,TypeError,TypeError,TypeError,TypeError",
            4,
        )],
    );
}

#[test]
fn another_apply_gets_one_object_that_later_calls_share() {
    check(
        TAKE,
        &[
            (
                "const lists = [];
                 const target = () => 0;
                 target.apply = (self, list) => {
                     lists.push(list);
                     list[0] = 'changed';
                     return list.length;
                 };
                 (function (a) {
                     const count = target.apply(null, arguments) + target.apply(null, arguments);
                     const same = lists[0] === lists[1];
                     return [count, same, take.apply(null, arguments)].join('|');
                 })(1, 2)",
                "4|true|changed,2",
                1,
            ),
            (
                "Function.prototype.apply = function (self, list) { return 'page' + list.length };
                 (function () { return take.apply(null, arguments) })(1, 2)",
                "page2",
                1,
            ),
            (
                "(function () {
                    return take.apply(null, arguments) + take.apply(null, arguments)
                })(1, 2, 3, 4, 5, 6, 7, 8, 9)",
                "1,2,3,4,5,6,7,8,91,2,3,4,5,6,7,8,9",
                1,
            ),
        ],
    );
}

#[test]
fn a_call_evaluates_its_parts_in_order() {
    check(
        TAKE,
        &[
            (
                "const log = [];
                 const apply = (self, list) => log.push(self, list.length);
                 const method = { get apply() { log.push('apply'); return apply } };
                 const target = { get method() { log.push('method'); return method } };
                 (function () {
                     target.method.apply(log.push('this') && 'self', arguments);
                 })(1, 2);
                 log.join()",
                "method,apply,this,self,2",
                1,
            ),
            (
                "const f = () => 'old';
                 (function () { return f.apply(f.apply = () => 'new', arguments) })()",
                "old",
                0,
            ),
            (
                "(function () {
                    return strict.apply(take.apply(null, arguments), arguments)
                })(1, 2)",
                "1,2,1,2",
                0,
            ),
            (
                "(function () {
                    var x = strict.apply(x, arguments);
                    x = strict.apply(x, arguments);
                    return x;
                })(1, 2)",
                "undefined,1,2,1,2",
                0,
            ),
            (
                "(function () {
                    return take.apply(null, arguments).split(',').reverse().join('')
                })(1, 2)",
                "21",
                0,
            ),
            (
                "(function () {
                    let length = 0;
                    for (let i = 0; i < 3; i++) {
                        try {
                            (() => { throw i }).apply(null, arguments);
                        } catch {
                            length += take.apply(null, arguments).length;
                        }
                    }
                    return length;
                })(1, 2)",
                "9",
                0,
            ),
        ],
    );
}

#[test]
fn parameters_and_other_bindings_keep_their_meaning() {
    for (function, given, expected) in [
        (
            "(a) { const f = () => a; return take.apply(null, arguments) + f() }",
            "4, 5",
            "4,54",
        ),
        (
            "(a, a) { return take.apply(null, arguments) + a }",
            "1, 2",
            "1,22",
        ),
        (
            "(a) { a = 5; return take.apply(null, arguments) }",
            "1, 2",
            "5,2",
        ),
        (
            "(a) { 'use strict'; a = 5; return take.apply(null, arguments) }",
            "1, 2",
            "1,2",
        ),
        (
            "(a) { 'use strict'; eval('a = 5'); return take.apply(null, arguments) }",
            "1",
            "1",
        ),
        (
            "(a) { with ({ a: 1 }) { a = 2 } return take.apply(null, arguments) }",
            "7",
            "7",
        ),
        (
            "() { return (() => take.apply(null, arguments))() }",
            "1, 2",
            "1,2",
        ),
        (
            "() { { let arguments = [8]; return take.apply(null, arguments) } }",
            "1",
            "8",
        ),
        (
            "() { try { throw [8] } catch (arguments) { return take.apply(null, arguments) } }",
            "1",
            "8",
        ),
        (
            "(arguments) { return take.apply(null, arguments) }",
            "[7]",
            "7",
        ),
        (
            "() { var arguments = [6]; return take.apply(null, arguments) }",
            "1",
            "6",
        ),
        ("() { return take?.apply(null, arguments) }", "1, 2", "1,2"),
        (
            "() { return String((void 0)?.apply(null, arguments)) }",
            "1",
            "undefined",
        ),
        ("() { return take.apply?.(null, arguments) }", "1, 2", "1,2"),
        (
            "() { return take['apply'](null, arguments) }",
            "1, 2",
            "1,2",
        ),
        (
            "() { return take.apply(...[null], arguments) }",
            "1, 2",
            "1,2",
        ),
        (
            "() { return take.apply(null, arguments, 3) }",
            "1, 2",
            "1,2",
        ),
        (
            "() { return new (class { [take.apply(null, arguments)] = 3 })()['1,2'] }",
            "1, 2",
            "3",
        ),
    ] {
        let source = format!("{TAKE} String((function {function})({given}))");
        assert_eq!(run(&source).0, expected, "{function}");
    }
    let parent = "{ apply: (self, list) => list.length }";
    let source = format!(
        "({{ __proto__: {parent}, f() {{ return super.apply(this, arguments) }} }}).f(1, 2)"
    );
    assert_eq!(run(&source).0, "2");
}

#[test]
fn arguments_survive_collections_between_calls() {
    check(
        "",
        &[(
            "const tags = (...list) => list.map((item) => item.tag).join('');
             tags.other = { apply: (self, list) => tags(...list) };
             function pass() {
                 let made = [];
                 for (let i = 0; i < 50; i++) made.push({ i });
                 const first = tags.apply(null, arguments);
                 made = tags.other.apply(null, arguments);
                 return first + made + tags.apply(null, arguments);
             }
             pass({ tag: 'a' }, { tag: 'b' })",
            "ababab",
            1,
        )],
    );
}

#[test]
fn a_long_sum_beside_the_call_does_not_exhaust_the_stack() {
    let sum = "+x".repeat(30_000);
    let source =
        format!("(function () {{ let x = 1; take.apply(null, arguments); return 0{sum} }})(1)");
    let result = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(move || run(&format!("{TAKE}{source}")))
        .expect("spawn")
        .join()
        .expect("join");
    assert_eq!(result, ("30000".to_owned(), 0));
}

#[test]
fn kept_arguments_for_of_fast_path_and_fallbacks() {
    assert_eq!(
        instructions("(function () { let s = 0; for (const x of arguments) s += x; return s })"),
        [1, 0, 0]
    );
    let with_length = "(function () { for (const x of arguments) {} return arguments.length })";
    assert_eq!(instructions(with_length), [1, 0, 0]);
    assert_eq!(count_ext(with_length, ExtOp::GetArgumentsLength), 1);
    assert_eq!(
        instructions("(function (a) { a = 1; for (const x of arguments) {} })"),
        [0, 0, 1]
    );
    assert_eq!(
        instructions("(function () { { let arguments = [1]; for (const x of arguments) {} } })"),
        [0, 0, 1]
    );
    assert_eq!(
        instructions("(function () { for (const k in arguments) {} })"),
        [0, 0, 1]
    );
    let sum4 =
        "function f() { let s = 0; for (const x of arguments) s += x; return s } f(1, 2, 3, 4)";
    assert_eq!(run(sum4), ("10".to_owned(), 0));
    let sum9 = "function f() { let s = 0; for (const x of arguments) s += x; return s } \
        f(1,2,3,4,5,6,7,8,9)";
    assert_eq!(run(sum9), ("45".to_owned(), 1));
    let script = r#"(() => {
  const out = [];

  function sum() {
    let s = 0;
    for (const x of arguments) s += x;
    return s;
  }
  out.push([
    sum(), sum(5), sum(1, 2, 3, 4), sum(1, 2, 3, 4, 5, 6, 7, 8),
    sum(1, 2, 3, 4, 5, 6, 7, 8, 9, 10),
  ].join(","));

  function sumStrict() {
    'use strict';
    let s = 0;
    for (const x of arguments) s += x;
    return s + ":" + arguments[0];
  }
  out.push([
    sumStrict(), sumStrict(3), sumStrict(1, 2, 3, 4),
    sumStrict(1, 2, 3, 4, 5, 6, 7, 8, 9),
  ].join(","));

  function withLen() {
    let s = arguments.length;
    for (const x of arguments) s += x;
    return s;
  }
  out.push(String(withLen(100, 100, 103)));

  function withIdx() {
    let s = arguments[1];
    for (const x of arguments) s += x;
    return s;
  }
  out.push(String(withIdx(3, 5, 9, 4)));

  function withSymIter() {
    let s = 0;
    for (const x of arguments) s += x;
    return typeof arguments[Symbol.iterator] + ":" + s;
  }
  function withSymIterStrict() {
    'use strict';
    let s = 0;
    for (const x of arguments) s += x;
    return typeof arguments[Symbol.iterator] + ":" + s;
  }
  out.push(withSymIter(1, 2, 3));
  out.push(withSymIterStrict(1, 2, 3));

  function withApply() {
    let s = 0;
    for (const x of arguments) s += x;
    return Math.max.apply(null, arguments) + ":" + s;
  }
  out.push(withApply(13, -1, -2, -3));

  function pairArgs() {
    const vals = [];
    for (const [a, b] of arguments) vals.push(a, b);
    return vals.join(",");
  }
  out.push(pairArgs([3, 7]));

  function rec(n) {
    let s = 0;
    for (const x of arguments) s += x;
    if (n > 0) s += rec(n - 1);
    return s;
  }
  out.push(String(rec(2, 2)));

  function mappedClosure(a) {
    const f = () => { a = 2; };
    let s = 0;
    for (const x of arguments) s += x;
    f();
    return s + "," + arguments[0];
  }
  out.push(mappedClosure(1, 10));

  function shadowLet() {
    {
      let arguments = [9, 8];
      const vals = [];
      for (const x of arguments) vals.push(x);
      return vals.join(",");
    }
  }
  out.push(shadowLet(1, 2, 3));

  function shadowTdz() {
    try {
      for (const arguments of arguments) {}
      return "none";
    } catch (e) {
      return e.name;
    }
  }
  out.push(shadowTdz(1, 2));

  function arrowArgs() {
    const f = () => {
      const vals = [];
      for (const x of arguments) vals.push(x);
      return vals.join(",");
    };
    return f();
  }
  out.push(arrowArgs(4, 5));

  function forInArgs() {
    const keys = [];
    for (const k in arguments) keys.push(k);
    return keys.join(",");
  }
  out.push(forInArgs(10, 20));

  const origArrayIter = Array.prototype[Symbol.iterator];
  function patchedArrayIter() {
    let s = 0;
    for (const x of arguments) s += x;
    return s;
  }
  let p1;
  try {
    Array.prototype[Symbol.iterator] = function () { return ["bad"][Symbol.iterator](); };
    p1 = patchedArrayIter(1, 2, 3);
  } finally {
    Array.prototype[Symbol.iterator] = origArrayIter;
  }
  out.push(String(p1));

  const iterProto = Object.getPrototypeOf([][Symbol.iterator]());
  const origNext = iterProto.next;
  function patchedNext() {
    let s = 0;
    for (const x of arguments) s += x;
    return s;
  }
  let p2;
  try {
    let n = 0;
    iterProto.next = function () {
      return n++ < 3 ? { value: 20, done: false } : { value: undefined, done: true };
    };
    p2 = patchedNext(1, 2, 3);
  } finally {
    iterProto.next = origNext;
  }
  out.push(String(p2));

  const origReturn = iterProto.return;
  function breakClose() {
    const vals = [];
    let closed = 0;
    try {
      for (const x of arguments) {
        vals.push(x);
        if (x === 1) {
          iterProto.return = function () { closed++; return { value: undefined, done: true }; };
        }
        if (x === 2) break;
      }
    } finally {
      if (origReturn === undefined) delete iterProto.return;
      else iterProto.return = origReturn;
    }
    return vals.join(",") + ":" + closed;
  }
  out.push(breakClose(1, 2, 3));

  function throwClose() {
    let closed = 0;
    try {
      try {
        for (const x of arguments) {
          if (x === 1) {
            iterProto.return = function () { closed++; return { value: undefined, done: true }; };
          }
          if (x === 2) throw new RangeError("x");
        }
      } finally {
        if (origReturn === undefined) delete iterProto.return;
        else iterProto.return = origReturn;
      }
    } catch (e) {
      return e.name + ":" + closed;
    }
    return "none";
  }
  out.push(throwClose(1, 2, 3));

  return out.join(" | ");
})()
"#;
    assert_eq!(
        crate::eval_fresh(script).expect("kept arguments for-of"),
        concat!(
            "0,5,10,36,55 | 0:undefined,3:3,10:1,45:1 | 306 | 26 | function:6 | ",
            "function:6 | 13:7 | 3,7 | 5 | 11,2 | 9,8 | ReferenceError | 4,5 | ",
            "0,1 | 6 | 60 | 1,2:1 | RangeError:1"
        )
    );
}
