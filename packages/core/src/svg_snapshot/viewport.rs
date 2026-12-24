// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! SVG viewport sizing: viewBox, preserveAspectRatio, and the image transform.

use kurbo::Affine;

/// How an SVG viewBox is fitted into its viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum PreserveAspect {
    None,
    Meet(f64, f64),
    Slice(f64, f64),
}

impl Default for PreserveAspect {
    fn default() -> Self {
        Self::Meet(0.5, 0.5)
    }
}

/// A declared root width or height attribute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SvgLength {
    Px(f32),
    Percent(f32),
}

/// Root sizing data carried from an SVG snapshot to the paint path.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SvgViewport {
    pub view_box: Option<[f32; 4]>,
    pub preserve_aspect: PreserveAspect,
    pub declared_width: Option<SvgLength>,
    pub declared_height: Option<SvgLength>,
}

impl SvgViewport {
    /// The size in user units of an image that is drawn `width` by `height` without a viewBox.
    /// It is what `image_transform` stretches over the image, so it is derived from it.
    pub(crate) fn user_size(&self, width: f64, height: f64) -> [f64; 2] {
        let [scale_x, _, _, scale_y, _, _] = image_transform(self, width, height).as_coeffs();
        [width / scale_x, height / scale_y]
    }
}

/// Map SVG user units into a `width` by `height` box whose origin is (0, 0).
pub(crate) fn image_transform(viewport: &SvgViewport, width: f64, height: f64) -> Affine {
    if let Some([x, y, w, h]) = viewport.view_box {
        if w > 0.0 && h > 0.0 {
            let sx = width / f64::from(w);
            let sy = height / f64::from(h);
            return match viewport.preserve_aspect {
                PreserveAspect::None => {
                    Affine::new([sx, 0.0, 0.0, sy, -f64::from(x) * sx, -f64::from(y) * sy])
                }
                PreserveAspect::Meet(ax, ay) => {
                    aspect_transform(sx, sy, ax, ay, false, [x, y, w, h], width, height)
                }
                PreserveAspect::Slice(ax, ay) => {
                    aspect_transform(sx, sy, ax, ay, true, [x, y, w, h], width, height)
                }
            };
        }
    }
    let scale_x = match viewport.declared_width {
        None => Some(1.0),
        Some(length) => axis_scale(length, width),
    };
    let scale_y = match viewport.declared_height {
        None => Some(1.0),
        Some(length) => axis_scale(length, height),
    };
    match (scale_x, scale_y) {
        (Some(sx), Some(sy)) => Affine::new([sx, 0.0, 0.0, sy, 0.0, 0.0]),
        _ => Affine::IDENTITY,
    }
}

fn aspect_transform(
    sx: f64,
    sy: f64,
    ax: f64,
    ay: f64,
    slice: bool,
    view_box: [f32; 4],
    width: f64,
    height: f64,
) -> Affine {
    let [x, y, w, h] = view_box.map(f64::from);
    let scale = if slice { sx.max(sy) } else { sx.min(sy) };
    let dx = (width - w * scale) * ax;
    let dy = (height - h * scale) * ay;
    Affine::new([scale, 0.0, 0.0, scale, dx - x * scale, dy - y * scale])
}

fn axis_scale(length: SvgLength, extent: f64) -> Option<f64> {
    match length {
        SvgLength::Px(value) if value > 0.0 => Some(extent / f64::from(value)),
        SvgLength::Percent(value) if value > 0.0 => Some(100.0 / f64::from(value)),
        _ => None,
    }
}

/// Parse a `preserveAspectRatio` attribute value.
pub(crate) fn parse_preserve_aspect(raw: Option<&str>) -> PreserveAspect {
    let Some(raw) = raw else {
        return PreserveAspect::default();
    };
    let mut parts = raw.split_whitespace();
    let mut align = parts.next().unwrap_or("xMidYMid");
    if align == "defer" {
        align = parts.next().unwrap_or("xMidYMid");
    }
    let mode = parts.next().unwrap_or("meet");
    let (ax, ay) = match align {
        "none" => return PreserveAspect::None,
        "xMinYMin" => (0.0, 0.0),
        "xMidYMin" => (0.5, 0.0),
        "xMaxYMin" => (1.0, 0.0),
        "xMinYMid" => (0.0, 0.5),
        "xMidYMid" => (0.5, 0.5),
        "xMaxYMid" => (1.0, 0.5),
        "xMinYMax" => (0.0, 1.0),
        "xMidYMax" => (0.5, 1.0),
        "xMaxYMax" => (1.0, 1.0),
        _ => return PreserveAspect::default(),
    };
    if mode == "slice" {
        PreserveAspect::Slice(ax, ay)
    } else {
        PreserveAspect::Meet(ax, ay)
    }
}

/// Parse a four-number `viewBox` attribute value.
pub(crate) fn parse_view_box(raw: &str) -> Option<[f32; 4]> {
    let mut numbers = [0.0f32; 4];
    let mut count = 0usize;
    let mut rest = raw.trim();
    while !rest.is_empty() {
        let end = rest
            .find(|ch: char| ch.is_ascii_whitespace() || ch == ',')
            .unwrap_or(rest.len());
        let token = &rest[..end];
        if token.is_empty() {
            return None;
        }
        let value: f32 = token.parse().ok()?;
        if !value.is_finite() || count == numbers.len() {
            return None;
        }
        numbers[count] = value;
        count += 1;
        rest = &rest[end..];
        let mut saw_separator = false;
        while let Some(ch) = rest.chars().next() {
            if ch.is_ascii_whitespace() {
                rest = &rest[ch.len_utf8()..];
                saw_separator = true;
            } else if ch == ',' {
                rest = rest[ch.len_utf8()..]
                    .trim_start_matches(|next: char| next.is_ascii_whitespace());
                saw_separator = true;
                if rest.starts_with(',') {
                    return None;
                }
                break;
            } else {
                break;
            }
        }
        if rest.is_empty() {
            break;
        }
        if !saw_separator {
            return None;
        }
    }
    (count == numbers.len()).then_some(numbers)
}

