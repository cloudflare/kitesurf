// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `__ks` diagnostics calls reused by the runtime's extra `queryDom` methods.

use std::rc::Rc;

use rustc_hash::FxHashMap;
use skrifa::{FontRef, MetadataProvider, Tag};
use wave_text::fonts::{FontId, FontRegistry, FontStyle};

use crate::state::{StateGuard, WaveWindHost};

use super::json::{CdpResult, Json, json_obj};

/// `__ks.boaForceCollect`: one forced Wind GC with the heap gauges around it.
pub(super) fn cdp_boa_force_collect(
    engine: &mut crate::WaveWindEngine,
    _params: &Json,
) -> CdpResult {
    let mut host = WaveWindHost::new(Rc::clone(&engine.state));
    let _guard = StateGuard::enter(&engine.state);
    let before = engine.realm.vm.heap.live_bytes();
    let _ = engine.realm.vm.collect_garbage(&mut host);
    let after = engine.realm.vm.heap.live_bytes();
    let threshold = engine.realm.vm.heap.gc_threshold();
    Ok(json_obj(vec![
        ("beforeBytes", Json::Number(before as f64)),
        ("afterBytes", Json::Number(after as f64)),
        ("threshold", Json::Number(threshold as f64)),
    ]))
}

/// `__ks.fontFamilies`: the page font registry as the family summary JSON string.
pub(super) fn cdp_font_families(engine: &mut crate::WaveWindEngine, _params: &Json) -> CdpResult {
    let json = {
        let state = engine.state.borrow();
        font_families_json(&state.page.text.fonts)
    };
    Ok(json_obj(vec![("json", Json::String(json))]))
}

fn face_axis_info(bytes: &[u8], face_index: u32) -> (bool, f32, u32) {
    let Ok(font) = FontRef::from_index(bytes, face_index) else {
        return (false, 400.0, 0);
    };
    let axes = font.axes();
    let wght = axes.get_by_tag(Tag::new(b"wght"));
    (
        wght.is_some(),
        wght.map_or(400.0, |axis| axis.default_value()),
        axes.len() as u32,
    )
}

fn face_families(registry: &FontRegistry) -> FxHashMap<String, Vec<(bool, f32, u32)>> {
    let mut out: FxHashMap<String, Vec<(bool, f32, u32)>> = FxHashMap::default();
    for index in 0..registry.len() {
        let Some(id) = FontId::from_index(index as u32) else {
            continue;
        };
        let Some((blob, face_index)) = registry.font_blob(id) else {
            continue;
        };
        let Some(family) = registry.font_family(id) else {
            continue;
        };
        out.entry(family.to_owned())
            .or_default()
            .push(face_axis_info(blob.data(), face_index));
    }
    out
}

fn font_families_json(registry: &FontRegistry) -> String {
    let summaries = registry.families_summary();
    let faces_by_family = face_families(registry);
    let mut resolved: Vec<Option<&Vec<(bool, f32, u32)>>> = Vec::with_capacity(summaries.len());
    for summary in &summaries {
        let key = summary.name.to_ascii_lowercase();
        let info = faces_by_family.get(&key).or_else(|| {
            resolved
                .iter()
                .zip(summaries.iter())
                .find_map(|(prev_info, prev_summary)| {
                    let prev_info = (*prev_info)?;
                    (prev_summary.face_count == summary.face_count
                        && prev_summary.weights == summary.weights
                        && prev_summary.styles == summary.styles
                        && prev_summary.has_variable_wght == summary.has_variable_wght)
                        .then_some(prev_info)
                })
        });
        resolved.push(info);
    }
    let mut families = Vec::with_capacity(summaries.len());
    for (family_index, summary) in summaries.iter().enumerate() {
        let info = resolved[family_index];
        let mut faces = Vec::with_capacity(summary.weights.len());
        for (index, (weight, style)) in summary
            .weights
            .iter()
            .zip(summary.styles.iter())
            .enumerate()
        {
            let (weight, has_wght, axis_count) =
                match info.and_then(|faces| faces.get(index).copied()) {
                    Some((true, default_wght, axis_count)) => (default_wght, true, axis_count),
                    Some((has_wght, _, axis_count)) => (*weight, has_wght, axis_count),
                    None => (*weight, summary.has_variable_wght, 0),
                };
            let style = match style {
                FontStyle::Normal => "Normal",
                _ => "Italic",
            };
            faces.push(json_obj(vec![
                ("weight", Json::Number(f64::from(weight))),
                ("style", Json::String(style.to_owned())),
                ("width", Json::Number(1.0)),
                ("hasWghtAxis", Json::Bool(has_wght)),
                ("axisCount", Json::Number(f64::from(axis_count))),
            ]));
        }
        families.push(json_obj(vec![
            ("family", Json::String(summary.name.clone())),
            ("faceCount", Json::Number(summary.face_count as f64)),
            ("faces", Json::Array(faces)),
        ]));
    }
    Json::Array(families).to_json_string()
}
