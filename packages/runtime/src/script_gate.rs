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

use crate::state::{with_state, with_state_mut};
use crate::traits::{WaveDocument, WaveElement, WaveNode};
use crate::web_apis::wasm_bridge::invoke_host_raw;

pub(crate) const HANDLER: &str = "handler";
pub(crate) const JAVASCRIPT_URL: &str = "javascript-url";
pub(crate) const INLINE_SCRIPT: &str = "inline-script";
pub(crate) const TIMER: &str = "timer";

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
        s.node_nonces.get(&node.raw()).cloned().or_else(|| {
            s.page
                .get_attribute(node, &LocalName::from("nonce"))
                .map(|(_, value)| value.to_owned())
        })
    })
    .filter(|value| !value.is_empty())
}

/// Appends the policy of a `<meta http-equiv=Content-Security-Policy>` in the document head.
pub(crate) fn note_meta_policy(node: NodeId) {
    let content = with_state_mut(|s| {
        if !s.page.namespace(node).is_some_and(|ns| ns.is_html())
            || s.page.local_name(node).map(|name| name.as_ref()) != Some("meta")
            || s.page.parent_node(node) != s.page.head_element()
        {
            return None;
        }
        let equiv = s
            .page
            .get_attribute(node, &LocalName::from("http-equiv"))
            .is_some_and(|(_, value)| value.trim().eq_ignore_ascii_case("content-security-policy"));
        if !equiv {
            return None;
        }
        let content = s
            .page
            .get_attribute(node, &LocalName::from("content"))
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| !value.is_empty())?;
        if s.applied_meta_policies.get(&node.raw()) == Some(&content) {
            return None;
        }
        s.applied_meta_policies.insert(node.raw(), content.clone());
        Some(content)
    });
    if let Some(content) = content {
        let req = format!(
            "{{\"op\":\"policy\",\"content\":{}}}",
            crate::cdp::json::json_quote(&content)
        );
        let _ = invoke_host_raw(&req, &mut []);
    }
}

/// Applies a head meta policy after its content or http-equiv attribute changes.
pub(crate) fn note_meta_attribute_change(node: NodeId, attr: &str) {
    if attr.eq_ignore_ascii_case("content") || attr.eq_ignore_ascii_case("http-equiv") {
        note_meta_policy(node);
    }
}

/// Applies head meta policies of a freshly parsed document before its scripts run.
pub(crate) fn apply_initial_meta_policies() {
    let metas = with_state(|s| {
        s.page
            .get_elements_by_tag_name(s.page.document_root(), "meta")
    });
    metas.into_iter().for_each(note_meta_policy);
}

pub(crate) fn inline_script_allowed(node: NodeId, code: &str) -> bool {
    let nonce = node_nonce(node);
    allowed(INLINE_SCRIPT, code, nonce.as_deref())
}

/// True when a header policy hides the nonce content attribute from `getAttribute`.
pub(crate) fn nonce_attribute_hidden() -> bool {
    let Some(reply) = invoke_host_raw("{\"op\":\"nonce_hidden\"}", &mut []) else {
        return false;
    };
    crate::cdp::json::parse_json(&reply)
        .ok()
        .and_then(|parsed| parsed.get("hidden").and_then(|value| value.as_bool()))
        .unwrap_or(false)
}
