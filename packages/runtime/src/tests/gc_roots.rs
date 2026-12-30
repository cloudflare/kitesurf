// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Host natives hold JS values in Rust locals and Vecs while they allocate or call page code.
//! Each page script forces a collection at that point and checks the values still work.

use wind::error::JsError;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::{NativeFnPtr, Vm};

use crate::WaveWindEngine;

fn gc_native(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let _ = vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

fn engine_with_gc() -> WaveWindEngine {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let vm = &mut engine.realm.vm;
    let atom = vm.intern("__gc");
    let func = vm.register_native(atom, gc_native as NativeFnPtr);
    vm.declare_global(atom, func, true);
    engine
}

fn load_engine(engine: &mut WaveWindEngine, body: &str) {
    let html = format!("<!doctype html><html><body>{body}</body></html>");
    let metrics = engine.load_page("https://example.test/", &html, &[], true, true);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
}

#[test]
fn once_listeners_both_run_when_the_first_collects() {
    let mut engine = engine_with_gc();
    load_engine(&mut engine, "<div id='t'></div>");
    let out = engine
        .eval_js(
            r#"(function(){
                var t = document.getElementById('t');
                var log = [];
                function second(e){ log.push('second:' + e.type); }
                t.addEventListener('x', function first(e){
                    log.push('first');
                    __gc();
                    var junk = [];
                    for (var i = 0; i < 64; i++) junk.push({ i: i }, [i]);
                }, { once: true });
                t.addEventListener('x', second, { once: true });
                t.dispatchEvent(new Event('x'));
                return log.join(',');
            })()"#,
        )
        .expect("eval");
    assert_eq!(out, "first,second:x");
}

#[test]
fn timers_keep_callbacks_and_arguments_across_a_collection() {
    let mut engine = engine_with_gc();
    load_engine(&mut engine, "");
    engine
        .eval_js(
            r#"(function(){
                window.__tlog = [];
                setTimeout(function(){
                    window.__tlog.push('a');
                    __gc();
                    var junk = [];
                    for (var i = 0; i < 64; i++) junk.push({ i: i }, [i]);
                }, 0);
                setTimeout(function(x, o){ window.__tlog.push('b:' + x + ':' + o.v); }, 0, 42, { v: 'z' });
                return 'ok';
            })()"#,
        )
        .expect("schedule");
    let out = engine.eval_js("window.__tlog.join(',')").expect("log");
    assert_eq!(out, "a,b:42:z");
}

#[test]
fn data_transfer_files_survive_a_collection_between_elements() {
    let mut engine = engine_with_gc();
    load_engine(&mut engine, "");
    let out = engine
        .eval_js(
            r#"(function(){
                var dt = new DataTransfer();
                dt.items.add(new File(['one'], 'one.txt'));
                dt.items.add(new File(['two'], 'two.txt'));
                var files = dt.files;
                __gc();
                var junk = [];
                for (var i = 0; i < 64; i++) junk.push({ i: i }, [i]);
                return files.length + ':' + files[0].name + ':' + files[1].name;
            })()"#,
        )
        .expect("eval");
    assert_eq!(out, "2:one.txt:two.txt");
}

#[test]
fn message_port_flush_keeps_queued_entries_across_a_collection() {
    let mut engine = engine_with_gc();
    load_engine(&mut engine, "");
    engine
        .eval_js(
            r#"(function(){
                window.__mlog = [];
                var channel = new MessageChannel();
                channel.port1.onmessage = function(e){
                    window.__mlog.push(e.data.v);
                    __gc();
                    var junk = [];
                    for (var i = 0; i < 64; i++) junk.push({ i: i }, [i]);
                };
                channel.port2.postMessage({ v: 7 });
                channel.port2.postMessage({ v: 8 });
                return 'ok';
            })()"#,
        )
        .expect("post");
    let out = engine.eval_js("window.__mlog.join(',')").expect("log");
    assert_eq!(out, "7,8");
}

