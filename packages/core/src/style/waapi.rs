// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The one feed of sampled script animation values to Stylo while layout and paint
//! still read Stylo's computed styles.

use cssparser::SourceLocation;
use sand::cssom::animation::KeyframeStop;
use sand::dom::NodeId as SandNodeId;
use servo_arc::Arc;
use style::animation::{AnimationSetKey, ScriptAnimation};
use style::dom::OpaqueNode;
use style::invalidation::element::restyle_hints::RestyleHint;
use style::properties::declaration_block::Importance;
use style::properties::{PropertyDeclarationBlock, PropertyId};
use style::stylesheets::keyframes_rule::{
    Keyframe, KeyframePercentage, KeyframeSelectors, KeyframesAnimation,
};
use style::stylesheets::{CssRuleType, UrlExtraData};
use wave_dom::{Document, NodeId};

use crate::sand_style::waapi::{SampleReport, Waapi};
use crate::style::cssom::parse_declaration;

/// Map a Sand node index to the live Wave node id.
pub(crate) fn wave_node(doc: &Document, node: SandNodeId) -> Option<NodeId> {
    let generation = doc.node_slot_generation(node.0)?;
    NodeId::from_parts(node.0, generation)
}

fn stylo_set_key(node: NodeId) -> AnimationSetKey {
    AnimationSetKey::new_for_non_pseudo(OpaqueNode(node.raw() as usize))
}

/// Mirror Sand's sampled script progress into Stylo's `DocumentAnimationSet`, so
/// Stylo computed styles keep the values layout and paint read. Cut with Stylo.
pub(crate) fn feed_stylo_scripts(doc: &mut Document, waapi: &Waapi, report: &SampleReport) {
    let mut restyle = report.restyle.clone();
    {
        let animations = doc.animations().clone();
        let mut sets = animations.sets.write();
        for &(node, id) in &report.removed {
            let Some(wave) = wave_node(doc, node) else {
                continue;
            };
            if let Some(set) = sets.get_mut(&stylo_set_key(wave)) {
                set.script_animations.retain(|a| a.id() != u64::from(id));
            }
        }
        for script in &report.scripts {
            let Some(wave) = wave_node(doc, script.node) else {
                continue;
            };
            let set = sets.entry(stylo_set_key(wave)).or_default();
            let id = u64::from(script.id);
            if !set.script_animations.iter().any(|a| a.id() == id) {
                let Some(stops) = waapi.keyframes(script.id) else {
                    continue;
                };
                let Ok(keyframes) = feed_stylo_keyframes(doc, &stops) else {
                    continue;
                };
                let at = set.script_animations.partition_point(|a| a.id() < id);
                set.script_animations
                    .insert(at, ScriptAnimation::new(id, keyframes));
                if !restyle.contains(&script.node) {
                    restyle.push(script.node);
                }
            }
            if let Some(entry) = set.script_animations.iter_mut().find(|a| a.id() == id) {
                entry.set_progress(script.progress);
            }
        }
    }
    for node in restyle {
        let Some(wave) = wave_node(doc, node) else {
            continue;
        };
        if let Some(el) = doc.element_mut(wave) {
            el.set_may_have_animations();
        }
        doc.set_restyle_hint(wave, RestyleHint::RESTYLE_SELF);
    }
}

fn feed_stylo_keyframes(
    doc: &Document,
    stops: &[KeyframeStop],
) -> Result<Arc<KeyframesAnimation>, String> {
    let url = UrlExtraData::from(doc.base_url().clone());
    let lock = doc.shared_lock();
    let mut keyframes = Vec::with_capacity(stops.len());
    for stop in stops {
        let mut block = PropertyDeclarationBlock::new();
        for (name, value) in stop.decls.iter() {
            let Ok(id) = PropertyId::parse_enabled_for_all_content(name) else {
                continue;
            };
            let Some(mut declarations) = parse_declaration(id, value, &url, CssRuleType::Keyframe)
            else {
                continue;
            };
            block.extend(declarations.drain(), Importance::Normal);
        }
        let keyframe = Keyframe {
            selector: KeyframeSelectors::new_for_unit_testing(vec![KeyframePercentage::new(
                stop.offset.clamp(0.0, 1.0),
            )]),
            block: Arc::new(lock.wrap(block)),
            source_location: SourceLocation { line: 0, column: 0 },
        };
        keyframes.push(Arc::new(lock.wrap(keyframe)));
    }
    let guard = lock.read();
    Ok(Arc::new(KeyframesAnimation::from_keyframes(
        &keyframes, None, &guard,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::query_selector_id;

    // Animates `selector`'s opacity 0 -> 1 over 1 s and seeks it to 250 ms.
    fn animated_dom(html: &str, selector: &str) -> (crate::DomHandle, u32) {
        let dom = crate::DomHandle::new(html, "https://test.example/");
        dom.resolve_layout();
        let node_id = query_selector_id(&dom, selector);
        let keyframes = r#"[
            {"offset":0,"props":[["opacity","0"]]},
            {"offset":1,"props":[["opacity","1"]]}
        ]"#;
        let timing = [0.0, 0.0, 1000.0, 1.0, 0.0, 0.0, 0.0];
        dom.waapi_set_effect(1, node_id, keyframes, &timing, "linear")
            .expect("valid effect");
        dom.waapi_set_playback(1, None, Some(250.0), 1.0);
        dom.resolve_layout();
        (dom, node_id)
    }

    fn opacity(dom: &crate::DomHandle, node_id: u32) -> String {
        dom.computed_style_value(node_id, "opacity")
            .expect("computed opacity")
    }

    #[test]
    fn progress_changes_reapply_script_animation_values() {
        let (dom, node_id) = animated_dom("<div id=t></div>", "#t");
        assert_eq!(opacity(&dom, node_id), "0.25");

        dom.waapi_set_playback(1, None, Some(750.0), 1.0);
        dom.resolve_layout();

        assert_eq!(opacity(&dom, node_id), "0.75");
    }

    #[test]
    fn script_animation_does_not_reach_a_reused_slot() {
        let (dom, old) = animated_dom("<div id=host><div id=old></div></div>", "#old");
        let host = query_selector_id(&dom, "#host");
        assert_eq!(opacity(&dom, old), "0.25");

        let old_internal = dom.resolve_node_id(old).expect("mapped old child");
        {
            let doc = dom.doc.borrow();
            let sets = doc.sand_animations();
            let key = (SandNodeId(old_internal.index()), None);
            assert!(sets.script_progress(key, 1, 0.0).is_some());
        }

        assert!(dom.drop_node(old), "old child dropped explicitly");
        let fresh = dom.create_element("div");
        let new_internal = dom.resolve_node_id(fresh).expect("mapped fresh element");
        assert_ne!(old_internal, new_internal);
        assert_eq!(old_internal.index(), new_internal.index());
        assert!(dom.append_child_node(host, fresh));
        dom.resolve_layout();
        assert_eq!(opacity(&dom, fresh), "1");
    }
}
