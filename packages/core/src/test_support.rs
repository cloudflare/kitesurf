// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::DomHandle;

pub(crate) fn query_selector_id(dom: &DomHandle, selector: &str) -> u32 {
    let id = dom.query_selector(selector).expect("selector should parse");
    u32::try_from(id).unwrap_or_else(|_| panic!("selector {selector:?} matched no element"))
}

pub(crate) const NUMBERS_PER_TARGET: usize = 15;

/// Read one target as an Intersection Observer does. `margins` has the root margin and then the
/// scroll margin, each as four `[value, is_percent]` pairs.
pub(crate) fn intersection(
    dom: &DomHandle,
    target: u32,
    root: i32,
    margins: [[f32; 8]; 2],
) -> serde_json::Value {
    dom.resolve_layout();
    let numbers = dom.intersection_geometries(&[root, 1], &margins.concat(), &[target], 0.0, 0.0);
    named_intersection(&numbers.expect("intersection geometry"))
}

/// The numbers of one target, with the names that a page reads them by.
/// PageScript adds up the edges in the same way.
pub(crate) fn named_intersection(numbers: &[f64]) -> serde_json::Value {
    assert_eq!(numbers.len(), NUMBERS_PER_TARGET);
    let rect = |start: usize| {
        let [x, y, width, height] = numbers[start..start + 4] else {
            unreachable!("four numbers");
        };
        serde_json::json!({
            "x": x, "y": y, "width": width, "height": height,
            "left": x, "top": y, "right": x + width, "bottom": y + height,
        })
    };
    serde_json::json!({
        "rootBounds": if numbers[0] == 1.0 { rect(1) } else { serde_json::Value::Null },
        "target": rect(5),
        "intersectionRect": rect(9),
        "isIntersecting": numbers[13] == 1.0,
        "intersectionRatio": numbers[14],
    })
}
