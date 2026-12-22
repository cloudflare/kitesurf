// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A condition jumps without computing a value, and must decide the same as its value does.

use super::*;
use crate::compiler::bytecode::{Opcode, decode_op};

/// Records every operand that is evaluated, so that a condition cannot skip or repeat one.
const SETUP: &str = "const log = []; const v = (name, value) => { log.push(name); return value };
    const values = [0, 1, NaN, '', 'a', null, undefined, {}, -0, 2];";

const CONDITIONS: [&str; 22] = [
    "A && B",
    "A || B",
    "!A",
    "!!A",
    "!(A && B)",
    "!(A || B)",
    "!A && !B",
    "!A || B",
    "(A && B) || C",
    "(A || B) && C",
    "A && B && C",
    "A || B || C",
    "A ? B : C",
    "(A && B) || (!A && C)",
    "A ?? B",
    "(A ?? B) || C",
    "A === B",
    "A !== B",
    "!(A !== B) || C",
    "A < B && B <= C",
    "!(A < B) || !(B <= C)",
    "A !== 1 && !(A === 2) && !(A < 0)",
];

#[test]
fn conditions_decide_as_their_values_do() {
    for condition in CONDITIONS {
        let expr = condition
            .replace('A', "v('a', a)")
            .replace('B', "v('b', b)")
            .replace('C', "v('c', c)");
        // The compiler treats plain locals as operands, and calls as code that has to run.
        for (form, a, b) in [(expr.as_str(), "a", "b"), (condition, "A", "B")] {
            let source = format!(
                "[...[]]; {SETUP} let bad = [];
                 function byValue({a}, {b}, c, C = c) {{ const r = {form}; return r ? 1 : 2 }}
                 function byIf({a}, {b}, c, C = c) {{ if ({form}) return 1; else return 2 }}
                 function byLoop({a}, {b}, c, C = c) {{ while ({form}) return 1; return 2 }}
                 function byDo({a}, {b}, c, C = c) {{ let n = 0; do {{ if (n++) return 1 }} while ({form}); return 2 }}
                 function byArm({a}, {b}, c, C = c) {{ return ({form}) ? 1 : 2 }}
                 for (const x of values) for (const y of values) for (const z of [0, 1]) {{
                     const results = [byValue, byIf, byLoop, byDo, byArm].map((f) => {{
                         log.length = 0; const r = f(x, y, z); return r + log.join('')
                     }});
                     if (new Set(results).size !== 1) bad.push(String(x) + '/' + String(y) + '/' + z + ':' + results);
                 }}
                 bad.slice(0, 5).join(' ')"
            );
            let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
            assert_eq!(result, "", "{form}");
        }
    }
}

#[test]
fn conditions_leave_no_value_in_a_register() {
    let source = "[...[]]; function f(a, b, c) {
        if (a && b) return 1; if (!a || (b && !c)) return 2; if (a !== b) return 3; while (a) return 4 }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let mut words = Vec::new();
    for index in 1..=chunks.len() {
        let id = ChunkId::new(core::num::NonZeroU32::new(index as u32).expect("nonzero"));
        if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident())
            && atoms.resolve(body.name) == Some("f")
        {
            words.clone_from(&body.code);
        }
    }
    let mut pc = 0;
    while pc < words.len() {
        let op = decode_op(words[pc]);
        assert!(
            !matches!(op, Opcode::Mov | Opcode::Not | Opcode::Ext),
            "{op:?} at {pc}"
        );
        pc += instruction_words(words[pc]);
    }
}

#[test]
fn long_and_nested_conditions_compile() {
    let ands = vec!["a"; 400].join(" && ");
    let nots = "!".repeat(200);
    let nested = "(".repeat(100) + "a" + &" && b) || c".repeat(50) + &")".repeat(50);
    for (condition, expected) in [(ands, "yes"), (format!("{nots}a"), "yes"), (nested, "yes")] {
        let source =
            format!("[...[]]; const a = 1, b = 0, c = 1; if ({condition}) 'yes'; else 'no'");
        assert_eq!(crate::eval_fresh(&source).expect("eval"), expected);
    }
}
