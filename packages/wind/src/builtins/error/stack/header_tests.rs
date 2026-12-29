// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The first line of a stack and the names of its scripts. All expected values come from V8.

use alloc::format;

use crate::eval_fresh;

fn first_lines(rows: &[(&str, &str)]) {
    for (body, expected) in rows {
        let source = format!("String((() => {{ {body} }})().stack).split('\\n')[0]");
        assert_eq!(eval_fresh(&source).expect(body), *expected, "{body}");
    }
}

#[test]
fn a_stack_shows_the_message_of_the_constructor_and_the_latest_name() {
    first_lines(&[
        (
            "const e = new Error(); e.message = 'b'; e.name = 'N'; return e",
            "N",
        ),
        (
            "const e = new Error('a'); e.message = 'b'; return e",
            "Error: a",
        ),
        (
            "const e = new Error('a'); delete e.message; return e",
            "Error: a",
        ),
        (
            "const e = new Error('a'); e.message = 'b'; Error.captureStackTrace(e); return e",
            "Error: a",
        ),
        (
            "const e = new Error('a'); e.stack; e.name = 'N'; return e",
            "Error: a",
        ),
        ("const e = new Error('a'); e.name = ''; return e", "a"),
        (
            "class A extends Error { get message() { return 'own' } } return new A",
            "Error",
        ),
        (
            "class A extends Error { constructor() { super('m'); this.name = 'A' } } return new A",
            "A: m",
        ),
        (
            "try { missing } catch (e) { e.name = 'N'; e.message = 'b'; return e }",
            "N: missing is not defined",
        ),
        (
            "const e = new AggregateError([], 'a'); e.message = 'b'; return e",
            "AggregateError: a",
        ),
    ]);
}

#[test]
fn a_captured_stack_of_another_object_shows_what_it_holds_at_the_first_read() {
    first_lines(&[(
        "const o = {}; Error.captureStackTrace(o); o.name = 'P'; o.message = 'Q'; return o",
        "P: Q",
    )]);
}

#[test]
fn thrown_errors_inherit_their_name() {
    let source = "try { null.x } catch (e) { [e.name, Object.hasOwn(e, 'name')].join() }";
    assert_eq!(eval_fresh(source).expect("name"), "TypeError,false");
}

#[test]
fn a_script_can_name_itself_near_its_end() {
    let run = |comment: &str| {
        let source = format!(
            "try {{ (0, eval)(\"throw new Error('z')\\n{comment}\") }} \
             catch (e) {{ e.stack.split('\\n')[1].trim() }}"
        );
        eval_fresh(&source).expect("stack")
    };
    assert_eq!(
        run("//# sourceURL=my-file.js\\n"),
        "at eval (my-file.js:1:7)"
    );
    assert_eq!(run("//@ sourceURL=old.js"), "at eval (old.js:1:7)");
    let made = "try { new Function(\"throw new Error('z')\\n//# sourceURL=made.js\")() } \
                catch (e) { e.stack.split('\\n')[1].includes('made.js:3:7') }";
    assert_eq!(eval_fresh(made).expect("made"), "true");
    assert!(!run("//# sourceURL=two words.js").contains("two"));
    assert!(!run("//# sourceMappingURL=a.map").contains("a.map"));
}

#[test]
fn the_header_keeps_lone_surrogates_in_its_message() {
    let source = r#"var e = new Error('\uD800');
        var line = String(e.stack).split('\n')[0];
        [line.length, line.charCodeAt(7)].join('|')"#;
    assert_eq!(eval_fresh(source).expect("lone surrogate"), "8|55296");
    assert_eq!(
        eval_fresh("String(new Error('abc').stack).split('\\n')[0]").expect("short"),
        "Error: abc"
    );
}