#[test]
fn custom_element_upgrade_keeps_its_element_and_callbacks() {
    let mut engine = engine_with_gc();
    load_engine(&mut engine, "");
    engine
        .eval_js(
            r#"(function(){
                window.__celog = [];
                class MyEl extends HTMLElement {
                    static observedAttributes = ['data-x'];
                    constructor(){
                        super();
                        this.flag = 'ctor';
                        __gc();
                        var junk = [];
                        for (var i = 0; i < 32; i++) junk.push({ i: i }, [i]);
                    }
                    connectedCallback(){
                        window.__celog.push('conn:' + this.flag);
                        __gc();
                    }
                    attributeChangedCallback(name, oldValue, newValue){
                        window.__celog.push('attr:' + name + '=' + newValue);
                        __gc();
                    }
                }
                var el = document.createElement('my-el');
                el.setAttribute('data-x', '1');
                document.body.appendChild(el);
                customElements.define('my-el', MyEl);
                return 'ok';
            })()"#,
        )
        .expect("define");
    let out = engine.eval_js("window.__celog.join(',')").expect("log");
    assert_eq!(out, "attr:data-x=1,conn:ctor");
}

#[test]
fn mutation_observer_records_survive_a_collection_between_records() {
    let mut engine = engine_with_gc();
    load_engine(&mut engine, "");
    engine
        .eval_js(
            r#"(function(){
                window.__molog = [];
                var observer = new MutationObserver(function(records){
                    __gc();
                    var junk = [];
                    for (var i = 0; i < 64; i++) junk.push({ i: i }, [i]);
                    window.__molog.push(records.length + ':' + records.map(function(r){ return r.type; }).join('+'));
                });
                observer.observe(document.body, { childList: true, attributes: true, subtree: true });
                var d = document.createElement('div');
                document.body.appendChild(d);
                d.setAttribute('data-a', '1');
                d.setAttribute('data-b', '2');
                return 'ok';
            })()"#,
        )
        .expect("observe");
    let out = engine.eval_js("window.__molog.join(';')").expect("log");
    assert_eq!(out, "3:childList+attributes+attributes");
}

#[test]
fn resize_observer_entries_survive_a_collection_between_targets() {
    let mut engine = engine_with_gc();
    load_engine(&mut engine, "<div id='r1'></div><div id='r2'></div>");
    engine
        .eval_js(
            r#"(function(){
                window.__rolog = [];
                var observer = new ResizeObserver(function(entries){
                    __gc();
                    var junk = [];
                    for (var i = 0; i < 64; i++) junk.push({ i: i }, [i]);
                    window.__rolog.push(entries.length);
                });
                observer.observe(document.getElementById('r1'));
                observer.observe(document.getElementById('r2'));
                return 'ok';
            })()"#,
        )
        .expect("observe");
    let out = engine.eval_js("window.__rolog.join(',')").expect("log");
    assert_eq!(out, "2");
}

#[test]
fn canvas_gradient_and_pattern_values_survive_collections_across_engines() {
    let mut engine = engine_with_gc();
    load_engine(
        &mut engine,
        "<canvas id='c' width='10' height='10'></canvas>",
    );
    let out = engine
        .eval_js(
            r#"(function(){
                var ctx = document.getElementById('c').getContext('2d');
                ctx.fillStyle = ctx.createLinearGradient(0, 0, 10, 10);
                __gc();
                var junk = [];
                for (var i = 0; i < 64; i++) junk.push({ i: i }, [i]);
                var style = ctx.fillStyle;
                return (style && typeof style.addColorStop) + ':' + (ctx.createPattern(document.createElement('canvas'), 'repeat') ? 'p' : 'n');
            })()"#,
        )
        .expect("eval");
    assert_eq!(out, "function:p");
    let mut engine = engine_with_gc();
    load_engine(&mut engine, "<p>reset</p>");
    let after = engine.eval_js("1 + 1").expect("eval after reset");
    assert_eq!(after, "2");
}
