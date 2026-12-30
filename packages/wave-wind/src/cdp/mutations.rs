// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Live CDP DOM mutation stream recorded from the wave-wind DOM traits.

use std::cell::{Cell, RefCell};

use super::json::{CdpResult, Json, json_obj};

/// Queue cap so a page mutating in a tight loop cannot grow the log without bound.
const MAX_MUTATIONS: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq)]
enum CdpMutation {
    ChildNodeInserted {
        parent: u32,
        previous: u32,
        node: u32,
    },
    ChildNodeRemoved {
        parent: u32,
        node: u32,
    },
    AttributeModified {
        node: u32,
        name: String,
        value: String,
    },
    AttributeRemoved {
        node: u32,
        name: String,
    },
    CharacterDataModified {
        node: u32,
        text: String,
    },
}

#[derive(Default)]
struct MutationState {
    active: bool,
    queue: Vec<CdpMutation>,
}

thread_local! {
    static MUTATION_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static MUTATION_STATE: RefCell<MutationState> = const { RefCell::new(MutationState { active: false, queue: Vec::new() }) };
}

/// True while `DOM.enable` has asked for live mutation events.
#[inline]
pub(crate) fn is_active() -> bool {
    MUTATION_ACTIVE.get()
}

fn push(mutation: CdpMutation) {
    MUTATION_STATE.with(|cell| {
        let mut state = cell.borrow_mut();
        if !state.active {
            return;
        }
        if state.queue.len() >= MAX_MUTATIONS {
            state.queue.remove(0);
        }
        state.queue.push(mutation);
    });
}

/// Drops queued mutations on navigation while keeping DOM observation enabled.
pub(crate) fn clear_mutations() {
    MUTATION_STATE.with(|cell| cell.borrow_mut().queue.clear());
}

/// Records an inserted child under `parent`, after `prev_sibling` (0 when first).
pub(crate) fn record_child_inserted(parent: u32, prev_sibling: u32, node: u32) {
    push(CdpMutation::ChildNodeInserted {
        parent,
        previous: prev_sibling,
        node,
    });
}

/// Records a child removed from `parent`.
pub(crate) fn record_child_removed(parent: u32, node: u32) {
    push(CdpMutation::ChildNodeRemoved { parent, node });
}

/// Records an attribute set or changed on `node`.
pub(crate) fn record_attr_modified(node: u32, name: &str, value: &str) {
    if !is_active() {
        return;
    }
    push(CdpMutation::AttributeModified {
        node,
        name: name.to_owned(),
        value: value.to_owned(),
    });
}

/// Records an attribute removed from `node`.
pub(crate) fn record_attr_removed(node: u32, name: &str) {
    if !is_active() {
        return;
    }
    push(CdpMutation::AttributeRemoved {
        node,
        name: name.to_owned(),
    });
}

/// Records changed character data on a text or comment node.
pub(crate) fn record_char_data(node: u32, text: &str) {
    if !is_active() {
        return;
    }
    push(CdpMutation::CharacterDataModified {
        node,
        text: text.to_owned(),
    });
}

fn mutation_json(mutation: CdpMutation) -> Json {
    match mutation {
        CdpMutation::ChildNodeInserted {
            parent,
            previous,
            node,
        } => json_obj(vec![
            ("kind", Json::String("childNodeInserted".to_owned())),
            ("parentNodeId", Json::Number(f64::from(parent))),
            ("previousNodeId", Json::Number(f64::from(previous))),
            ("nodeId", Json::Number(f64::from(node))),
        ]),
        CdpMutation::ChildNodeRemoved { parent, node } => json_obj(vec![
            ("kind", Json::String("childNodeRemoved".to_owned())),
            ("parentNodeId", Json::Number(f64::from(parent))),
            ("nodeId", Json::Number(f64::from(node))),
        ]),
        CdpMutation::AttributeModified { node, name, value } => json_obj(vec![
            ("kind", Json::String("attributeModified".to_owned())),
            ("nodeId", Json::Number(f64::from(node))),
            ("name", Json::String(name)),
            ("value", Json::String(value)),
        ]),
        CdpMutation::AttributeRemoved { node, name } => json_obj(vec![
            ("kind", Json::String("attributeRemoved".to_owned())),
            ("nodeId", Json::Number(f64::from(node))),
            ("name", Json::String(name)),
        ]),
        CdpMutation::CharacterDataModified { node, text } => json_obj(vec![
            ("kind", Json::String("characterDataModified".to_owned())),
            ("nodeId", Json::Number(f64::from(node))),
            ("characterData", Json::String(text)),
        ]),
    }
}

/// `__ks.setCdpDomActive`: enables or disables live mutation recording.
pub(super) fn cdp_set_cdp_dom_active(
    _engine: &mut crate::WaveWindEngine,
    params: &Json,
) -> CdpResult {
    let active = params
        .get("active")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    MUTATION_ACTIVE.set(active);
    MUTATION_STATE.with(|cell| {
        let mut state = cell.borrow_mut();
        state.active = active;
        if !active {
            state.queue.clear();
        }
    });
    Ok(json_obj(vec![("ok", Json::Bool(true))]))
}

