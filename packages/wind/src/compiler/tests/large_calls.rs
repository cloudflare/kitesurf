// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Call forms crossing the 255-register window fall back to array arguments.

const COUNTS: [usize; 7] = [3, 252, 253, 254, 255, 256, 260];

fn args(count: usize) -> String {
    (0..count)
        .map(|index| index.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn check(source: &str, expected: &str) {
    assert_eq!(super::eval_both(source), expected, "{source}");
}

#[test]
fn plain_and_dynamic_calls_cover_register_window() {
    for count in COUNTS {
        let n = args(count);
        let expected = count.to_string();
        check(
            &format!("(function(){{function f(){{return arguments.length}} return f({n})}})()"),
            &expected,
        );
        check(
            &format!(
                "(function(){{function f(){{return arguments.length}} return f(...[], {n})}})()"
            ),
            &expected,
        );
        check(
            &format!(
                "(function(){{var o={{m:function(){{return (this===o?'o':'x')+arguments.length}}}}; \
                 with(o){{return m({n})}}}})()"
            ),
            &format!("o{count}"),
        );
        check(
            &format!(
                "(function(){{var o={{m:function(){{return (this===o?'o':'x')+arguments.length}}}}; \
                 with(o){{return m(...[], {n})}}}})()"
            ),
            &format!("o{count}"),
        );
        check(
            &format!(
                "globalThis.f=(...a)=>[a.length];globalThis.show=x=>x.join(); \
                 function run(){{return eval('show([...f({n})])')}}run()"
            ),
            &expected,
        );
    }
}

#[test]
fn method_and_computed_calls_cover_register_window() {
    for count in COUNTS {
        let n = args(count);
        let expected = format!("o{count}");
        for call in ["o.m", "o[k]"] {
            check(
                &format!(
                    "(function(){{var k='m',o={{m:function(){{return (this===o?'o':'x')+arguments.length}}}}; \
                     return {call}({n})}})()"
                ),
                &expected,
            );
            check(
                &format!(
                    "(function(){{var k='m',o={{m:function(){{return (this===o?'o':'x')+arguments.length}}}}; \
                     return {call}(...[], {n})}})()"
                ),
                &expected,
            );
        }
        let expected = count.to_string();
        check(
            &format!(
                "(function(){{class C{{#m(){{return arguments.length}} r(){{return this.#m({n})}}}} \
                 return new C().r()}})()"
            ),
            &expected,
        );
        check(
            &format!(
                "(function(){{class C{{#m(){{return arguments.length}} r(){{return this.#m(...[], {n})}}}} \
                 return new C().r()}})()"
            ),
            &expected,
        );
    }
}

#[test]
fn super_method_calls_cover_register_window() {
    for count in COUNTS {
        let n = args(count);
        let expected = (count * 2).to_string();
        check(
            &format!(
                "(function(){{var k='k';class A{{m(){{return arguments.length}}k(){{return arguments.length}}}} \
                 class B extends A{{r(){{return super.m({n}) + super[k]({n})}}}}return new B().r()}})()"
            ),
            &expected,
        );
        check(
            &format!(
                "(function(){{var k='k';class A{{m(){{return arguments.length}}k(){{return arguments.length}}}} \
                 class B extends A{{r(){{return super.m(...[], {n}) + super[k](...[], {n})}}}} \
                 return new B().r()}})()"
            ),
            &expected,
        );
    }
}

#[test]
fn optional_calls_cover_register_window() {
    for count in COUNTS {
        let n = args(count);
        let expected = count.to_string();
        check(
            &format!("(function(){{function f(){{return arguments.length}} return f?.({n})}})()"),
            &expected,
        );
        check(
            &format!(
                "(function(){{function f(){{return arguments.length}} return f?.(...[], {n})}})()"
            ),
            &expected,
        );
        let expected = format!("o{count}");
        check(
            &format!(
                "(function(){{var o={{m:function(){{return (this===o?'o':'x')+arguments.length}}}}; \
                 return o.m?.({n})}})()"
            ),
            &expected,
        );
        check(
            &format!(
                "(function(){{var o={{m:function(){{return (this===o?'o':'x')+arguments.length}}}}; \
                 return o.m?.(...[], {n})}})()"
            ),
            &expected,
        );
    }
}

#[test]
fn construct_calls_cover_register_window() {
    for count in COUNTS {
        let n = args(count);
        let expected = count.to_string();
        check(
            &format!(
                "(function(){{function C(){{this.n=arguments.length}} return new C({n}).n}})()"
            ),
            &expected,
        );
        check(
            &format!(
                "(function(){{function C(){{this.n=arguments.length}} return (new C(...[], {n})).n}})()"
            ),
            &expected,
        );
        check(
            &format!(
                "(function(){{function C(){{this.n=arguments.length}} var o={{C:C}}; \
                 with(o){{return new C({n}).n}}}})()"
            ),
            &expected,
        );
        check(
            &format!(
                "(function(){{function C(){{this.n=arguments.length}} var o={{C:C}}; \
                 with(o){{return (new C(...[], {n})).n}}}})()"
            ),
            &expected,
        );
        check(
            &format!(
                "(function(){{class A{{constructor(){{this.n=arguments.length}}}} \
                 class B extends A{{constructor(){{super({n})}}}}return new B().n}})()"
            ),
            &expected,
        );
        check(
            &format!(
                "(function(){{class A{{constructor(){{this.n=arguments.length}}}} \
                 class B extends A{{constructor(){{super(...[], {n})}}}}return new B().n}})()"
            ),
            &expected,
        );
    }
}

#[test]
fn tagged_templates_cover_register_window() {
    for count in COUNTS {
        let values = "${0}".repeat(count);
        let source = format!(
            "(function(){{function tag(s){{return arguments.length - 1}} return tag`{values}`}})()"
        );
        check(&source, &count.to_string());
    }
}
