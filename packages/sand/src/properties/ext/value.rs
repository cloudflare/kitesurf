// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Typed computed values produced by the static syntax engine.

use std::hash::{Hash, Hasher};

use crate::computed::bg_filters::{
    write_gradient_position, write_radial_shape, write_stop_color, BgImage, GradientStop,
    InterpMethod, StopPos,
};
use crate::computed::legacy_gradients;
use crate::computed::serialize::{fmt_lp, fmt_num, fmt_px};
use crate::computed::shapes::{self, ClipPathSpec, OffsetPathValue, ShapeCommand, ShapeOutsideShape};
use crate::computed::types::{canon_f32, finite, ColorRef, FieldOps, LengthPct};
use crate::computed::StylePool;

/// Separator between items of a list value.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Sep {
    Space,
    Comma,
    Slash,
}

/// One computed value of an `Ext` longhand property.
#[derive(Clone, Debug)]
pub enum ExtValue {
    Keyword(&'static str),
    Ident(Box<str>),
    Str(Box<str>),
    Url(Box<str>),
    Integer(i32),
    Number(f32),
    Percent(f32),
    Px(f32),
    LengthPct(LengthPct),
    Angle(f32),
    Time(f32),
    Color(ColorRef),
    Image(Box<BgImage>),
    List {
        sep: Sep,
        items: Box<[ExtValue]>,
    },
    Func {
        name: &'static str,
        args: Box<ExtValue>,
    },
    ShapeOutside(Box<ShapeOutsideShape>),
    Shape(Box<ClipPathSpec>),
    OffsetPath(Box<OffsetPathValue>),
    DPath(Box<[ShapeCommand]>),
    /// Text of a `d` attribute, parsed only when the value is serialized.
    PathAttr(Box<str>),
    /// `linear()` stops as `(output, input)` pairs.
    Linear(Box<[(f32, f32)]>),
}

impl PartialEq for ExtValue {
    fn eq(&self, other: &Self) -> bool {
        let f32_eq = |a: f32, b: f32| canon_f32(a).to_bits() == canon_f32(b).to_bits();
        let lp_eq = |a: &LengthPct, b: &LengthPct| match (a, b) {
            (LengthPct::Px(x), LengthPct::Px(y)) | (LengthPct::Pct(x), LengthPct::Pct(y)) => {
                f32_eq(*x, *y)
            }
            (LengthPct::Calc { px: ax, pct: ap }, LengthPct::Calc { px: bx, pct: bp }) => {
                f32_eq(*ax, *bx) && f32_eq(*ap, *bp)
            }
            (LengthPct::Expr(x), LengthPct::Expr(y)) => x == y,
            _ => false,
        };
        match (self, other) {
            (Self::Keyword(a), Self::Keyword(b)) => a == b,
            (Self::Ident(a), Self::Ident(b)) | (Self::Str(a), Self::Str(b)) => a == b,
            (Self::Url(a), Self::Url(b)) => a == b,
            (Self::Integer(a), Self::Integer(b)) => a == b,
            (Self::Number(a), Self::Number(b))
            | (Self::Percent(a), Self::Percent(b))
            | (Self::Px(a), Self::Px(b))
            | (Self::Angle(a), Self::Angle(b))
            | (Self::Time(a), Self::Time(b)) => f32_eq(*a, *b),
            (Self::LengthPct(a), Self::LengthPct(b)) => lp_eq(a, b),
            (Self::Color(a), Self::Color(b)) => a == b,
            (Self::Image(a), Self::Image(b)) => a == b,
            (
                Self::List {
                    sep: asep,
                    items: a,
                },
                Self::List {
                    sep: bsep,
                    items: b,
                },
            ) => asep == bsep && a == b,
            (Self::Func { name: an, args: aa }, Self::Func { name: bn, args: ba }) => {
                an == bn && aa == ba
            }
            (Self::ShapeOutside(a), Self::ShapeOutside(b)) => a == b,
            (Self::Shape(a), Self::Shape(b)) => a == b,
            (Self::OffsetPath(a), Self::OffsetPath(b)) => a == b,
            (Self::DPath(a), Self::DPath(b)) => a == b,
            (Self::PathAttr(a), Self::PathAttr(b)) => a == b,
            (Self::Linear(a), Self::Linear(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|(&(ay, ax), &(by, bx))| f32_eq(ay, by) && f32_eq(ax, bx))
            }
            _ => false,
        }
    }
}

impl Eq for ExtValue {}

impl Hash for ExtValue {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Keyword(value) => value.hash(state),
            Self::Ident(value) | Self::Str(value) | Self::Url(value) => value.hash(state),
            Self::Integer(value) => value.hash(state),
            Self::Number(value)
            | Self::Percent(value)
            | Self::Px(value)
            | Self::Angle(value)
            | Self::Time(value) => {
                value.hash_field(state);
            }
            Self::LengthPct(value) => {
                value.hash_field(state);
            }
            Self::Color(value) => value.hash(state),
            Self::Image(value) => {
                value.as_ref().hash_field(state);
            }
            Self::List { sep, items } => {
                sep.hash(state);
                items.hash(state);
            }
            Self::Func { name, args } => {
                name.hash(state);
                args.hash(state);
            }
            Self::ShapeOutside(value) => shapes::hash_shape_outside(value, state),
            Self::Shape(value) => {
                value.hash_field(state);
            }
            Self::OffsetPath(value) => shapes::hash_offset_path(value, state),
            Self::DPath(value) => shapes::hash_shape_commands(value, state),
            Self::PathAttr(text) => text.hash(state),
            Self::Linear(stops) => {
                stops.len().hash(state);
                for &(y, x) in stops.iter() {
                    y.hash_field(state);
                    x.hash_field(state);
                }
            }
        }
    }
}

