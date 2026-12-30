// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Iframe sandbox flags are installed at document start and checked by the native APIs.

use crate::WaveWindEngine;
use crate::state::SandboxFlags;

fn load(engine: &mut WaveWindEngine, flags: SandboxFlags, body: &str) {
    let html = format!("<!doctype html><html><body>{body}</body></html>");
    let metrics =
        engine.load_page_with_sandbox("https://example.test/", &html, &[], true, false, flags);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
}

fn engine_with(flags: SandboxFlags, body: &str) -> WaveWindEngine {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    load(&mut engine, flags, body);
    engine
}

fn eval(engine: &mut WaveWindEngine, source: &str) -> String {
    engine.eval_js(source).expect("eval")
}

#[test]
fn scripts_flag_gates_script_execution() {
    let body = "<script>document.title = 'ran';</script>";
    let mut blocked = engine_with(
        SandboxFlags {
            scripts: false,
            ..SandboxFlags::ALL
        },
        body,
    );
    let title = eval(&mut blocked, "document.title");
    assert_ne!(title, "ran");
    let mut allowed = engine_with(SandboxFlags::ALL, body);
    assert_eq!(eval(&mut allowed, "document.title"), "ran");
}

#[test]
fn same_origin_flag_gates_storage_and_cookies() {
    let mut blocked = engine_with(
        SandboxFlags {
            same_origin: false,
            ..SandboxFlags::ALL
        },
        "",
    );
    let out = eval(
        &mut blocked,
        r#"(function(){var out=[];function probe(label,fn){try{fn();out.push(label+":ok");}catch(e){out.push(label+":"+e.name);}}
probe("local",function(){window.localStorage;});
probe("session",function(){window.sessionStorage;});
probe("cookieGet",function(){return document.cookie;});
probe("cookieSet",function(){document.cookie="a=1";});
return out.join("|");})()"#,
    );
    assert_eq!(
        out,
        "local:SecurityError|session:SecurityError|cookieGet:SecurityError|cookieSet:SecurityError"
    );
    let mut allowed = engine_with(SandboxFlags::ALL, "");
    let out = eval(
        &mut allowed,
        r#"(function(){localStorage.setItem("k","v");document.cookie="a=1";
return localStorage.getItem("k")+"|"+sessionStorage.length+"|"+document.cookie;})()"#,
    );
    assert_eq!(out, "v|0|a=1");
}

#[test]
fn hostile_page_cannot_reach_storage_without_same_origin() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    load(
        &mut engine,
        SandboxFlags::ALL,
        "<script>localStorage.setItem('k','v');window.__savedStorage=localStorage;</script>",
    );
    load(
        &mut engine,
        SandboxFlags {
            same_origin: false,
            ..SandboxFlags::ALL
        },
        "",
    );
    let out = eval(
        &mut engine,
        r#"(function(){var out=[];function probe(label,fn){try{var v=fn();out.push(label+":"+(v===undefined?"undefined":v===null?"null":typeof v));}catch(e){out.push(label+":"+e.name);}}
var desc=Object.getOwnPropertyDescriptor(window,"localStorage");
var pdesc=Object.getOwnPropertyDescriptor(Window.prototype,"localStorage");
probe("direct",function(){return window.localStorage;});
probe("delete",function(){delete window.localStorage;return window.localStorage;});
probe("globalGetter",function(){return desc&&desc.get?desc.get.call(window):undefined;});
probe("protoGetter",function(){return pdesc&&pdesc.get?pdesc.get.call(window):undefined;});
probe("savedGetter",function(){var g=desc&&desc.get;return g?g.call(window):undefined;});
probe("savedProxy",function(){return window.__savedStorage.getItem("k");});
window.sandbox={sameOrigin:true};
probe("afterWrite",function(){return window.localStorage;});
return out.join("|");})()"#,
    );
    for part in out.split('|') {
        assert!(
            part.ends_with(":SecurityError")
                || part.ends_with(":TypeError")
                || part.ends_with(":undefined")
                || part.ends_with(":null"),
            "storage leaked: {part}"
        );
    }
    assert!(out.contains("direct:SecurityError"), "out: {out}");
    assert!(out.contains("protoGetter:SecurityError"), "out: {out}");
    assert!(out.contains("afterWrite:SecurityError"), "out: {out}");
}

#[test]
fn forms_flag_blocks_submit_and_request_submit() {
    let body = r#"<form id="f" action="https://example.test/sub" target="fr"><button>go</button></form><iframe id="fr" name="fr"></iframe>"#;
    let mut blocked = engine_with(
        SandboxFlags {
            forms: false,
            ..SandboxFlags::ALL
        },
        body,
    );
    let out = eval(
        &mut blocked,
        r#"(function(){var f=document.getElementById("f");var ev=0;
f.addEventListener("submit",function(e){ev++;e.preventDefault();});
f.requestSubmit();f.submit();
return ev+"|"+document.getElementById("fr").contentWindow.location.href;})()"#,
    );
    assert_eq!(out, "0|about:blank");
    let mut allowed = engine_with(SandboxFlags::ALL, body);
    let events = eval(
        &mut allowed,
        r#"(function(){var f=document.getElementById("f");var ev=0;
f.addEventListener("submit",function(e){ev++;e.preventDefault();});
f.requestSubmit();return String(ev);})()"#,
    );
    assert_eq!(events, "1");
    eval(&mut allowed, "document.getElementById('f').submit(); 'ok'");
    let href = eval(
        &mut allowed,
        "document.getElementById('fr').contentWindow.location.href",
    );
    assert_eq!(href, "https://example.test/sub");
}

#[test]
fn popups_and_modals_flags_gate_window_open_and_dialogs() {
    let blocked_flags = SandboxFlags {
        popups: false,
        modals: false,
        ..SandboxFlags::ALL
    };
    let script = r#"(function(){var o=window.open("about:blank");
return (o===null?"null":"window")+"|"+String(confirm("x"))+"|"+String(prompt("y"))+"|"+String(alert("z"));})()"#;
    let mut blocked = engine_with(blocked_flags, "");
    assert_eq!(eval(&mut blocked, script), "null|false|null|undefined");
    let mut allowed = engine_with(SandboxFlags::ALL, "");
    assert_eq!(eval(&mut allowed, script), "window|false|null|undefined");
}

#[test]
fn top_navigation_flag_gates_non_self_location_and_allows_self() {
    let flags = SandboxFlags {
        top_navigation: false,
        ..SandboxFlags::ALL
    };
    let mut blocked = engine_with(flags, "");
    let out = eval(
        &mut blocked,
        r#"(function(){location="https://example.test/self";var d=Object.getOwnPropertyDescriptor(Location.prototype,"href");
try{d.set.call({},"https://example.test/top");return "no";}catch(e){return location.href+"|"+e.name;}})()"#,
    );
    assert_eq!(out, "https://example.test/self|SecurityError");
    let mut allowed = engine_with(SandboxFlags::ALL, "");
    let out = eval(
        &mut allowed,
        r#"(function(){var d=Object.getOwnPropertyDescriptor(Location.prototype,"href");
d.set.call({},"https://example.test/top");return location.href;})()"#,
    );
    assert_eq!(out, "https://example.test/top");
}
