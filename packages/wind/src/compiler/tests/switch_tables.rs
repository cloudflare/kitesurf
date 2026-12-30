// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A `switch` with constant cases looks the value up in a table. It has to choose the same
//! clause as comparing the value with one case after the other, which these tests do as well.

use alloc::format;
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use super::{compile_source, eval_both, run_with};
use crate::compiler::bytecode::{
    ChunkBody, CompareTest, ExtOp, Opcode, PRIM_TYPE, PRIM_TYPE_LAST, TYPEOF_SWITCH_TABLE,
    decode_a, decode_bx, decode_op, encode_abx, encode_sjx,
};
use crate::compiler::{deserialize_chunk, instruction_words, serialize_chunk, verify_chunk};
use crate::value::{ChunkId, Value};
use crate::{DefaultHost, Engine};

/// Runs a script in both compilers, and once more with every function compiled when it is first
/// called.
#[track_caller]
fn check(source: &str, expected: &str) {
    assert_eq!(eval_both(source), expected, "{source}");
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let lazy = engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    assert_eq!(lazy, expected, "lazy: {source}");
}

fn body_named(source: &str, name: &str) -> ChunkBody {
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    (1..=chunks.len() as u32)
        .filter_map(core::num::NonZeroU32::new)
        .filter_map(|raw| chunks.get(ChunkId::new(raw))?.as_resident())
        .find(|body| atoms.resolve(body.name) == Some(name))
        .unwrap_or_else(|| panic!("no function {name}"))
        .clone()
}

fn ops(body: &ChunkBody) -> Vec<Opcode> {
    let mut ops = Vec::new();
    let mut pc = 0;
    while let Some(&word) = body.code.get(pc) {
        ops.push(decode_op(word));
        pc += instruction_words(word);
    }
    ops
}

fn count(ops: &[Opcode], op: Opcode) -> usize {
    ops.iter().filter(|&&other| other == op).count()
}

fn has_typeof_switch(body: &ChunkBody) -> bool {
    let mut pc = 0;
    while let Some(&word) = body.code.get(pc) {
        if decode_op(word) == Opcode::Switch && body.code.get(pc + 1) == Some(&TYPEOF_SWITCH_TABLE)
        {
            return true;
        }
        pc += instruction_words(word);
    }
    false
}

fn has_same_type_cmp(body: &ChunkBody) -> bool {
    let mut pc = 0;
    while let Some(&word) = body.code.get(pc) {
        if decode_op(word) == Opcode::CmpJmp
            && body
                .code
                .get(pc + 1)
                .copied()
                .and_then(CompareTest::from_payload)
                == Some(CompareTest::SameType)
        {
            return true;
        }
        pc += instruction_words(word);
    }
    false
}

fn has_type_prim_jmp(body: &ChunkBody) -> bool {
    let mut pc = 0;
    while let Some(&word) = body.code.get(pc) {
        if decode_op(word) == Opcode::CmpPrimJmp
            && (PRIM_TYPE..=PRIM_TYPE_LAST).contains(&decode_bx(word))
        {
            return true;
        }
        pc += instruction_words(word);
    }
    false
}

fn has_ext_op(body: &ChunkBody, target: ExtOp) -> bool {
    let mut pc = 0;
    while let Some(&word) = body.code.get(pc) {
        if decode_op(word) == Opcode::Ext && decode_a(word) == target as u8 {
            return true;
        }
        pc += instruction_words(word);
    }
    false
}

const VALUES: &str =
    "[0, -0, 1, 2, 3, 7, -1, 1.5, 0.1 + 0.2, 65536, 4294967296, -2147483648, 1e300,
    NaN, Infinity, '', '0', '1', 'a', 'b', 'ab', 'a' + (0, 'b'), 'xaby'.slice(1, 3), 'length',
    ['len', 'gth'].join(''), 'caf\\u00e9', 'caf' + String.fromCharCode(233), '\\u03b1', '\\ud800',
    true, false, null, undefined, {}, [1], ['a'], Symbol.iterator, 1n, 0n,
    { toString() { throw 'called' }, valueOf() { throw 'called' } }]";