fn hex_escape(byte: u8, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push('\\');
    if byte > 0x0F {
        out.push(HEX[(byte >> 4) as usize] as char);
    }
    out.push(HEX[(byte & 0x0F) as usize] as char);
    out.push(' ');
}

fn serialize_name(value: &str, out: &mut String) {
    let mut chunk_start = 0;
    for (index, byte) in value.bytes().enumerate() {
        let escaped = match byte {
            b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'_' | b'-' => continue,
            0 => Some("\u{FFFD}"),
            b if !b.is_ascii() => continue,
            _ => None,
        };
        out.push_str(&value[chunk_start..index]);
        if let Some(text) = escaped {
            out.push_str(text);
        } else if (0x01..=0x1F).contains(&byte) || byte == 0x7F {
            hex_escape(byte, out);
        } else {
            out.push('\\');
            out.push(byte as char);
        }
        chunk_start = index + 1;
    }
    out.push_str(&value[chunk_start..]);
}

/// Write a CSS identifier, matching cssparser's `serialize_identifier`.
pub(crate) fn serialize_identifier(value: &str, out: &mut String) {
    if value.is_empty() {
        return;
    }
    if let Some(rest) = value.strip_prefix("--") {
        out.push_str("--");
        serialize_name(rest, out);
        return;
    }
    if value == "-" {
        out.push_str("\\-");
        return;
    }
    let mut rest = value;
    if let Some(after) = rest.strip_prefix('-') {
        out.push('-');
        rest = after;
    }
    if let Some(digit @ b'0'..=b'9') = rest.as_bytes().first().copied() {
        hex_escape(digit, out);
        rest = &rest[1..];
    }
    serialize_name(rest, out);
}

/// Write a double-quoted CSS string, matching cssparser's `serialize_string`.
pub(crate) fn serialize_string(value: &str, out: &mut String) {
    out.push('"');
    let mut chunk_start = 0;
    for (index, byte) in value.bytes().enumerate() {
        let escaped = match byte {
            b'"' => Some("\\\""),
            b'\\' => Some("\\\\"),
            0 => Some("\u{FFFD}"),
            0x01..=0x1F | 0x7F => None,
            _ => continue,
        };
        out.push_str(&value[chunk_start..index]);
        match escaped {
            Some(text) => out.push_str(text),
            None => hex_escape(byte, out),
        }
        chunk_start = index + 1;
    }
    out.push_str(&value[chunk_start..]);
    out.push('"');
}

