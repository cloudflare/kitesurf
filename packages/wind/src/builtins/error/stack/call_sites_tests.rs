// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Behavior of `Error.prepareStackTrace` and the CallSite objects it receives.

use alloc::string::String;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

#[test]
fn hook_is_read_on_first_stack_read() {
    let deleted = r#"
        Error.prepareStackTrace = function () { return 'hook'; };
        var e = new Error('m');
        delete Error.prepareStackTrace;
        e.stack.startsWith('Error: m\n    at ') + '|' + e.stack.indexOf('hook')
    "#;
    assert_eq!(eval(deleted), "true|-1");

    let late = r#"
        var calls = 0;
        var e = new Error('m');
        Error.prepareStackTrace = function () { calls++; return 'late'; };
        e.stack + '|' + calls
    "#;
    assert_eq!(eval(late), "late|1");
}

#[test]
fn hook_receives_the_error_and_call_sites_with_error_as_this() {
    let source = r#"
        var seen;
        Error.prepareStackTrace = function (error, sites) {
            seen = [
                this === Error,
                error instanceof Error,
                error.message,
                Array.isArray(sites),
                sites.length > 0,
                arguments.length
            ].join('|');
            return 'ok';
        };
        function make() { return new Error('m'); }
        var e = make();
        e.stack + '|' + seen
    "#;
    assert_eq!(eval(source), "ok|true|true|m|true|true|2");
}

#[test]
fn hook_return_value_is_stored_and_called_once_per_error() {
    let source = r#"
        var token = {};
        var calls = 0;
        Error.prepareStackTrace = function () { calls++; return token; };
        var e = new Error('m');
        var first = e.stack;
        var once = calls;
        var second = e.stack;
        var numeric = (Error.prepareStackTrace = function () { return 7; }, new Error('n').stack);
        [first === token, second === token, once, calls, numeric, typeof numeric].join('|')
    "#;
    assert_eq!(eval(source), "true|true|1|1|7|number");
}

#[test]
fn hook_throw_makes_the_stack_read_throw() {
    let source = r#"
        var token = {};
        Error.prepareStackTrace = function () { throw token; };
        var e = new Error('m');
        var caught;
        try { e.stack } catch (thrown) { caught = thrown; }
        caught === token
    "#;
    assert_eq!(eval(source), "true");
}

#[test]
fn non_callable_prepare_stack_trace_uses_normal_text() {
    let source = r#"
        var results = [];
        Error.prepareStackTrace = 5;
        results.push(new Error('a').stack.startsWith('Error: a\n    at '));
        Error.prepareStackTrace = undefined;
        results.push(new Error('b').stack.startsWith('Error: b\n    at '));
        delete Error.prepareStackTrace;
        results.push(new Error('c').stack.startsWith('Error: c\n    at '));
        results.join('|')
    "#;
    assert_eq!(eval(source), "true|true|true");
}

#[test]
fn only_error_prepare_stack_trace_counts() {
    let source = r#"
        class E2 extends Error {}
        E2.prepareStackTrace = function () { return 'sub'; };
        var e = new E2('m');
        e.stack.startsWith('Error: m\n    at ') + '|' + (e.stack === 'sub')
    "#;
    assert_eq!(eval(source), "true|false");
}

#[test]
fn reading_stack_while_hook_runs_gives_normal_text() {
    let source = r#"
        var other = new Error('o');
        var calls = 0;
        var inside;
        Error.prepareStackTrace = function (error) {
            calls++;
            inside = [
                error.stack.split('\n')[0],
                other.stack.startsWith('Error: o\n    at ')
            ].join('|');
            return 'hooked';
        };
        var e = new Error('m');
        e.stack + '|' + inside + '|' + calls
    "#;
    assert_eq!(eval(source), "hooked|Error: m|true|1");
}

