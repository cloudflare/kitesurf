// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Page replacements of built-ins do not reach the runtime's native operations.

use crate::cdp::dispatch_cdp;
use crate::cdp::json::{Json, json_quote, parse_json};
use crate::WaveWindEngine;

fn call(engine: &mut WaveWindEngine, method: &str, params: &str) -> Json {
    parse_json(&dispatch_cdp(engine, method, params)).expect("valid response JSON")
}

fn evaluate(engine: &mut WaveWindEngine, expression: &str, await_promise: bool) -> Json {
    let params = format!(
        r#"{{"expression":{},"returnByValue":true,"awaitPromise":{await_promise}}}"#,
        json_quote(expression),
    );
    let reply = call(engine, "Runtime.evaluate", &params);
    let result = reply.get("result").expect("result envelope");
    assert!(
        result.get("exceptionDetails").is_none(),
        "evaluation threw: {result:?}"
    );
    let remote = result.get("result").expect("remote object");
    remote.get("value").expect("returnByValue value").clone()
}

fn number(value: Option<&Json>) -> Option<f64> {
    match value {
        Some(Json::Number(number)) => Some(*number),
        _ => None,
    }
}

const REPLACE: &str = r#"<!doctype html><html><body><script>
window.__calls = {};
function wrap(obj, key, label) {
  var orig = obj[key];
  obj[key] = function () {
    window.__calls[label] = (window.__calls[label] || 0) + 1;
    return orig.apply(this, arguments);
  };
}
wrap(JSON, "parse", "parse");
wrap(JSON, "stringify", "stringify");
var OrigPromise = Promise;
function TrapPromise(executor) {
  window.__calls.Promise = (window.__calls.Promise || 0) + 1;
  return new OrigPromise(executor);
}
TrapPromise.resolve = function (value) {
  window.__calls.PromiseResolve = (window.__calls.PromiseResolve || 0) + 1;
  return OrigPromise.resolve(value);
};
TrapPromise.reject = function (reason) {
  window.__calls.PromiseReject = (window.__calls.PromiseReject || 0) + 1;
  return OrigPromise.reject(reason);
};
TrapPromise.prototype = OrigPromise.prototype;
Promise = TrapPromise;
wrap(Array.prototype, "push", "push");
wrap(Object, "defineProperty", "defineProperty");
</script></body></html>"#;

const PAGE: &str = r#"<!doctype html><html><body><script>
window.__posted = null;
window.__cloned = structuredClone({ a: [1, 2] }).a[1];
window.__jsonPromise = new Response('{"r":1}').json();
var channel = new MessageChannel();
channel.port2.onmessage = function (event) { window.__posted = event.data.n; };
channel.port1.postMessage({ n: 1 });
</script></body></html>"#;

#[test]
fn page_replaced_builtins_stay_out_of_native_runtime_operations() {
    let mut engine = WaveWindEngine::new(800.0, 600.0).expect("engine");
    let metrics = engine.load_page("https://example.test/one", REPLACE, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
    let seed = r#"{"scripts":[],"history":{"entries":[{"url":"https://example.test/two","state":"{\"n\":2}"}],"index":0,"before":0,"after":0}}"#;
    let reply = call(&mut engine, "__ks.setInitScripts", seed);
    assert!(reply.get("error").is_none(), "setInitScripts failed");
    let metrics = engine.load_page("https://example.test/two", PAGE, &[], true, false);
    assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);

    let state = evaluate(&mut engine, "history.state", false);
    assert_eq!(number(state.get("n")), Some(2.0));
    let json = evaluate(&mut engine, "window.__jsonPromise", true);
    assert_eq!(number(json.get("r")), Some(1.0));
    let results = evaluate(
        &mut engine,
        "({posted: window.__posted, cloned: window.__cloned, calls: window.__calls})",
        false,
    );
    assert_eq!(number(results.get("posted")), Some(1.0));
    assert_eq!(number(results.get("cloned")), Some(2.0));
    assert_eq!(results.get("calls"), Some(&Json::Object(Vec::new())));

    // Negative control: the recorder does count a direct call to a replaced built-in.
    evaluate(&mut engine, "JSON.parse('1')", false);
    let calls = evaluate(&mut engine, "window.__calls", false);
    assert_eq!(number(calls.get("parse")), Some(1.0));
}