fn write_gradient_prefix(kind: &str, repeating: bool, out: &mut String) {
    if repeating {
        out.push_str("repeating-");
    }
    out.push_str(kind);
    out.push_str("-gradient(");
}

fn write_color(value: ColorRef, current: Option<ColorRef>, pool: &StylePool, out: &mut String) {
    let color = if value.is_current() {
        current
    } else {
        Some(value)
    };
    match color {
        Some(color) => pool.write_color(color, out),
        None => out.push_str("currentcolor"),
    }
}

fn write_stop_pos(position: StopPos, pool: &StylePool, out: &mut String) {
    match position {
        StopPos::Lp(lp) => out.push_str(&fmt_lp(pool, lp)),
        StopPos::Angle(deg) => {
            out.push_str(&fmt_num(deg));
            out.push_str("deg");
        }
    }
}

fn write_stops(
    stops: &[GradientStop],
    pool: &StylePool,
    current: Option<ColorRef>,
    out: &mut String,
) {
    for (index, stop) in stops.iter().enumerate() {
        if index > 0 {
            out.push_str(", ");
        }
        match stop {
            GradientStop::Hint(position) => write_stop_pos(*position, pool, out),
            GradientStop::Stop { color, position } => {
                write_stop_color(*color, current, pool, out);
                if let Some(position) = position {
                    out.push(' ');
                    write_stop_pos(*position, pool, out);
                }
            }
        }
    }
}

fn write_head(head: &mut String, interp: &InterpMethod, stops: &[GradientStop]) {
    if *interp != InterpMethod::default_for(stops) {
        if !head.is_empty() {
            head.push(' ');
        }
        interp.write(head);
    }
    if !head.is_empty() {
        head.push_str(", ");
    }
}

fn write_image(image: &BgImage, pool: &StylePool, current: Option<ColorRef>, out: &mut String) {
    match image {
        BgImage::None => out.push_str("none"),
        BgImage::Raw(r) => out.push_str(r),
        BgImage::ImageSet(items) => {
            out.push_str("image-set(");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_image(&item.image, pool, current, out);
                if let Some(resolution) = &item.resolution {
                    out.push(' ');
                    out.push_str(resolution);
                }
                if let Some(type_fn) = &item.type_fn {
                    out.push(' ');
                    out.push_str(type_fn);
                }
            }
            out.push(')');
        }
        BgImage::CrossFade(images, progress) => {
            out.push_str("-webkit-cross-fade(");
            for (index, image) in images.iter().enumerate() {
                out.push_str(if index > 0 { ", " } else { "" });
                write_image(image, pool, current, out);
            }
            out.push_str(", ");
            progress.write(out);
            out.push(')');
        }
        BgImage::Url(url) => {
            out.push_str("url(");
            serialize_string(url, out);
            out.push(')');
        }
        BgImage::LinearGradient {
            dir,
            stops,
            repeating,
            interp,
            legacy,
        } => {
            if let Some(legacy) = legacy {
                out.push_str(&legacy_gradients::write_legacy(
                    legacy, stops, current, pool,
                ));
                return;
            }
            write_gradient_prefix("linear", *repeating, out);
            let mut head = String::new();
            if !dir.is_default() {
                dir.write(&mut head);
            }
            write_head(&mut head, interp, stops);
            out.push_str(&head);
            write_stops(stops, pool, current, out);
            out.push(')');
        }
        BgImage::RadialGradient {
            shape,
            position,
            stops,
            repeating,
            interp,
            legacy,
        } => {
            if let Some(legacy) = legacy {
                out.push_str(&legacy_gradients::write_legacy(
                    legacy, stops, current, pool,
                ));
                return;
            }
            write_gradient_prefix("radial", *repeating, out);
            let mut head = String::new();
            write_radial_shape(*shape, pool, &mut head);
            write_gradient_position(*position, pool, &mut head);
            write_head(&mut head, interp, stops);
            out.push_str(&head);
            write_stops(stops, pool, current, out);
            out.push(')');
        }
        BgImage::ConicGradient {
            from_deg,
            position,
            stops,
            repeating,
            interp,
        } => {
            write_gradient_prefix("conic", *repeating, out);
            let mut head = String::new();
            if *from_deg != 0.0 {
                head.push_str("from ");
                head.push_str(&fmt_num(*from_deg));
                head.push_str("deg");
            }
            write_gradient_position(*position, pool, &mut head);
            write_head(&mut head, interp, stops);
            out.push_str(&head);
            write_stops(stops, pool, current, out);
            out.push(')');
        }
    }
}