#[test]
fn stack_trace_limit_limits_call_sites() {
    let source = r#"
        Error.prepareStackTrace = function (error, sites) { return sites.length; };
        function deep(n) { return n ? deep(n - 1) : new Error('m'); }
        Error.stackTraceLimit = 2;
        var two = deep(10).stack;
        Error.stackTraceLimit = 4;
        var four = deep(10).stack;
        two + '|' + four
    "#;
    assert_eq!(eval(source), "2|4");
}

#[test]
fn call_site_hidden_slots_are_not_visible() {
    let source = r#"
        var site;
        Error.prepareStackTrace = function (error, sites) { site = sites[0]; return 'ok'; };
        function inner() { return new Error('m'); }
        inner().stack;
        Object.getOwnPropertyNames(site).length + '|' + Object.getOwnPropertySymbols(site).length
    "#;
    assert_eq!(eval(source), "0|0");
}

#[test]
fn call_site_prototype_has_22_methods() {
    let source = r#"
        var site;
        Error.prepareStackTrace = function (error, sites) { site = sites[0]; return 'ok'; };
        new Error('m').stack;
        Object.getOwnPropertyNames(Object.getPrototypeOf(site)).length
    "#;
    assert_eq!(eval(source), "22");
}

#[test]
fn call_site_methods_report_their_frame() {
    let source = r#"
        var row;
        Error.prepareStackTrace = function (error, sites) {
            var s = sites[0];
            row = [
                String(s.getFunctionName()),
                String(s.getTypeName()),
                String(s.getMethodName()),
                String(s.getFileName()),
                String(s.getScriptNameOrSourceURL()),
                s.getLineNumber() > 0,
                s.getColumnNumber() > 0,
                s.getPosition() > 0,
                s.getEnclosingLineNumber() === s.getLineNumber(),
                s.getEnclosingColumnNumber() === s.getColumnNumber(),
                String(s.getEvalOrigin()),
                String(s.getThis()),
                String(s.getFunction()),
                String(s.getPromiseIndex()),
                JSON.stringify(s.getScriptHash()),
                s.isToplevel(),
                s.isEval(),
                s.isNative(),
                s.isAsync(),
                s.isPromiseAll(),
                s.isConstructor(),
                s.toString().startsWith('inner (<anonymous>:'),
                s.toString().endsWith(')')
            ].join(',');
            return 'ok';
        };
        function inner() { return new Error('m'); }
        inner().stack;
        row
    "#;
    let expected = "inner,null,null,undefined,undefined,true,true,true,true,true,\
                    undefined,undefined,undefined,null,\"\",true,false,false,false,false,\
                    false,true,true";
    assert_eq!(eval(source), expected);
}

#[test]
fn call_site_reports_constructor_frames() {
    let source = r#"
        var site;
        Error.prepareStackTrace = function (error, sites) { site = sites[0]; return 'ok'; };
        function K() { this.error = new Error('m'); }
        new K().error.stack;
        [
            site.getFunctionName(),
            site.isConstructor(),
            site.toString().startsWith('new K (<anonymous>:'),
            site.toString().endsWith(')')
        ].join('|')
    "#;
    assert_eq!(eval(source), "K|true|true|true");
}

#[test]
fn anonymous_call_site_to_string_has_no_parens() {
    let source = r#"
        var site;
        Error.prepareStackTrace = function (error, sites) { site = sites[0]; return 'ok'; };
        new Error('m').stack;
        [
            site.getFunctionName() === null,
            site.toString().startsWith('<anonymous>:'),
            site.toString().indexOf('(') === -1
        ].join('|')
    "#;
    assert_eq!(eval(source), "true|true|true");
}