#[test]
fn a_table_chooses_like_a_chain_of_tests() {
    let lists = [
        "0, 1, 2, 3",
        "3, 1, 0, 2, 1, 7",
        "'a', 'b', 'ab', 'length'",
        "1, '1', true, null, undefined, 0, '0', '', false",
        "-0, -1, 1.5, 65536, 4294967296, -2147483648, 1e300",
        "0.30000000000000004, 0.3, 'a', 100, 356, 612, 868",
        "'caf\\u00e9', '\\u03b1', '\\ud800', '\\udc00', 'x', 'y'",
        "0, 256, 512, 768, 1024, 65536, 131072, 'a', 'b', 'ab'",
    ];
    for list in lists {
        let cases: String = list
            .split(", ")
            .enumerate()
            .map(|(index, case)| format!("case {case}: return {index}; "))
            .collect();
        // Only the AST compiler takes array spread, so the second form always runs there. The
        // first one also runs in the single-pass compiler if that accepts it.
        for prefix in ["", "[...[]]; "] {
            let source = format!(
                "{prefix}function table(v) {{ switch (v) {{ {cases} default: return -1 }} }}
                 function chain(v) {{ var all = [{list}];
                     for (var i = 0; i < all.length; i++) {{ if (all[i] === v) return i; }}
                     return -1; }}
                 var values = {VALUES}, wrong = [];
                 for (var i = 0; i < values.length; i++) {{
                     if (table(values[i]) !== chain(values[i])) wrong.push(i); }}
                 wrong.length + ':' + wrong.join()"
            );
            check(&source, "0:");
        }
    }
}

#[test]
fn clauses_run_in_order_wherever_the_default_is() {
    let clauses = [
        "case 1: log += 'a';",
        "case 2: log += 'b'; break;",
        "case 3:",
        "case 4: log += 'c';",
    ];
    for position in 0..=clauses.len() {
        let mut all = clauses.to_vec();
        all.insert(position, "default: log += 'd';");
        let table = all.join(" ");
        // A call is no constant, so this one compares with one case after the other, as every
        // `switch` did before there were tables.
        let chain = table
            .replace("case ", "case same(")
            .replace(':', "):")
            .replace("default)", "default");
        for prefix in ["", "[...[]]; "] {
            let source = format!(
                "{prefix}var log; function same(v) {{ return v; }}
                 function table(v) {{ log = ''; switch (v) {{ {table} }} return log; }}
                 function chain(v) {{ log = ''; switch (v) {{ {chain} }} return log; }}
                 var wrong = [];
                 for (var i = 0; i < 7; i++) {{
                     if (table(i) !== chain(i)) wrong.push(i + table(i) + chain(i)); }}
                 wrong.join()"
            );
            check(&source, "");
        }
    }
}

#[test]
fn other_tests_run_after_the_constants_above_them() {
    let source = "var log; function t(v) { log.push(v); return v; }
        function f(v) { log = []; switch (v) {
            case 1: case 2: case 3: case 4: case 'a': return log + '|low';
            case t(5): return log + '|five';
            case 6: case 5: case 'b': case 'c': case 'd': return log + '|high';
            case t(1): return log + '|never';
            case 7: return log + '|seven';
            default: return log + '|none'; } }
        [f(1), f('a'), f(5), f(6), f('d'), f(7), f(8), f('5')].join(' ')";
    let expected = "|low |low 5|five 5|high 5|high 5,1|seven 5,1|none 5,1|none";
    check(source, expected);
    check(&format!("[...[]]; {source}"), expected);
    let thrown = "function f(v) { switch (v) { case 1: case 2: case 3: case 4: return 'found';
        case (() => { throw 'reached' })(): case 5: return 'later' } }
        const out = [f(3)]; try { f(5) } catch (e) { out.push(e) } out.join()";
    check(thrown, "found,reached");
}