impl ExtValue {
    /// Write the computed text, matching Stylo's `ToCss` output.
    pub fn write(&self, pool: &StylePool, out: &mut String) {
        self.write_value(pool, None, out);
    }

    /// Write the resolved text, with `currentcolor` as `current`.
    pub fn write_with_current(&self, pool: &StylePool, current: ColorRef, out: &mut String) {
        self.write_value(pool, Some(current), out);
    }

    fn write_value(&self, pool: &StylePool, current: Option<ColorRef>, out: &mut String) {
        match self {
            Self::Keyword(value) => out.push_str(value),
            Self::Ident(value) => serialize_identifier(value, out),
            Self::Str(value) => serialize_string(value, out),
            Self::Url(value) => {
                out.push_str("url(");
                serialize_string(value, out);
                out.push(')');
            }
            Self::Integer(value) => crate::values::color::serialize::push_i32(out, *value),
            Self::Number(value) => out.push_str(&fmt_num(*value)),
            Self::Percent(value) => {
                out.push_str(&fmt_num(*value));
                out.push('%');
            }
            Self::Px(value) => out.push_str(&fmt_px(*value)),
            Self::LengthPct(value) => out.push_str(&fmt_lp(pool, *value)),
            Self::Angle(value) => {
                out.push_str(&fmt_num(*value));
                out.push_str("deg");
            }
            Self::Time(value) => {
                out.push_str(&fmt_num(*value));
                out.push('s');
            }
            Self::Color(value) => write_color(*value, current, pool, out),
            Self::Image(image) => write_image(image, pool, current, out),
            Self::List { sep, items } => {
                let sep = match sep {
                    Sep::Space => " ",
                    Sep::Comma => ", ",
                    Sep::Slash => " / ",
                };
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(sep);
                    }
                    item.write_value(pool, current, out);
                }
            }
            Self::Func { name, args } => {
                out.push_str(name);
                out.push('(');
                args.write_value(pool, current, out);
                out.push(')');
            }
            Self::ShapeOutside(value) => shapes::write_shape_outside(pool, value, out),
            Self::Shape(value) => shapes::write_shape_value(pool, value, out),
            Self::OffsetPath(value) => shapes::write_offset_path(pool, value, out),
            Self::DPath(value) => shapes::write_d_path(value, out),
            Self::PathAttr(text) => shapes::write_path_attr(text, out),
            Self::Linear(stops) => {
                out.push_str("linear(");
                for (index, &(y, x)) in stops.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&fmt_num(finite(y)));
                    out.push(' ');
                    out.push_str(&fmt_num(finite(x * 100.0)));
                    out.push('%');
                }
                out.push(')');
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::properties::ext::{render_text, row};
    use crate::properties::PropertyId;

    #[test]
    fn linear_percentages_stay_finite() {
        let row = row(PropertyId::AnimationTimingFunction).unwrap();
        let text = render_text(row, "linear(0, 1 3.4028234e38%)").unwrap();
        assert!(
            !text.contains("infinity") && !text.contains("NaN"),
            "{text}"
        );
        assert_eq!(
            render_text(row, "linear(0, 1 50%)").as_deref(),
            Some("linear(0 0%, 1 50%)")
        );
    }
}