#[cfg(test)]
mod tests {
    use super::{image_transform, PreserveAspect, SvgLength, SvgViewport};

    const BOX_W: f64 = 20.0;
    const BOX_H: f64 = 30.0;

    fn viewport(
        view_box: Option<[f32; 4]>,
        preserve_aspect: PreserveAspect,
        declared_width: Option<SvgLength>,
        declared_height: Option<SvgLength>,
    ) -> SvgViewport {
        SvgViewport {
            view_box,
            preserve_aspect,
            declared_width,
            declared_height,
        }
    }

    /// Bounds of the 6x6 rect at (2, 2) after mapping and clipping to the box.
    fn mapped_bounds(spec: SvgViewport) -> [f64; 4] {
        let affine = image_transform(&spec, BOX_W, BOX_H);
        let rect = affine.transform_rect_bbox(kurbo::Rect::new(2.0, 2.0, 8.0, 8.0));
        let x0 = rect.x0.clamp(0.0, BOX_W);
        let y0 = rect.y0.clamp(0.0, BOX_H);
        let x1 = rect.x1.clamp(0.0, BOX_W);
        let y1 = rect.y1.clamp(0.0, BOX_H);
        [x0, y0, x1 - x0, y1 - y0]
    }

    #[track_caller]
    fn assert_bounds(spec: SvgViewport, want: [f64; 4], what: &str) {
        let got = mapped_bounds(spec);
        let close = got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6);
        assert!(close, "{what}: got {got:?}, want {want:?}");
    }

    #[test]
    fn image_transform_stretches_declared_sizes() {
        let default = PreserveAspect::default();
        assert_bounds(
            viewport(
                None,
                default,
                Some(SvgLength::Px(10.0)),
                Some(SvgLength::Px(10.0)),
            ),
            [4.0, 6.0, 12.0, 18.0],
            "width=10 height=10",
        );
        assert_bounds(
            viewport(None, default, None, None),
            [2.0, 2.0, 6.0, 6.0],
            "no width or height",
        );
        assert_bounds(
            viewport(None, default, Some(SvgLength::Px(10.0)), None),
            [4.0, 2.0, 12.0, 6.0],
            "width=10 only",
        );
        assert_bounds(
            viewport(None, default, None, Some(SvgLength::Px(10.0))),
            [2.0, 6.0, 6.0, 18.0],
            "height=10 only",
        );
        assert_bounds(
            viewport(
                None,
                default,
                Some(SvgLength::Px(0.0)),
                Some(SvgLength::Px(10.0)),
            ),
            [2.0, 2.0, 6.0, 6.0],
            "width=0 height=10",
        );
        assert_bounds(
            viewport(
                None,
                default,
                Some(SvgLength::Px(10.0)),
                Some(SvgLength::Px(0.0)),
            ),
            [2.0, 2.0, 6.0, 6.0],
            "width=10 height=0",
        );
        assert_bounds(
            viewport(
                None,
                default,
                Some(SvgLength::Percent(100.0)),
                Some(SvgLength::Percent(100.0)),
            ),
            [2.0, 2.0, 6.0, 6.0],
            "width=100% height=100%",
        );
        assert_bounds(
            viewport(
                None,
                default,
                Some(SvgLength::Px(10.0)),
                Some(SvgLength::Percent(10.0)),
            ),
            [4.0, 20.0, 12.0, 10.0],
            "width=10 height=10%",
        );
    }

    #[test]
    fn user_size_is_what_the_root_declares_of_the_image() {
        let cases = [
            (None, None, [BOX_W, BOX_H]),
            (Some(SvgLength::Px(10.0)), None, [10.0, BOX_H]),
            (None, Some(SvgLength::Percent(50.0)), [BOX_W, 15.0]),
            (
                Some(SvgLength::Percent(25.0)),
                Some(SvgLength::Px(6.0)),
                [5.0, 6.0],
            ),
        ];
        for (width, height, want) in cases {
            let spec = viewport(None, PreserveAspect::default(), width, height);
            let got = spec.user_size(BOX_W, BOX_H);
            let close = got.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-6);
            assert!(close, "{spec:?}: got {got:?}, want {want:?}");
        }
    }

    #[test]
    fn image_transform_applies_view_box_and_preserve_aspect() {
        let view_box = Some([0.0, 0.0, 10.0, 10.0]);
        assert_bounds(
            viewport(view_box, PreserveAspect::default(), None, None),
            [4.0, 9.0, 12.0, 12.0],
            "default xMidYMid meet",
        );
        assert_bounds(
            viewport(view_box, PreserveAspect::None, None, None),
            [4.0, 6.0, 12.0, 18.0],
            "preserveAspectRatio none",
        );
        assert_bounds(
            viewport(view_box, PreserveAspect::Meet(0.0, 0.0), None, None),
            [4.0, 4.0, 12.0, 12.0],
            "xMinYMin meet",
        );
        assert_bounds(
            viewport(view_box, PreserveAspect::Slice(1.0, 1.0), None, None),
            [0.0, 6.0, 14.0, 18.0],
            "xMaxYMax slice",
        );
    }
}