#[test]
fn the_first_of_two_equal_cases_counts() {
    let source = "function f(v) { var log = ''; switch (v) {
            case 1: log += 'a'; case 'x': log += 'b'; case 1.0: log += 'c'; break;
            case 'x': log += 'd'; case 0: log += 'e'; case -0: log += 'f'; }
            return log; }
        [f(1), f('x'), f(0), f(-0), f(2)].join()";
    check(source, "abc,bc,ef,ef,");
    check(&format!("[...[]]; {source}"), "abc,bc,ef,ef,");
}

#[test]
fn names_and_expressions_can_be_constants() {
    let source = "[...[]]; const ONE = 1, TWO = ONE + 1; let three = 3; var undef;
        function outer() { const A = 10, B = A * 2;
            return (v) => { switch (v) {
                case A: return 'A'; case B: return 'B'; case -1: return 'minus';
                case 1 << 4: return 'shift'; case 'x' + 'y': return 'text';
                case void 0: return 'void'; case (('p')): return 'parens';
                case NaN: return 'NaN'; case 0 / 0: return 'nan';
                case three: return 'variable'; case !0: return 'yes';
                case ONE: return 'one'; } return 'none' } }
        const f = outer();
        [10, 20, -1, 16, 'xy', undefined, 'p', NaN, 3, true, 1, 2].map(f).join()";
    check(
        source,
        "A,B,minus,shift,text,void,parens,none,variable,yes,one,none",
    );
    let shadowed = "[...[]]; const f = (v, undefined) => { switch (v) {
            case 1: case 2: case 3: case 4: return 'number';
            case undefined: return 'shadow' } return 'none' };
        [f(5, 5), f(void 0, 5), f(4, 5)].join()";
    check(shadowed, "shadow,none,number");
}

#[test]
fn texts_are_found_by_what_they_say() {
    let long = "x".repeat(500);
    let source = format!(
        "function f(v) {{ switch (v) {{
            case 'one': return 1; case 'three': return 3; case 'q': return 'q';
            case '{long}': return 'long'; case '': return 'empty'; default: return 0 }} }}
         var source = 'zero one two three q', rope = '';
         for (var i = 0; i < 500; i++) rope += 'x';
         var out = source.split(' ').map(f);
         out.push(f(source.slice(5, 8)), f('th' + 'ree'.slice(0)), f(rope), f(rope + 'x'));
         out.push(f(rope.slice(1)), f(String.fromCharCode(113)), f(source[19]));
         out.push(f(''.concat()), f(new String('one')));
         for (var i = 0; i < 3; i++) out.push(f(['o', 'n', 'e'].join('')));
         out.join()"
    );
    let expected = "0,1,0,3,q,1,3,long,0,0,q,q,empty,0,1,1,1";
    check(&source, expected);
    check(&format!("[...[]]; {source}"), expected);
}

#[test]
fn declarations_in_clauses_keep_their_scope() {
    let source = "[...[]]; function f(v) { const seen = [];
            for (let i = 0; i < 2; i++) switch (v + i) {
            case 0: seen.push(() => x);
            case 1: let x = 'x' + i; seen.push(() => x); break;
            case 2: try { x } catch (e) { seen.push(() => e.name) } break;
            case 3: { let x = 'inner'; seen.push(() => x) }
            case 4: seen.push(() => typeof g); function g() {} }
            return seen.map((read) => read()).join('-') }
        [f(0), f(1), f(3)].join()";
    check(source, "x0-x0-x1,x0-ReferenceError,inner-function-function");
}

#[test]
fn jumps_leave_the_statement_they_name() {
    let source = "[...[]]; function f(limit) { let log = '';
        outer: for (let i = 0; i < limit; i++) {
            for (let j = 0; ; j++) { switch (j) {
                case 0: log += i; continue;
                case 1: if (i === 1) continue outer; break;
                case 2: log += 'b'; break;
                case 3: if (i === 3) break outer; else continue outer;
                case 4: log += 'never'; } log += '.'; } }
        block: { switch (limit) { case 5: case 6: case 7: case 8: break block; } log += '!'; }
        return log }
        [f(3), f(8)].join()";
    check(source, "0.b.12.b.!,0.b.12.b.3.b.");
}

