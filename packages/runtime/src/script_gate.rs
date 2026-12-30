// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single synchronous document-policy gate for page code without a URL. Every site asks the
//! host through `rt_wasm_host_call` (`script_gate`) with the shared policy; no answer refuses.

use markup5ever::LocalName;
use wave_dom::NodeId;
use wind::host::HostHooks;
use wind::value::Value;
use wind::vm::Vm;

use crate::state::with_state;
use crate::traits::WaveElement;
use crate::web_apis::wasm_bridge::invoke_host_raw;

pub(crate) const HANDLER: &str = "handler";
pub(crate) const JAVASCRIPT_URL: &str = "javascript-url";
pub(crate) const INLINE_SCRIPT: &str = "inline-script";
pub(crate) const TIMER: &str = "timer";
pub(crate) const STYLE_ELEMENT: &str = "style-element";

/// Returns the refusal message from the document policy, or `None` when the code is allowed.
pub(crate) fn refusal(kind: &str, body: &str, nonce: Option<&str>) -> Option<String> {
    let nonce = nonce.map_or_else(|| "null".to_owned(), crate::cdp::json::json_quote);
    let req = format!(
        "{{\"op\":\"script_gate\",\"kind\":{},\"body\":{},\"nonce\":{}}}",
        crate::cdp::json::json_quote(kind),
        crate::cdp::json::json_quote(body),
        nonce
    );
    let Some(reply) = invoke_host_raw(&req, &mut []) else {
        #[cfg(target_arch = "wasm32")]
        return Some("Refused to execute script: the document gate is unavailable.".to_owned());
        #[cfg(not(target_arch = "wasm32"))]
        return None;
    };
    let Ok(parsed) = crate::cdp::json::parse_json(&reply) else {
        return Some(
            "Refused to execute script: the document gate reply is unreadable.".to_owned(),
        );
    };
    if parsed.get("allowed").and_then(|value| value.as_bool()) == Some(true) {
        return None;
    }
    let message = parsed
        .get("message")
        .and_then(|value| value.as_str())
        .unwrap_or("Refused to execute script by the document policy.");
    Some(message.to_owned())
}

pub(crate) fn allowed(kind: &str, body: &str, nonce: Option<&str>) -> bool {
    refusal(kind, body, nonce).is_none()
}

/// Compiles a handler attribute body only after the policy allows that same text.
pub(crate) fn compile_event_handler(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    body: &str,
) -> Option<Value> {
    if !allowed(HANDLER, body, None) {
        return None;
    }
    // The line break ends a `//` comment at the end of the body.
    let source = format!("(function(event){{{body}\n}})");
    vm.eval_source(&source, host).ok()
}

fn node_nonce(node: NodeId) -> Option<String> {
    with_state(|s| {
        s.page
            .get_attribute(node, &LocalName::from("nonce"))
            .map(|(_, value)| value.to_owned())
            .filter(|value| !value.is_empty())
    })
}

pub(crate) fn inline_script_allowed(node: NodeId, code: &str) -> bool {
    let nonce = node_nonce(node);
    allowed(INLINE_SCRIPT, code, nonce.as_deref())
}

pub(crate) fn style_element_allowed_on(
    page: &crate::traits::WavePage,
    node: NodeId,
    css: &str,
) -> bool {
    let nonce = page
        .get_attribute(node, &LocalName::from("nonce"))
        .map(|(_, value)| value.to_owned())
        .filter(|value| !value.is_empty());
    allowed(STYLE_ELEMENT, css, nonce.as_deref())
}
