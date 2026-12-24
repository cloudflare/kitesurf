// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

use crate::atom::{Atom, AtomTable};

struct Checked {
    close: usize,
    flags: SkipFlags,
    refs: Vec<String>,
}

fn scan(source: &str, outer: &[&str]) -> Option<Checked> {
    let mut atoms = AtomTable::new();
    let names: Vec<Atom> = outer.iter().map(|name| atoms.intern(name)).collect();
    let open = source.find('{')?;
    let result = skip_function_body(source, open, &names, &mut atoms)?;
    let refs = result
        .outer_refs
        .iter()
        .filter_map(|&atom| atoms.resolve(atom).map(str::to_owned))
        .collect();
    Some(Checked {
        close: result.close_brace,
        flags: result.flags,
        refs,
    })
}

fn flags(source: &str) -> SkipFlags {
    scan(source, &[]).expect(source).flags
}

fn invoked(source: &str) -> bool {
    let close = source.find('}').expect("brace") + 1;
    is_immediately_invoked(source, close)
}

#[test]
fn skips_nested_braces_comments_strings_and_templates() {
    let cases = [
        "function f(){ let a = { b: 1 }; return a; }",
        "function f(){ // }\n /* } */ return 1; }",
        "function f(){ /* é } */ return 'é'; }",
        "function f(){ return \"}\"; }",
        "function f(){ return '}'; }",
        r#"function f(){ return `a ${ { b: 1 } } } c`; }"#,
        r#"function f(){ return `x ${ `y ${ { z: 2 } }` } w`; }"#,
    ];
    for source in cases {
        let checked = scan(source, &[]).expect(source);
        assert_eq!(checked.close, source.len() - 1, "source {source}");
        assert_eq!(checked.flags, SkipFlags::default(), "source {source}");
    }
}

#[test]
fn handles_regex_literals_and_division() {
    let cases = [
        "function f(){ return /}/.test(x); }",
        "function f(){ return /[}]/.test(x); }",
        r"function f(){ return /\}/.test(x); }",
        "function f(){ return a / b; }",
        "function f(){ return a / b / c; }",
        "function f(){ if (a) /}/.test(b); }",
        "function f(){ for (;;) /[}]/.test(a); }",
    ];
    for source in cases {
        let checked = scan(source, &[]).expect(source);
        assert_eq!(checked.close, source.len() - 1, "source {source}");
    }
}

#[test]
fn captures_outer_names_in_order_without_duplicates() {
    let source = "function f(){ return gamma + alpha + beta + alpha; }";
    let checked = scan(source, &["alpha", "beta", "missing"]).expect("scan");
    assert_eq!(checked.refs, vec!["alpha", "beta"]);

    let source = "function f(){ return gamma + alpha + gamma; }";
    let checked = scan(source, &["gamma", "alpha"]).expect("scan");
    assert_eq!(checked.refs, vec!["gamma", "alpha"]);
}

#[test]
fn does_not_intern_identifiers_while_skipping() {
    let mut atoms = AtomTable::new();
    let alpha = atoms.intern("alpha");
    let before = atoms.live_len();
    let source = "function f(){ return alpha + beta + gamma; }";
    let open = source.find('{').expect("brace");
    let result = skip_function_body(source, open, &[alpha], &mut atoms).expect("scan");
    assert_eq!(result.outer_refs.as_slice(), &[alpha]);
    assert_eq!(atoms.live_len(), before);
}

#[test]
fn detects_dynamic_and_special_flags() {
    let direct = flags("function f(){ eval('1') }");
    assert!(direct.has(SkipFlags::DIRECT_EVAL));
    let indirect = flags("function f(){ obj.eval('1') }");
    assert!(!indirect.has(SkipFlags::DIRECT_EVAL));
    let optional = flags("function f(){ obj?.eval('1') }");
    assert!(!optional.has(SkipFlags::DIRECT_EVAL));
    let spaced = flags("function f(){ eval /* c */ ('1') }");
    assert!(spaced.has(SkipFlags::DIRECT_EVAL));
    let with = flags("function f(o){ with (o) { x } }");
    assert!(with.has(SkipFlags::WITH));
    let with_method = flags("function f(o){ return o.with(1) }");
    assert!(!with_method.has(SkipFlags::WITH));
    let args = flags("function f(){ return arguments[0] }");
    assert!(args.has(SkipFlags::ARGUMENTS));
    let sup = flags("function f(){ return super.x }");
    assert!(sup.has(SkipFlags::SUPER));
    let target = flags("function f(){ return new.target }");
    assert!(target.has(SkipFlags::NEW_TARGET));
    let new_obj = flags("function f(){ return new Foo() }");
    assert!(!new_obj.has(SkipFlags::NEW_TARGET));
}

#[test]
fn template_expressions_record_refs_and_flags() {
    let source = r#"function f(){ return `${alpha} ${eval('1')}`; }"#;
    let checked = scan(source, &["alpha"]).expect("scan");
    assert_eq!(checked.refs, vec!["alpha"]);
    assert!(checked.flags.has(SkipFlags::DIRECT_EVAL));
}

#[test]
fn bails_conservatively_on_ambiguous_input() {
    let cases = [
        "function f(){ if (a) {} /}/.test(b); }",
        "function f(){ return { a: 1 } / 2; }",
        r#"function f(){ return "abc }"#,
        r#"function f(){ return 'abc }"#,
        "function f(){ /* }",
        r#"function f(){ return `abc }"#,
        r"function f(){ return \u0061; }",
        "function f(){ return aé; }",
        "function f(){ if (a) { }",
    ];
    for source in cases {
        assert!(scan(source, &[]).is_none(), "source {source}");
    }
}

#[test]
fn immediate_call_shapes_and_negatives() {
    for source in [
        "function(){}()",
        "function(){}.call(null)",
        "function(){}.apply(null, [])",
        "function(){}.bind(null)()",
        "(function(){})()",
        "(0, function(){})()",
        "(function(){}).call(null)",
        "function(){} /* c */ ()",
        "function(){} // c\n()",
    ] {
        assert!(invoked(source), "source {source}");
    }
    for source in [
        "function f(){}; f();",
        "const f = function(){}; return f;",
        "function(){}",
        "function(){}.callback()",
    ] {
        assert!(!invoked(source), "source {source}");
    }
}

#[test]
fn rejects_non_brace_start() {
    let mut atoms = AtomTable::new();
    let source = "function f(){ return 1; }";
    assert!(skip_function_body(source, 0, &[], &mut atoms).is_none());
    let open = source.find('{').expect("brace");
    assert!(skip_function_body(source, open, &[], &mut atoms).is_some());
}