#[test]
fn functions_that_pause_go_on_in_their_clause() {
    let source = "[...[]]; function* g(v) { switch (v) {
            case 'a': yield 1; case 'b': const got = yield 2; yield got; break;
            case yield 'test': yield 'matched'; break;
            case 'c': yield 3; case 'd': case 'e': case 'f': yield 4; return 5;
            default: yield 'default' } return 'end' }
        const run = (v, ...sent) => { const it = g(v), out = []; let step = it.next();
            while (!step.done) { out.push(step.value); step = it.next(sent.shift()) }
            return out.concat(step.value).join('') };
        [run('a', 0, 'got'), run('b', 'x'), run('c'), run('z', 'z'), run('y')].join()";
    check(
        source,
        "12gotend,2xend,test345,testmatchedend,testdefaultend",
    );
}

#[test]
fn a_table_compiled_before_rekey_finds_every_case_after_it() {
    let mut realm = crate::realm::Realm::new_for_preinit().expect("preinit realm");
    let mut host = crate::DefaultHost;
    let source = "function pick(v) { switch (v) {
        case 'alpha': return 1; case 'beta': return 2; case 'gamma': return 3;
        case 'delta': return 4; case 'epsilon': return 5;
        case 'a text longer than every short string': return 6;
        case 10: return 10; case 20: return 20; case 30: return 30;
        case 40: return 40; case 50: return 50; default: return 0 } }
        pick('alpha')";
    let first = realm
        .eval_value(source, &mut host)
        .expect("compile in preinit");
    assert_eq!(first.as_i32(), Some(1));
    realm.rekey();
    assert_ne!(crate::hash::seed(), 0);
    let check = "const values = ['alpha', 'beta', 'gamma', 'delta', 'epsilon',
            'a text longer than every short string', 10, 20, 30, 40, 50, 'other'];
        const expected = [1, 2, 3, 4, 5, 6, 10, 20, 30, 40, 50, 0];
        let missed = -1;
        for (let i = 0; i < values.length; i++) {
            if (pick(values[i]) !== expected[i]) missed = i;
        }
        missed";
    let missed = realm
        .eval_value(check, &mut host)
        .expect("lookups after rekey");
    assert_eq!(missed.as_i32(), Some(-1));
}

#[test]
fn a_constructor_can_choose_after_calling_its_parent() {
    let source = "class A {} class B extends A { field = 'f'; constructor(v) {
            if (v !== 'skip') super(); else { super(); this.skipped = 1 }
            switch (v) { case 'one': this.v = 1; break; case 'two': this.v = 2; break;
                case 'three': case 'skip': this.v = 3; break; default: this.v = this.field } } }
        ['one', 'two', 'three', 'skip', 'x'].map((v) => new B(v).v + new B(v).field).join()";
    check(source, "1f,2f,3f,3f,ff");
}

#[test]
fn a_table_is_one_instruction() {
    let source = "function f(v) { switch (v) {
        case 1: return 1; case 2: return 2; case 90: return 3; case 'a': return 4 } }";
    let used = ops(&body_named(source, "f"));
    assert_eq!(used[0], Opcode::Switch, "{used:?}");
    for op in [Opcode::StrictEq, Opcode::JmpIfTrue, Opcode::CmpJmp] {
        assert_eq!(count(&used, op), 0, "{used:?}");
    }
    let source = "function f(v, w) { switch (v) {
        case 1: return 1; case 'a': return 2; case w: return 3; case null: return 4 } }";
    let few = ops(&body_named(source, "f"));
    let tests = &few[1..5];
    let expected = [
        Opcode::CmpImmJmp,
        Opcode::CmpConstJmp,
        Opcode::CmpJmp,
        Opcode::CmpPrimJmp,
    ];
    assert_eq!(tests, expected, "{few:?}");
}

#[test]
fn a_very_long_list_of_cases_works() {
    // The second list needs two tables, since one cannot hold more than 32,768 cases. A value
    // from the end of it has to miss in the first table.
    for (cases, quote) in [(3_000, "'"), (33_000, "")] {
        let clauses: String = (0..cases)
            .map(|case| format!("case {quote}{case}{quote}:return {case};"))
            .collect();
        let last = cases - 1;
        let calls = [0, 1, 777, last, cases].map(|case| format!("f({quote}{case}{quote})"));
        let source = format!(
            "[...[]]; function f(v) {{ switch (v) {{ {clauses} }} return 'none' }} [{}].join()",
            calls.join(",")
        );
        let expected = format!("0,1,777,{last},none");
        assert_eq!(run_with(&source, false), Some(expected));
    }
}

