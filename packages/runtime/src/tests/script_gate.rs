// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Every URL-less page code site asks the document gate; refusals stop execution.

use std::rc::Rc;

use crate::WaveWindEngine;
use crate::web_apis::wasm_bridge::TEST_HOST_RAW;

fn set_gate_hook(allow: impl Fn(&str) -> bool + 'static) {
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(move |req, _bin| {
            if allow(req) {
                Some("{\"ok\":true,\"allowed\":true}".to_owned())
            } else {
                Some(
                    "{\"ok\":true,\"allowed\":false,\"message\":\"Refused by test gate.\"}"
                        .to_owned(),
                )
            }
        }));
    });
}

fn clear_gate_hook() {
    TEST_HOST_RAW.with(|cell| *cell.borrow_mut() = None);
}

fn set_policy_hook() -> Rc<std::cell::RefCell<Vec<String>>> {
    let policies = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let seen = Rc::clone(&policies);
    set_gate_hook(move |req| {
        if req.contains("\"op\":\"policy\"") {
            seen.borrow_mut().push(req.to_owned());
            return true;
        }
        if req.contains("\"kind\":\"eval\"")
            || req.contains("\"kind\":\"function\"")
            || req.contains("\"kind\":\"timer\"")
        {
            return seen
                .borrow()
                .iter()
                .all(|policy| policy.contains("unsafe-eval"));
        }
        true
    });
    policies
}