#[test]
fn call_site_prototype_methods_are_plain_functions() {
    let source = r#"
        var site;
        Error.prepareStackTrace = function (error, sites) { site = sites[0]; return 'ok'; };
        new Error('m').stack;
        var proto = Object.getPrototypeOf(site);
        var names = Object.getOwnPropertyNames(proto).sort();
        var ok = names.every(function (name) {
            var d = Object.getOwnPropertyDescriptor(proto, name);
            return typeof d.value === 'function' && d.value.length === 0 &&
                d.value.name === name && d.enumerable === false &&
                d.writable === true && d.configurable === true;
        });
        names.join(',') + '|' + ok
    "#;
    let expected = "getColumnNumber,getEnclosingColumnNumber,getEnclosingLineNumber,\
                    getEvalOrigin,getFileName,getFunction,getFunctionName,getLineNumber,\
                    getMethodName,getPosition,getPromiseIndex,getScriptHash,\
                    getScriptNameOrSourceURL,getThis,getTypeName,isAsync,isConstructor,\
                    isEval,isNative,isPromiseAll,isToplevel,toString|true";
    assert_eq!(eval(source), expected);
}

#[test]
fn call_site_methods_require_a_call_site_receiver() {
    let source = r#"
        var site;
        Error.prepareStackTrace = function (error, sites) { site = sites[0]; return 'ok'; };
        new Error('m').stack;
        var proto = Object.getPrototypeOf(site);
        var names = Object.getOwnPropertyNames(proto);
        var wrong = names.filter(function (name) {
            try { proto[name].call({}); return false; }
            catch (e) {
                return e instanceof TypeError &&
                    e.message === 'CallSite method ' + name + ' expects CallSite as receiver';
            }
        });
        names.length + '|' + wrong.length
    "#;
    assert_eq!(eval(source), "22|22");
}

#[test]
fn call_site_reports_inferred_and_class_names() {
    let source = r#"(function () {
        function capture(fn) {
            try { fn(); } catch (e) { return e; }
            return null;
        }
        function frameText(err) {
            return String(err.stack).split('\n')[1].trim().slice(3);
        }
        var scenarios = [
            ['constF', function () { const f = () => { null.x }; f(); }],
            ['orAssign', function () { let f; f ??= () => { null.x }; f(); }],
            ['classField', function () {
                class C { f = () => { null.x }; }
                const fn = new C().f;
                fn();
            }],
            ['classCtor', function () {
                const X = class { constructor() { null.x } };
                new X();
            }],
            ['getter', function () {
                class C { get g() { null.x } }
                new C().g;
            }]
        ];
        var rows = [];
        for (var i = 0; i < scenarios.length; i++) {
            var name = scenarios[i][0];
            var make = scenarios[i][1];
            var text = frameText(capture(make));
            var err = capture(make);
            var info = '';
            var agrees = false;
            Error.prepareStackTrace = function (error, sites) {
                var s = sites[0];
                info = [String(s.getFunctionName()), s.isConstructor()].join(',');
                agrees = s.toString() === text;
                return 'ok';
            };
            String(err.stack);
            delete Error.prepareStackTrace;
            rows.push(name + '=' + info + ',' + agrees);
        }
        return rows.join(';');
    })()"#;
    let expected = "constF=f,false,true;orAssign=f,false,true;\
classField=f,false,true;classCtor=X,true,true;getter=get g,false,true";
    assert_eq!(eval(source), expected);

    let mut engine = crate::Engine::new().expect("engine");
    engine
        .eval_script(
            "var row = ''; const af = async () => { null.x }; var text = ''; \
             af().catch(function (e) { \
                 text = String(e.stack).split('\\n')[1].trim().slice(3); \
                 return af(); \
             }).catch(function (e) { \
                 Error.prepareStackTrace = function (error, sites) { \
                     var s = sites[0]; \
                     row = [String(s.getFunctionName()), s.isConstructor(), \
                         s.toString() === text].join(','); \
                     return 'ok'; \
                 }; \
                 String(e.stack); \
                 delete Error.prepareStackTrace; \
             }); 0",
        )
        .expect("async setup");
    assert_eq!(engine.eval_script("row").expect("row"), "af,false,true");
}