#[test]
fn the_verifier_checks_tables() {
    let source = "function f(v) { switch (v) { case 1: case 2: case 'a': case 'b': return 1 } }";
    let good = body_named(source, "f");
    verify_chunk(&good).expect("table verifies");
    let at = good
        .code
        .iter()
        .position(|&word| decode_op(word) == Opcode::Switch)
        .expect("Switch");
    let slots = usize::from(decode_bx(good.code[at])) + 1;
    let first = good.code[at + 1] as usize;
    let damage: [&dyn Fn(&mut ChunkBody); 5] = [
        &|body| body.code[at] = encode_abx(Opcode::Switch, 200, slots as u16 - 1),
        &|body| body.code[at] = encode_abx(Opcode::Switch, 1, slots as u16 - 2),
        &|body| body.code[at + 1] = body.consts.len() as u32,
        &|body| body.code[at + 2 + slots] = encode_abx(Opcode::LoadSmi, 1, 0),
        &|body| body.consts[first] = Value::from_f64(f64::NAN),
    ];
    for (index, apply) in damage.iter().enumerate() {
        let mut bad = good.clone();
        apply(&mut bad);
        assert!(verify_chunk(&bad).is_err(), "damage {index}");
    }
    let restored = deserialize_chunk(&serialize_chunk(&good)).expect("restored");
    assert_eq!((restored.code, restored.consts), (good.code, good.consts));
}

/// Jumps to another jump go where that one goes. These two must not, when it goes back, because
/// they count no rounds: the loop would never notice that its budget is used up.
#[test]
fn a_loop_through_a_table_or_a_text_counts_its_rounds() {
    for body in [
        "switch (v) { case 1: continue; case 2: case 3: case 4: return 1 }",
        "switch (v) { case 'a': case 'b': case 'c': case 'd': return 1 }",
        "switch (typeof v) { case 'number': continue; case 'string': return 1 }",
        "if (v === 'a') return 1",
        "if (v !== 'a') continue; return 1",
    ] {
        for prefix in ["", "[...[]]; "] {
            let mut engine = Engine::new().expect("engine");
            engine.realm_mut().vm.reset_fuel(1_000);
            let source = format!("{prefix}function f(v) {{ while (true) {{ {body} }} }} f(1)");
            assert!(engine.eval_script(&source).is_err(), "{source}");
            assert_eq!(engine.realm().vm.fuel, 0, "{source}");
        }
    }
}