fn engine_with(html: &str) -> WaveWindEngine {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let metrics = engine.load_page("https://example.test/", html, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    engine
}

#[test]
fn handler_attribute_is_refused_and_allowed() {
    set_gate_hook(|req| !req.contains("\"kind\":\"handler\""));
    let mut engine = engine_with(
        "<!doctype html><html><body><div id='b' onclick='window.__h=1'></div></body></html>",
    );
    let refused = engine
        .eval_js("document.getElementById('b').click(); String(window.__h)")
        .expect("click");
    assert_eq!(refused, "undefined");
    set_gate_hook(|_| true);
    let mut engine = engine_with(
        "<!doctype html><html><body><div id='b' onclick='window.__h=1'></div></body></html>",
    );
    let allowed = engine
        .eval_js("document.getElementById('b').click(); String(window.__h)")
        .expect("click");
    clear_gate_hook();
    assert_eq!(allowed, "1");
}

#[test]
fn a_comment_at_the_end_of_a_handler_does_not_hide_its_brace() {
    set_gate_hook(|_| true);
    let mut engine = engine_with(
        "<!doctype html><html><body><div id='b' onclick='window.__c=1 // note'></div></body></html>",
    );
    let out = engine
        .eval_js("document.getElementById('b').click(); String(window.__c)")
        .expect("click");
    clear_gate_hook();
    assert_eq!(out, "1");
}

#[test]
fn javascript_url_is_refused_and_allowed() {
    set_gate_hook(|req| !req.contains("\"kind\":\"javascript-url\""));
    let mut engine = engine_with(
        "<!doctype html><html><body><a id='a' href='javascript:window.__j=1'></a></body></html>",
    );
    let refused = engine
        .eval_js("document.getElementById('a').click(); String(window.__j)")
        .expect("click");
    assert_eq!(refused, "undefined");
    set_gate_hook(|_| true);
    let mut engine = engine_with(
        "<!doctype html><html><body><a id='a' href='javascript:window.__j=1'></a></body></html>",
    );
    let allowed = engine
        .eval_js("document.getElementById('a').click(); String(window.__j)")
        .expect("click");
    clear_gate_hook();
    assert_eq!(allowed, "1");
}

#[test]
fn string_timer_is_never_made_when_refused() {
    set_gate_hook(|req| !req.contains("\"kind\":\"timer\""));
    let mut engine = engine_with("<!doctype html><html><body></body></html>");
    let refused = engine
        .eval_js("setTimeout('window.__t=1', 0)")
        .expect("timer");
    assert_eq!(refused, "0");
    assert_eq!(
        engine.eval_js("String(window.__t)").expect("read"),
        "undefined"
    );
    set_gate_hook(|_| true);
    let allowed = engine
        .eval_js("setTimeout('window.__t=1', 0)")
        .expect("timer");
    assert_ne!(allowed, "0");
    assert_eq!(engine.eval_js("String(window.__t)").expect("read"), "1");
    clear_gate_hook();
}

#[test]
fn inline_scripts_are_refused_and_allowed() {
    set_gate_hook(|req| !req.contains("\"kind\":\"inline-script\""));
    let mut engine =
        engine_with("<!doctype html><html><body><script>window.__p=1;</script></body></html>");
    assert_eq!(
        engine.eval_js("String(window.__p)").expect("read"),
        "undefined"
    );
    let dynamic = engine
        .eval_js(
            "(function(){var s=document.createElement('script');s.textContent='window.__d=1';document.body.appendChild(s);return String(window.__d);})()",
        )
        .expect("dynamic");
    assert_eq!(dynamic, "undefined");
    let written = engine
        .eval_js(
            "(function(){document.open();document.write('<script>window.__w=1<\\/script>');document.close();return String(window.__w);})()",
        )
        .expect("write");
    assert_eq!(written, "undefined");
    set_gate_hook(|_| true);
    let mut engine =
        engine_with("<!doctype html><html><body><script>window.__p=1;</script></body></html>");
    let allowed = engine
        .eval_js(
            "(function(){var s=document.createElement('script');s.textContent='window.__d=1';document.body.appendChild(s);return String(window.__p)+String(window.__d);})()",
        )
        .expect("dynamic");
    clear_gate_hook();
    assert_eq!(allowed, "11");
}

#[test]
fn eval_and_function_constructors_are_refused_and_allowed() {
    set_gate_hook(|req| {
        !req.contains("\"kind\":\"eval\"") && !req.contains("\"kind\":\"function\"")
    });
    let mut engine = engine_with("<!doctype html><html><body></body></html>");
    let refused = engine.eval_js("eval('1+1')").expect_err("eval refused");
    assert!(refused.contains("EvalError"), "{refused}");
    assert!(refused.contains("Refused by test gate."), "{refused}");
    let non_string = engine.eval_js("String(eval(42))").expect("eval non-string");
    assert_eq!(non_string, "42");
    for constructor in ["(async()=>{})", "(()=>{})"] {
        let function = engine
            .eval_js(&format!("{constructor}.constructor('return 3')()"))
            .expect_err("function refused");
        assert!(function.contains("EvalError"), "{function}");
    }
    set_gate_hook(|_| true);
    let allowed = engine
        .eval_js(
            "eval('1+1') + ':' + (()=>{}).constructor('return 3')() + ':' + (function(){return 4})()",
        )
        .expect("allowed");
    clear_gate_hook();
    assert_eq!(allowed, "2:3:4");
}

#[test]
fn head_meta_attribute_changes_apply_their_policy() {
    let policies = set_policy_hook();
    let mut engine = engine_with(
        "<!doctype html><html><head><meta id='m' http-equiv='Content-Security-Policy' content=\"script-src 'unsafe-eval'\"></head><body></body></html>",
    );
    assert_eq!(engine.eval_js("eval('1+1')").expect("allowed"), "2");
    engine
        .eval_js(
            "(function(){document.getElementById('m').setAttribute('content',\"script-src 'none'\");return 'ok';})()",
        )
        .expect("change content");
    let refused = engine.eval_js("eval('1+1')").expect_err("refused");
    assert!(refused.contains("EvalError"), "{refused}");
    policies.borrow_mut().clear();
    let mut engine = engine_with(
        "<!doctype html><html><head><meta id='m' content=\"script-src 'none'\"></head><body></body></html>",
    );
    assert_eq!(engine.eval_js("eval('1+1')").expect("no equiv yet"), "2");
    engine
        .eval_js(
            "document.getElementById('m').setAttribute('http-equiv','Content-Security-Policy')",
        )
        .expect("set equiv");
    let refused = engine
        .eval_js("eval('1+1')")
        .expect_err("refused after equiv");
    clear_gate_hook();
    assert!(refused.contains("EvalError"), "{refused}");
}

#[test]
fn later_policy_without_unsafe_eval_refuses_eval_function_and_string_timers() {
    let _policies = set_policy_hook();
    let mut engine = engine_with("<!doctype html><html><head></head><body></body></html>");
    assert_eq!(engine.eval_js("eval('1+1')").expect("eval before"), "2");
    engine
        .eval_js(
            "(function(){var m=document.createElement('meta');m.setAttribute('http-equiv','Content-Security-Policy');m.setAttribute('content',\"script-src 'none'\");document.head.appendChild(m);return 'ok';})()",
        )
        .expect("meta insert");
    let eval = engine.eval_js("eval('1+1')").expect_err("eval refused");
    assert!(eval.contains("EvalError"), "{eval}");
    let function = engine
        .eval_js("(function(){return 1}).constructor('return 2')()")
        .expect_err("function refused");
    assert!(function.contains("EvalError"), "{function}");
    let timer = engine
        .eval_js("setTimeout('window.__later=1', 0)")
        .expect("timer");
    assert_eq!(timer, "0");
    assert_eq!(
        engine.eval_js("String(window.__later)").expect("read"),
        "undefined"
    );
    clear_gate_hook();
    let _policies = set_policy_hook();
    let mut engine = engine_with("<!doctype html><html><head></head><body></body></html>");
    engine
        .eval_js(
            "(function(){var m=document.createElement('meta');m.setAttribute('http-equiv','Content-Security-Policy');m.setAttribute('content',\"script-src 'unsafe-eval'\");document.head.appendChild(m);return 'ok';})()",
        )
        .expect("meta insert");
    assert_eq!(engine.eval_js("eval('1+1')").expect("eval allowed"), "2");
    assert_eq!(
        engine
            .eval_js("(function(){return 1}).constructor('return 2')()")
            .expect("function allowed"),
        "2"
    );
    let timer = engine
        .eval_js("setTimeout('window.__later=1', 0)")
        .expect("timer allowed");
    assert_ne!(timer, "0");
    assert_eq!(engine.eval_js("String(window.__later)").expect("read"), "1");
    clear_gate_hook();
}

#[test]
fn header_policy_hides_nonce_content_attribute() {
    TEST_HOST_RAW.with(|cell| {
        *cell.borrow_mut() = Some(Rc::new(|req: &str, _bin: &mut [u8]| {
            if req.contains("\"op\":\"nonce_hidden\"") {
                return Some("{\"ok\":true,\"hidden\":true}".to_owned());
            }
            Some("{\"ok\":true,\"allowed\":true}".to_owned())
        }));
    });
    let mut engine = engine_with(
        "<!doctype html><html><body><script id='s' nonce='abc'></script></body></html>",
    );
    let hidden = engine
        .eval_js(
            "(function(){var s=document.getElementById('s');return JSON.stringify([s.getAttribute('nonce'),s.nonce]);})()",
        )
        .expect("hidden");
    clear_gate_hook();
    assert_eq!(hidden, "[\"\",\"abc\"]");
    set_gate_hook(|_| true);
    let mut engine = engine_with(
        "<!doctype html><html><body><script id='s' nonce='abc'></script></body></html>",
    );
    let shown = engine
        .eval_js(
            "(function(){var s=document.getElementById('s');return JSON.stringify([s.getAttribute('nonce'),s.nonce]);})()",
        )
        .expect("shown");
    clear_gate_hook();
    assert_eq!(shown, "[\"abc\",\"abc\"]");
}

#[test]
fn handler_checks_the_same_text_it_compiles() {
    let seen = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let record = Rc::clone(&seen);
    set_gate_hook(move |req| {
        record.borrow_mut().push(req.to_owned());
        req.contains("window.__checked=1")
    });
    let mut engine = engine_with(
        "<!doctype html><html><body><div id='b' onclick='window.__checked=1'></div></body></html>",
    );
    let out = engine
        .eval_js(
            "(function(){var b=document.getElementById('b');b.setAttribute('onclick','window.__checked=1');b.setAttribute('onclick','window.__other=1');b.click();return String(window.__checked)+':'+String(window.__other);})()",
        )
        .expect("click");
    clear_gate_hook();
    assert_eq!(out, "1:undefined");
    assert!(
        seen.borrow()
            .iter()
            .any(|req| req.contains("window.__checked=1"))
    );
}
