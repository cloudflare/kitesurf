// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Style predicates that read Stylo computed values.
pub(super) fn style_has_effects(
    cv: &style::properties::ComputedValues,
    has_transform: bool,
) -> bool {
    use style::values::computed::basic_shape::ClipPath;
    use style::values::computed::{Blend, Isolation};
    use style::values::specified::box_::WillChangeBits;
    if has_transform {
        return true;
    }
    let effects = cv.get_effects();
    effects.opacity < 1.0
        || effects.mix_blend_mode != Blend::Normal
        || !effects.filter.0.is_empty()
        || !effects.backdrop_filter.0.is_empty()
        || !matches!(cv.get_svg().clip_path, ClipPath::None)
        || matches!(cv.get_box().isolation, Isolation::Isolate)
        || cv
            .get_box()
            .will_change
            .bits
            .intersects(WillChangeBits::BACKDROP_ROOT)
}