#[test]
fn tables_survive_collections() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let mut run = |source: &str| {
        let result = engine
            .eval_script(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
        result
    };
    run("globalThis.node = { type: 'Identifier' };
         globalThis.f = (n) => { switch (n.type) {
             case 'Literal': return 1; case 'Identifier': return 2;
             case 'Program': return 3; case 'Property': return 4 } return 0 };
         globalThis.g = (n) => { switch (n.type) {
             case 'Program': return 1; case 'Property': return 2;
             case 'Literal': return 3; case 'Identifier': return 4 } return 0 }; 0");
    assert_eq!(run("f(node)"), "2");
    let changed = "node.type = 'Prop' + 'erty'; [f(node), g(node)].join()";
    assert_eq!(run(changed), "4,2");
    let fresh = "[f({ type: 'Program' }), g({ type: 'Identifier' }), g({})].join()";
    assert_eq!(run(fresh), "3,4,0");
}

#[test]
fn typeof_switch_and_equality_match_v8() {
    let source = "\
        function swSmall(x) { \
          switch (typeof x) { \
            case 'object': return x === null ? 'null' : 'obj'; \
            case 'function': return 'fn'; \
            default: return 'other:' + typeof x; \
          } \
        } \
        function swDupAndMidDefault(x) { \
          let out = ''; \
          switch (typeof x) { \
            case 'number': out += 'n1'; break; \
            default: out += 'def'; break; \
            case 'number': out += 'n2'; break; \
            case 'string': out += 'str'; \
            case 'bogus': out += 'bogus'; break; \
            case 42: out += 'num42'; break; \
          } \
          return out; \
        } \
        let sideLog = []; \
        function tag(v) { sideLog.push(v); return v; } \
        function swNonLiteral(x) { \
          sideLog = []; \
          switch (typeof x) { \
            case 'number': return sideLog.join() + ':num'; \
            case tag('string'): return sideLog.join() + ':str'; \
            default: return sideLog.join() + ':def'; \
          } \
        } \
        function swUndeclared() { \
          switch (typeof neverDeclaredTypeofSwitchVar) { \
            case 'undefined': return 'u'; \
            case 'object': return 'o'; \
            default: return 'd'; \
          } \
        } \
        function swSideEffect() { \
          let n = 0; let r; \
          switch (typeof (++n)) { \
            case 'object': r = 'o'; break; \
            default: r = 'd'; break; \
          } \
          return r + n; \
        } \
        function swTdz() { \
          try { \
            switch (typeof innerLet) { \
              case 'undefined': return 'u'; \
              default: return 'd'; \
            } \
            let innerLet = 1; \
          } catch (e) { return e.name; } \
        } \
        function swWith() { \
          let x = 1; \
          with ({ x: 'hi' }) { \
            switch (typeof x) { \
              case 'string': return 's'; \
              case 'number': return 'n'; \
              default: return 'd'; \
            } \
          } \
        } \
        function swLarge(x) { \
          switch (typeof x) { \
            case 'undefined': return 'u'; \
            case 'object': return 'o'; \
            case 'function': return 'f'; \
            case 'boolean': return 'b'; \
            case 'number': return 'n'; \
            case 'string': return 's'; \
            default: return 'd'; \
          } \
        } \
        function sameType(a, b) { \
          if (typeof a != typeof b) return 'diff'; \
          if (typeof a == typeof b) return 'same'; \
          return 'bad'; \
        } \
        function sameTypeUndeclared() { \
          const a = typeof undefGlobalA == typeof undefGlobalB ? '1' : '0'; \
          const b = typeof undefGlobalA != typeof undefGlobalB ? '1' : '0'; \
          return a + b; \
        } \
        const sample = [undefined, null, true, 1, 'a', Symbol('s'), 1n, {}, () => {}]; \
        [sample.map(swSmall).join(), sample.map(swDupAndMidDefault).join(), \
          [swNonLiteral(1), swNonLiteral('a'), swNonLiteral({})].join(), \
          swUndeclared(), swSideEffect(), swTdz(), swWith(), \
          sample.map(swLarge).join(), \
          [sameType(1, 2), sameType(1, '1'), sameType(null, {}), \
            sameType(() => {}, {})].join(), \
          sameTypeUndeclared()].join('|')";
    check(
        source,
        "other:undefined,null,other:boolean,other:number,other:string,\
         other:symbol,other:bigint,obj,fn|\
         def,def,def,n1,strbogus,def,def,def,def|\
         :num,string:str,string:def|u|d1|ReferenceError|s|\
         u,o,b,n,s,d,d,o,f|same,diff,same,diff|10",
    );
    let small = body_named(source, "swSmall");
    let small_ops = ops(&small);
    assert!(has_typeof_switch(&small));
    assert!(!has_type_prim_jmp(&small));
    assert!(!small_ops.contains(&Opcode::CmpConstJmp));
    let dup = body_named(source, "swDupAndMidDefault");
    let dup_ops = ops(&dup);
    assert!(has_typeof_switch(&dup));
    assert!(!dup_ops.contains(&Opcode::CmpPrimJmp));
    assert!(!dup_ops.contains(&Opcode::Ext));
    let non_lit_ops = ops(&body_named(source, "swNonLiteral"));
    assert!(!non_lit_ops.contains(&Opcode::CmpPrimJmp));
    assert!(!non_lit_ops.contains(&Opcode::Switch));
    let undecl_ops = ops(&body_named(source, "swUndeclared"));
    assert!(!undecl_ops.contains(&Opcode::CmpPrimJmp));
    assert!(!undecl_ops.contains(&Opcode::Switch));
    let large = body_named(source, "swLarge");
    let large_ops = ops(&large);
    assert!(has_typeof_switch(&large));
    assert!(!large_ops.contains(&Opcode::CmpPrimJmp));
    assert!(!large_ops.contains(&Opcode::Ext));
    let same = body_named(source, "sameType");
    assert!(has_same_type_cmp(&same));
    assert!(!ops(&same).contains(&Opcode::Ext));
    let same_undef = body_named(source, "sameTypeUndeclared");
    assert!(!has_same_type_cmp(&same_undef));
    assert!(ops(&same_undef).contains(&Opcode::Ext));
}

#[test]
fn typeof_switch_table_and_same_type_edge_cases() {
    let source = "\
        function swOne(x) { \
          switch (typeof x) { case 'number': return 'n'; default: return 'd'; } \
        } \
        function swZero(x) { \
          switch (typeof x) { case 'bogus': return 'b'; default: return 'd'; } \
        } \
        function swAll(x) { \
          switch (typeof x) { \
            case 'undefined': return 'u'; case 'object': return 'o'; \
            case 'boolean': return 'b'; case 'number': return 'n'; \
            case 'string': return 's'; case 'symbol': return 'y'; \
            case 'bigint': return 'i'; case 'function': return 'f'; \
          } \
          return 'none'; \
        } \
        function swNoDefault(x) { \
          let out = 'miss'; \
          switch (typeof x) { \
            case 'number': out = 'n'; break; case 'string': out = 's'; break; \
          } \
          return out; \
        } \
        function sameAll(a, b) { \
          const eq = (typeof a == typeof b) ? 1 : 0; \
          const neq = (typeof a != typeof b) ? 1 : 0; \
          const seq = (typeof a === typeof b) ? 1 : 0; \
          const sneq = (typeof a !== typeof b) ? 1 : 0; \
          const neg = !(typeof a != typeof b) ? 1 : 0; \
          return '' + eq + neq + seq + sneq + neg; \
        } \
        function mutOrder() { \
          let x = 1; \
          const a = (typeof x == typeof (x = 'str')) ? 'same' : 'diff'; \
          let y = 'hi'; \
          const b = (typeof y === typeof (y = 'bye')) ? 'same' : 'diff'; \
          const log = []; \
          const f = (t, v) => { log.push(t); return v; }; \
          const c = (typeof f('l', 1.5) == typeof f('r', NaN)) ? 'same' : 'diff'; \
          let tdz = 'no'; \
          try { \
            if (typeof late == typeof f('skip', 1)) tdz = 'yes'; \
            let late = 1; \
          } catch (e) { tdz = e.name; } \
          return [a, x, b, c, log.join(','), tdz].join(':'); \
        } \
        function sameWith() { \
          let x = 1; let y = 'a'; \
          with ({ x: 'b' }) { return (typeof x == typeof y) ? 'same' : 'diff'; } \
        } \
        const revFn = Proxy.revocable(() => 1, {}); \
        revFn.revoke(); \
        const fnProxy = new Proxy(() => 1, {}); \
        const objProxy = new Proxy({}, {}); \
        const vals = [undefined, null, false, 0, -0, NaN, 1.5, 'a', Symbol(), 1n, \
          {}, () => {}, Math.max, fnProxy, objProxy, revFn.proxy]; \
        [vals.map(swAll).join(''), \
          [swOne(1), swOne('a'), swZero(1), swNoDefault(1), swNoDefault('a'), \
            swNoDefault(true)].join(','), \
          [sameAll(1, 2), sameAll(1, 1.5), sameAll(0, -0), sameAll(1, NaN), \
            sameAll(1, '1'), sameAll(null, {}), sameAll(null, undefined), \
            sameAll(() => {}, Math.max), sameAll(fnProxy, () => {}), \
            sameAll(objProxy, {}), sameAll(fnProxy, objProxy), \
            sameAll(revFn.proxy, Math.max), sameAll(1n, 2n), sameAll(1n, 1), \
            sameAll(Symbol('a'), Symbol('b')), sameAll(true, false)].join(','), \
          mutOrder(), sameWith()].join('|')";
    check(
        source,
        "uobnnnnsyiofffof|n,d,d,n,s,miss|\
         10101,10101,10101,10101,01010,10101,01010,10101,\
         10101,10101,01010,10101,10101,01010,10101,10101|\
         diff:str:same:same:l,r:ReferenceError|same",
    );
    let one_ops = ops(&body_named(source, "swOne"));
    assert!(one_ops.contains(&Opcode::CmpPrimJmp));
    assert!(!one_ops.contains(&Opcode::Switch));
    assert!(!one_ops.contains(&Opcode::Ext));
    let zero_ops = ops(&body_named(source, "swZero"));
    assert!(!zero_ops.contains(&Opcode::CmpPrimJmp));
    assert!(!zero_ops.contains(&Opcode::Switch));
    assert!(!zero_ops.contains(&Opcode::Ext));
    let all = body_named(source, "swAll");
    assert!(has_typeof_switch(&all));
    assert!(!ops(&all).contains(&Opcode::Ext));
    let same = body_named(source, "sameAll");
    assert!(has_same_type_cmp(&same));
    assert!(!has_ext_op(&same, ExtOp::TypeOf));
    assert!(!has_same_type_cmp(&body_named(source, "sameWith")));
}

#[test]
fn typeof_switch_and_same_type_verify_and_swap() {
    let source = "\
        function swAll(x) { \
          switch (typeof x) { \
            case 'undefined': return 0; case 'object': return 1; \
            case 'boolean': return 2; case 'number': return 3; \
            case 'string': return 4; case 'symbol': return 5; \
            case 'bigint': return 6; case 'function': return 7; \
          } \
        } \
        function same(a, b) { return typeof a == typeof b ? 1 : 0; }";
    let sw = body_named(source, "swAll");
    verify_chunk(&sw).expect("typeof switch verifies");
    let restored_sw = deserialize_chunk(&serialize_chunk(&sw)).expect("restore sw");
    assert_eq!(
        (restored_sw.code, restored_sw.consts),
        (sw.code.clone(), sw.consts.clone())
    );
    let at = sw
        .code
        .iter()
        .position(|&word| decode_op(word) == Opcode::Switch)
        .expect("Switch");
    let reg = decode_a(sw.code[at]);
    let damage: [&dyn Fn(&mut ChunkBody); 5] = [
        &|body| body.code[at] = encode_abx(Opcode::Switch, reg, 6),
        &|body| body.code[at] = encode_abx(Opcode::Switch, reg, 15),
        &|body| body.code[at + 2 + 7] = encode_abx(Opcode::LoadSmi, 0, 0),
        &|body| body.code[at + 2] = encode_sjx(Opcode::Jmp, -10),
        &|body| {
            let mut short = body.code[..at + 9].to_vec();
            short[at + 8] = encode_abx(Opcode::Return, 0, 0);
            body.code = short.into_boxed_slice();
        },
    ];
    for (index, apply) in damage.iter().enumerate() {
        let mut bad = sw.clone();
        apply(&mut bad);
        assert!(verify_chunk(&bad).is_err(), "typeof switch damage {index}");
    }
    let same = body_named(source, "same");
    verify_chunk(&same).expect("same type verifies");
    let restored_same = deserialize_chunk(&serialize_chunk(&same)).expect("restore same");
    assert_eq!(
        (restored_same.code, restored_same.consts),
        (same.code, same.consts)
    );
    for bad_header in [
        encode_abx(Opcode::CmpImmJmp, 0, 0),
        encode_abx(Opcode::CmpPrimJmp, 0, PRIM_TYPE),
    ] {
        let bad = ChunkBody {
            max_regs: 1,
            code: Box::from([
                bad_header,
                CompareTest::SameType.payload(true),
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        assert!(verify_chunk(&bad).is_err());
    }
}
