// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS font descriptor match scores.

use std::cmp::Ordering;

use super::{FontStyle, RegisteredFont};

pub(super) const DEFAULT_OBLIQUE_DEG: f32 = 14.0;
const OBLIQUE_THRESHOLD_DEG: f32 = 14.0;
pub(super) const MAX_OBLIQUE_DEG: f32 = 90.0;
const STRETCH_TIER_SCALE: f32 = 1_000.0;
const STYLE_TIER_SCALE: f32 = 1_000.0;
const WEIGHT_TIER_SCALE: f32 = 10_000.0;

pub(super) fn face_match_scores(
    font: &RegisteredFont,
    weight: f32,
    style: FontStyle,
    stretch: f32,
) -> (f32, f32, f32) {
    (
        stretch_match_score_range(stretch, font.stretch_min, font.stretch_max),
        font_style_match_score(style, font),
        weight_match_score_range(weight, font.weight_min, font.weight_max),
    )
}

pub(super) fn score_order(a: (f32, f32, f32), b: (f32, f32, f32)) -> Ordering {
    a.0.total_cmp(&b.0)
        .then_with(|| a.1.total_cmp(&b.1))
        .then_with(|| a.2.total_cmp(&b.2))
}

pub(super) fn sanitize_weight(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(1.0, 1000.0)
    } else {
        400.0
    }
}

pub(super) fn sanitize_stretch(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.clamp(50.0, 200.0)
    } else {
        100.0
    }
}

pub(super) fn weight_match_score(requested: f32, candidate: f32) -> f32 {
    let normalize = |w: f32| {
        if w.is_finite() {
            w.clamp(1.0, 1000.0)
        } else {
            400.0
        }
    };
    let requested = normalize(requested);
    let candidate = normalize(candidate);
    if candidate == requested {
        return 0.0;
    }
    let (tier, distance) = if (400.0..=500.0).contains(&requested) {
        if candidate > requested && candidate <= 500.0 {
            (1, candidate - requested)
        } else if candidate < requested {
            (2, requested - candidate)
        } else {
            (3, candidate - requested)
        }
    } else if requested < 400.0 {
        if candidate < requested {
            (1, requested - candidate)
        } else {
            (2, candidate - requested)
        }
    } else if candidate > requested {
        (1, candidate - requested)
    } else {
        (2, requested - candidate)
    };
    tier as f32 * WEIGHT_TIER_SCALE + distance
}
fn weight_match_score_range(requested: f32, min: f32, max: f32) -> f32 {
    let requested = if requested.is_finite() {
        requested.clamp(1.0, 1000.0)
    } else {
        400.0
    };
    if min <= requested && requested <= max {
        return 0.0;
    }
    if requested < min {
        weight_match_score(requested, min)
    } else {
        weight_match_score(requested, max)
    }
}
fn normalize_stretch(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.clamp(50.0, 200.0)
    } else {
        100.0
    }
}
fn stretch_match_score(requested: f32, candidate: f32) -> f32 {
    let requested = normalize_stretch(requested);
    let candidate = normalize_stretch(candidate);
    if candidate == requested {
        return 0.0;
    }
    let (tier, distance) = if requested <= 100.0 {
        if candidate < requested {
            (1, requested - candidate)
        } else {
            (2, candidate - requested)
        }
    } else if candidate > requested {
        (1, candidate - requested)
    } else {
        (2, requested - candidate)
    };
    tier as f32 * STRETCH_TIER_SCALE + distance
}
pub(super) fn stretch_match_score_range(requested: f32, min: f32, max: f32) -> f32 {
    let requested = normalize_stretch(requested);
    if min <= requested && requested <= max {
        return 0.0;
    }
    if requested < min {
        stretch_match_score(requested, min)
    } else {
        stretch_match_score(requested, max)
    }
}
pub(super) fn normalize_style(style: FontStyle) -> FontStyle {
    match style {
        FontStyle::Oblique(angle) if angle.is_finite() => {
            FontStyle::Oblique(angle.clamp(-MAX_OBLIQUE_DEG, MAX_OBLIQUE_DEG))
        }
        FontStyle::Oblique(_) => FontStyle::Oblique(0.0),
        other => other,
    }
}
pub(super) fn font_style_match_score(requested: FontStyle, font: &RegisteredFont) -> f32 {
    match font.slant_range {
        Some((min, max)) => variable_style_match_score(requested, min, max),
        None => style_match_score(requested, font.style),
    }
}
fn variable_style_match_score(requested: FontStyle, min: f32, max: f32) -> f32 {
    let requested = normalize_style(requested);
    match requested {
        FontStyle::Normal if min <= 0.0 && 0.0 <= max => 0.0,
        FontStyle::Normal => {
            style_match_score(requested, FontStyle::Oblique(0.0_f32.clamp(min, max)))
        }
        FontStyle::Oblique(angle) => {
            style_match_score(requested, FontStyle::Oblique(angle.clamp(min, max)))
        }
        FontStyle::Italic => style_match_score(
            requested,
            FontStyle::Oblique(DEFAULT_OBLIQUE_DEG.clamp(min, max)),
        ),
    }
}
pub(super) fn style_match_score(requested: FontStyle, candidate: FontStyle) -> f32 {
    let requested = normalize_style(requested);
    let candidate = normalize_style(candidate);
    if requested == candidate {
        return 0.0;
    }
    let (tier, distance) = match requested {
        FontStyle::Normal => match candidate {
            FontStyle::Normal => (0, 0.0),
            FontStyle::Oblique(angle) if angle >= 0.0 => (1, angle),
            FontStyle::Italic => (2, 0.0),
            FontStyle::Oblique(angle) => (3, -angle),
        },
        FontStyle::Italic => match candidate {
            FontStyle::Italic => (0, 0.0),
            FontStyle::Oblique(angle) if angle >= OBLIQUE_THRESHOLD_DEG => {
                (1, angle - OBLIQUE_THRESHOLD_DEG)
            }
            FontStyle::Oblique(angle) if angle > 0.0 => (2, OBLIQUE_THRESHOLD_DEG - angle),
            FontStyle::Normal => (3, 0.0),
            FontStyle::Oblique(angle) => (4, -angle),
        },
        FontStyle::Oblique(angle) => match candidate {
            FontStyle::Oblique(other) => oblique_candidate_rank(angle, other, false),
            FontStyle::Italic => oblique_candidate_rank(angle, DEFAULT_OBLIQUE_DEG, true),
            FontStyle::Normal => oblique_candidate_rank(angle, 0.0, false),
        },
    };
    tier as f32 * STYLE_TIER_SCALE + distance
}
fn oblique_candidate_rank(requested: f32, candidate: f32, is_italic: bool) -> (u8, f32) {
    if candidate == requested {
        return (if is_italic { 1 } else { 0 }, 0.0);
    }
    let direction = if requested >= 0.0 { 1.0 } else { -1.0 };
    let same_side = candidate * direction >= 0.0;
    let beyond = (candidate - requested) * direction >= 0.0;
    let prefer_beyond = requested.abs() >= OBLIQUE_THRESHOLD_DEG;
    if same_side && beyond == prefer_beyond {
        (1, (candidate - requested).abs())
    } else if same_side {
        (2, (candidate - requested).abs())
    } else if requested >= 0.0 {
        (6, -candidate)
    } else {
        (5, candidate)
    }
}