/// `__ks.drainMutations`: returns and clears queued raw CDP mutation records.
pub(super) fn cdp_drain_mutations(
    _engine: &mut crate::WaveWindEngine,
    _params: &Json,
) -> CdpResult {
    let drained = MUTATION_STATE.with(|cell| std::mem::take(&mut cell.borrow_mut().queue));
    let mutations = drained.into_iter().map(mutation_json).collect();
    Ok(json_obj(vec![("mutations", Json::Array(mutations))]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::json::parse_json;

    fn load_engine() -> crate::WaveWindEngine {
        let mut engine = crate::WaveWindEngine::new(200.0, 100.0).expect("engine");
        let metrics = engine.load_page(
            "https://example.test/",
            "<!doctype html><html><body></body></html>",
            &[],
            false,
            false,
        );
        assert!(metrics.errors.is_empty(), "errors: {:?}", metrics.errors);
        engine
    }

    #[test]
    fn inactive_recording_drops_events() {
        let mut engine = load_engine();
        record_attr_modified(1, "id", "x");
        let params = parse_json("{}").expect("params");
        let result = cdp_drain_mutations(&mut engine, &params).expect("drain");
        let Json::Array(items) = result.get("mutations").expect("mutations") else {
            panic!("mutations must be an array");
        };
        assert!(items.is_empty());
    }

    #[test]
    fn active_recording_serializes_every_mutation_kind() {
        let mut engine = load_engine();
        let enable = parse_json(r#"{"active":true}"#).expect("params");
        cdp_set_cdp_dom_active(&mut engine, &enable).expect("enable");
        record_child_inserted(2, 0, 7);
        record_child_removed(2, 7);
        record_attr_modified(7, "data-x", "1");
        record_attr_removed(7, "data-x");
        record_char_data(8, "hello");
        let params = parse_json("{}").expect("params");
        let result = cdp_drain_mutations(&mut engine, &params).expect("drain");
        let Json::Array(items) = result.get("mutations").expect("mutations") else {
            panic!("mutations must be an array");
        };
        assert_eq!(items.len(), 5);
        assert_eq!(
            items[0].get("kind").and_then(Json::as_str),
            Some("childNodeInserted")
        );
        assert_eq!(
            items[0].get("parentNodeId").and_then(Json::as_f64),
            Some(2.0)
        );
        assert_eq!(
            items[0].get("previousNodeId").and_then(Json::as_f64),
            Some(0.0)
        );
        assert_eq!(items[0].get("nodeId").and_then(Json::as_f64), Some(7.0));
        assert_eq!(
            items[1].get("kind").and_then(Json::as_str),
            Some("childNodeRemoved")
        );
        assert_eq!(
            items[2].get("kind").and_then(Json::as_str),
            Some("attributeModified")
        );
        assert_eq!(items[2].get("name").and_then(Json::as_str), Some("data-x"));
        assert_eq!(items[2].get("value").and_then(Json::as_str), Some("1"));
        assert_eq!(
            items[3].get("kind").and_then(Json::as_str),
            Some("attributeRemoved")
        );
        assert_eq!(
            items[4].get("kind").and_then(Json::as_str),
            Some("characterDataModified")
        );
        assert_eq!(
            items[4].get("characterData").and_then(Json::as_str),
            Some("hello")
        );
        let empty = cdp_drain_mutations(&mut engine, &params).expect("second drain");
        let Json::Array(items) = empty.get("mutations").expect("mutations") else {
            panic!("mutations must be an array");
        };
        assert!(items.is_empty());
    }

    #[test]
    fn deactivation_clears_queue_and_cap_drops_oldest() {
        let mut engine = load_engine();
        let enable = parse_json(r#"{"active":true}"#).expect("params");
        cdp_set_cdp_dom_active(&mut engine, &enable).expect("enable");
        for node in 1..=(MAX_MUTATIONS as u32 + 5) {
            record_child_removed(1, node);
        }
        let params = parse_json("{}").expect("params");
        let result = cdp_drain_mutations(&mut engine, &params).expect("drain");
        let Json::Array(items) = result.get("mutations").expect("mutations") else {
            panic!("mutations must be an array");
        };
        assert_eq!(items.len(), MAX_MUTATIONS);
        assert_eq!(items[0].get("nodeId").and_then(Json::as_f64), Some(6.0));
        record_child_removed(1, 99);
        let disable = parse_json(r#"{"active":false}"#).expect("params");
        cdp_set_cdp_dom_active(&mut engine, &disable).expect("disable");
        let cleared = cdp_drain_mutations(&mut engine, &params).expect("drain");
        let Json::Array(items) = cleared.get("mutations").expect("mutations") else {
            panic!("mutations must be an array");
        };
        assert!(items.is_empty());
    }
}
