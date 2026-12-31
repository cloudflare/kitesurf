// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests for in-place declared-name marks, zero-scope block ref filtering,
//! fused property chains, async/yield guards, and preparser mark rollback.

use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::AtomTable;
use crate::parser::ast::{FunctionAst, FunctionKind, LazyBits, Program};
use crate::parser::parse_script_with_lazy;

fn parse_lazy(source: &str, min_bytes: u32) -> Result<(Program, AtomTable), crate::error::JsError> {
    let mut atoms = AtomTable::new();
    let program = parse_script_with_lazy(source, &mut atoms, false, true, min_bytes)?;
    Ok((program, atoms))
}

fn forced_engine() -> crate::Engine {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    engine
}

fn sorted_free_names(program: &Program, atoms: &AtomTable, func: &FunctionAst) -> Vec<String> {
    let mut out: Vec<String> = program
        .arena
        .names(func.free_refs)
        .iter()
        .filter_map(|&a| atoms.resolve(a).map(str::to_owned))
        .collect();
    out.sort();
    out
}

fn fn_free_names<'a>(
    prog: &'a Program,
    atoms: &AtomTable,
    name: &str,
) -> (&'a FunctionAst, Vec<String>) {
    let func = prog
        .arena
        .functions
        .iter()
        .find(|f| f.name.and_then(|a| atoms.resolve(a)) == Some(name))
        .expect(name);
    (func, sorted_free_names(prog, atoms, func))
}

#[test]
fn in_place_decl_marks_and_zero_scope_blocks_match_full_parser_free_refs() {
    let src = r#"(function outer() {
      "use strict";
      let outerA = 10, outerB = 20, outerC = 30, outerShadow = 40;
      let sharedBefore = 5, switchDisc = 1, catchBefore = 7;
      function blockAndScope(p1, ...rest) {
        let unusedLocal = 999;
        let sum = p1 + rest.length + arguments.length + sharedBefore + catchBefore;
        {
          let sharedBefore = 2;
          const readLate = () => innerOnly;
          let innerOnly = 3;
          {
            let innerOnly = 4;
            sum += innerOnly;
          }
          function blockFn() { return outerA; }
          sum += sharedBefore + readLate() + blockFn();
        }
        for (let i = 0; i < 2; i++) {
          let step = i + outerB;
          sum += step;
        }
        for (var k = 0; k < 2; k++) {
          sum += k;
        }
        switch (switchDisc) {
          case 1:
            let switchDisc = 9;
            sum += switchDisc;
            break;
        }
        try {
          throw 11;
        } catch (catchErr) {
          const readErr = () => catchErr;
          sum += readErr();
        }
        try {
          throw 13;
        } catch (catchBefore) {
          sum += catchBefore;
        }
        class LocalC {
          static v = outerC;
          static { let s = 1; LocalC.v += s; }
          m() { return LocalC.v; }
        }
        function topFn() { return 2; }
        return sum + new LocalC().m() + topFn();
      }
      function defParamShadow(a = outerShadow, ...rest) {
        let outerShadow = 99;
        return a + rest.length + arguments.length + outerShadow;
      }
      function tdzRefs() {
        if (false) {
          for (let tdzLoop = tdzLoop; false; ) {}
          switch (0) { case tdzSw: let tdzSw = 1; }
        }
        return outerA;
      }
      return [blockAndScope(1, 2, 3), defParamShadow(undefined, 9), tdzRefs()].join(",");
    })()"#;
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    let expected_refs: [(&str, &[&str]); 3] = [
        (
            "blockAndScope",
            &[
                "catchBefore",
                "outerA",
                "outerB",
                "outerC",
                "sharedBefore",
                "switchDisc",
            ],
        ),
        ("defParamShadow", &["outerShadow"]),
        ("tdzRefs", &["outerA"]),
    ];
    for (name, expected) in expected_refs {
        let (_, full_refs) = fn_free_names(&full, &fa, name);
        let (pf, prep_refs) = fn_free_names(&prep, &pa, name);
        assert_eq!(full_refs, expected, "{name}");
        assert_eq!(prep_refs, expected, "{name}");
        assert!(pf.lazy.has(LazyBits::PREPARSED), "{name}");
        assert!(!pf.lazy.has(LazyBits::NO_REFS), "{name}");
    }
    assert_eq!(crate::eval_fresh(src).expect("eager"), "145,142,10");
    assert_eq!(
        forced_engine().eval_script(src).expect("lazy"),
        "145,142,10"
    );
}

#[test]
fn fused_dot_chain_and_async_ident_guards_match_full_parser_and_v8() {
    let src = r#"(function outer() {
      let async = { prop: 5 };
      let obj = { a: { b: 7 }, foob: 11, café: 13 };
      let holder = {
        a: { b: 17 },
        café: 19,
        run() {
          let f1 = async(x) => x + 1;
          async function f2() { return 2; }
          let v1 = this.a.b + this.café + obj.a.b + obj.foo\u0062 + obj.café + async.prop;
          let v2 = eval.call(null, "3");
          return [v1, v2, typeof f1, typeof f2].join(",");
        }
      };
      return holder.run();
    })()"#;
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    let expected = ["async", "eval", "obj"];
    let mut full_methods = full
        .arena
        .functions
        .iter()
        .filter(|f| f.kind == FunctionKind::Method);
    let ff = full_methods.next().expect("full method");
    assert!(full_methods.next().is_none());
    let mut prep_methods = prep
        .arena
        .functions
        .iter()
        .filter(|f| f.kind == FunctionKind::Method);
    let pf = prep_methods.next().expect("prep method");
    assert!(prep_methods.next().is_none());
    assert_eq!(sorted_free_names(&full, &fa, ff), expected);
    assert_eq!(sorted_free_names(&prep, &pa, pf), expected);
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    assert!(!pf.lazy.has(LazyBits::NO_REFS));
    assert_eq!(
        crate::eval_fresh(src).expect("eager"),
        "72,3,function,function"
    );
    assert_eq!(
        forced_engine().eval_script(src).expect("lazy"),
        "72,3,function,function"
    );
    for min in [0, 1] {
        assert!(parse_lazy("function f() { 'use strict'; return yield.foo; }", min).is_err());
        let err = parse_lazy("function f() { var x = 1; await 2; }", min).expect_err("await");
        assert_eq!(
            err.message.as_str(),
            "await is only valid in async functions and the top level bodies of modules"
        );
    }
}

#[test]
fn preparse_mark_restores_all_state_on_fallback() {
    let src = r#"(function outer() {
      let keep = 50, innerRef = 7;
      function withBail(o) {
        var a = 1;
        let b = keep;
        { let c = 2; a += c; }
        with (o) { a += innerRef; }
        return a + b + arguments.length;
      }
      function evalBail() {
        var v = 4;
        return eval("keep + v");
      }
      return [withBail({ innerRef: 9 }), evalBail()].join(",");
    })()"#;
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    for name in ["withBail", "evalBail"] {
        let (_, full_refs) = fn_free_names(&full, &fa, name);
        let (pf, prep_refs) = fn_free_names(&prep, &pa, name);
        assert_eq!(prep_refs, full_refs, "{name}");
        assert!(!pf.lazy.has(LazyBits::PREPARSED), "{name}");
    }
    assert_eq!(crate::eval_fresh(src).expect("eager"), "63,54");
    assert_eq!(forced_engine().eval_script(src).expect("lazy"), "63,54");
}
