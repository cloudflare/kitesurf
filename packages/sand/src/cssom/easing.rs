// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS easing function evaluation (css-easing-2).

use crate::computed::{ExtId, StylePool, WritingMode};
use crate::limits::StyleLimits;
use crate::properties::ext::{self, ExtCtx, ExtValue, Sep};
use crate::properties::PropertyId;
use crate::values::calc::EvalContext;

const EPSILON: f64 = 1e-7;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepPosition {
    JumpStart,
    JumpEnd,
    JumpNone,
    JumpBoth,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Easing {
    Linear,
    CubicBezier {
        x1: f64,
        y1: f64,
        x2: f64,
        y2: f64,
    },
    Steps {
        count: u32,
        position: StepPosition,
    },
    /// `linear()` stops as `(input, output)` pairs.
    LinearStops(Box<[(f32, f32)]>),
}

fn bezier(x1: f64, y1: f64, x2: f64, y2: f64) -> Easing {
    Easing::CubicBezier { x1, y1, x2, y2 }
}

impl Easing {
    /// Parse one easing function, reusing the animation-timing-function syntax.
    pub fn parse(text: &str, limits: &StyleLimits) -> Option<Self> {
        let row = ext::row(PropertyId::AnimationTimingFunction)?;
        let eval = EvalContext::default();
        let ctx = ExtCtx {
            eval: &eval,
            dark_mode: false,
            limits,
            writing_mode: WritingMode::HorizontalTb,
            parent_ext: ExtId(0),
        };
        let mut pool = StylePool::new();
        let value = ext::parse(row.syntax, text, &mut pool, &ctx)?;
        let item = match value {
            ExtValue::List {
                sep: Sep::Comma,
                items,
            } => {
                if items.len() != 1 {
                    return None;
                }
                Vec::from(items).pop()?
            }
            other => other,
        };
        Self::from_ext(item)
    }

    fn from_ext(value: ExtValue) -> Option<Self> {
        match value {
            ExtValue::Keyword("linear") => Some(Self::Linear),
            ExtValue::Keyword("ease") => Some(bezier(0.25, 0.1, 0.25, 1.0)),
            ExtValue::Keyword("ease-in") => Some(bezier(0.42, 0.0, 1.0, 1.0)),
            ExtValue::Keyword("ease-out") => Some(bezier(0.0, 0.0, 0.58, 1.0)),
            ExtValue::Keyword("ease-in-out") => Some(bezier(0.42, 0.0, 0.58, 1.0)),
            ExtValue::Func {
                name: "cubic-bezier",
                args,
            } => Self::from_bezier_args(*args),
            ExtValue::Func {
                name: "steps",
                args,
            } => Self::from_steps_args(*args),
            ExtValue::Linear(stops) => {
                let entries: Box<[(f32, f32)]> = stops.iter().map(|&(y, x)| (x, y)).collect();
                Some(Self::LinearStops(entries))
            }
            _ => None,
        }
    }

    fn from_bezier_args(args: ExtValue) -> Option<Self> {
        let ExtValue::List {
            sep: Sep::Comma,
            items,
        } = args
        else {
            return None;
        };
        let [ExtValue::Number(x1), ExtValue::Number(y1), ExtValue::Number(x2), ExtValue::Number(y2)] =
            &items[..]
        else {
            return None;
        };
        Some(bezier(
            f64::from(*x1),
            f64::from(*y1),
            f64::from(*x2),
            f64::from(*y2),
        ))
    }

    fn from_steps_args(args: ExtValue) -> Option<Self> {
        let (count, position) = match args {
            ExtValue::Integer(count) => (count, StepPosition::JumpEnd),
            ExtValue::List {
                sep: Sep::Comma,
                items,
            } => {
                let [ExtValue::Integer(count), ExtValue::Keyword(position)] = &items[..] else {
                    return None;
                };
                (*count, step_position(position)?)
            }
            _ => return None,
        };
        let count = u32::try_from(count).ok().filter(|count| *count > 0)?;
        Some(Self::Steps { count, position })
    }

    /// Evaluate the easing at `progress`, with the step before flag when set.
    pub fn output(&self, progress: f64, before: bool) -> f64 {
        match self {
            Self::Linear => progress,
            Self::CubicBezier { x1, y1, x2, y2 } => cubic_bezier(*x1, *y1, *x2, *y2, progress),
            Self::Steps { count, position } => steps_output(*count, *position, progress, before),
            Self::LinearStops(stops) => linear_output(stops, progress),
        }
    }
}

fn step_position(keyword: &str) -> Option<StepPosition> {
    match keyword {
        "start" | "jump-start" => Some(StepPosition::JumpStart),
        "end" | "jump-end" => Some(StepPosition::JumpEnd),
        "jump-none" => Some(StepPosition::JumpNone),
        "jump-both" => Some(StepPosition::JumpBoth),
        _ => None,
    }
}

fn bezier_coeffs(p1: f64, p2: f64) -> (f64, f64, f64) {
    (3.0 * p1, 3.0 * p2 - 6.0 * p1, 1.0 - 3.0 * p2 + 3.0 * p1)
}

fn bezier_sample(p1: f64, p2: f64, t: f64) -> f64 {
    let (c, b, a) = bezier_coeffs(p1, p2);
    ((a * t + b) * t + c) * t
}

fn bezier_slope(p1: f64, p2: f64, t: f64) -> f64 {
    let (c, b, a) = bezier_coeffs(p1, p2);
    (3.0 * a * t + 2.0 * b) * t + c
}

fn cubic_bezier(x1: f64, y1: f64, x2: f64, y2: f64, x: f64) -> f64 {
    if x < 0.0 {
        if x1 > 0.0 {
            return y1 / x1 * x;
        }
        if y1 == 0.0 && x2 > 0.0 {
            return y2 / x2 * x;
        }
        if y1 == 0.0 && y2 == 0.0 {
            return x;
        }
        return 0.0;
    }
    if x > 1.0 {
        if x2 < 1.0 {
            return 1.0 + (y2 - 1.0) / (x2 - 1.0) * (x - 1.0);
        }
        if y2 == 1.0 && x1 < 1.0 {
            return 1.0 + (y1 - 1.0) / (x1 - 1.0) * (x - 1.0);
        }
        if y1 == 1.0 && y2 == 1.0 {
            return x;
        }
        return 1.0;
    }
    let t = solve_parameter(x1, x2, x);
    bezier_sample(y1, y2, t)
}

fn solve_parameter(x1: f64, x2: f64, x: f64) -> f64 {
    let mut t = x;
    for _ in 0..8 {
        let error = bezier_sample(x1, x2, t) - x;
        if error.abs() < EPSILON {
            return t;
        }
        let slope = bezier_slope(x1, x2, t);
        if slope.abs() < EPSILON {
            break;
        }
        t -= error / slope;
        if !(0.0..=1.0).contains(&t) {
            break;
        }
    }
    let (mut low, mut high, mut t) = (0.0, 1.0, 0.5);
    for _ in 0..64 {
        let value = bezier_sample(x1, x2, t);
        if (value - x).abs() < EPSILON {
            return t;
        }
        if value < x {
            low = t;
        } else {
            high = t;
        }
        t = 0.5 * (low + high);
    }
    t
}

fn steps_output(count: u32, position: StepPosition, progress: f64, before: bool) -> f64 {
    let count_f = f64::from(count);
    let jumps = match position {
        StepPosition::JumpNone => count_f - 1.0,
        StepPosition::JumpBoth => count_f + 1.0,
        _ => count_f,
    };
    let scaled = progress * count_f;
    let mut step = scaled.floor();
    if matches!(position, StepPosition::JumpStart | StepPosition::JumpBoth) {
        step += 1.0;
    }
    if before && (scaled - scaled.round()).abs() < 1e-9 {
        step -= 1.0;
    }
    if progress >= 0.0 && step < 0.0 {
        step = 0.0;
    }
    if progress <= 1.0 && step > jumps {
        step = jumps;
    }
    step / jumps
}

fn linear_extrapolate(x0: f64, y0: f64, x1: f64, y1: f64, p: f64) -> f64 {
    let dx = x1 - x0;
    if dx == 0.0 {
        return y0;
    }
    y0 + (p - x0) * (y1 - y0) / dx
}

fn stop_pair(stops: &[(f32, f32)], index: usize) -> (f64, f64) {
    let Some(&(x, y)) = stops.get(index) else {
        return (0.0, 0.0);
    };
    (f64::from(x), f64::from(y))
}

fn linear_output(stops: &[(f32, f32)], progress: f64) -> f64 {
    let Some(&(first_x, first_y)) = stops.first() else {
        return progress;
    };
    if stops.len() == 1 {
        return f64::from(first_y);
    }
    let (fx, fy) = (f64::from(first_x), f64::from(first_y));
    if progress < fx {
        let (nx, ny) = stop_pair(stops, 1);
        return linear_extrapolate(fx, fy, nx, ny, progress);
    }
    let Some(&(last_x, last_y)) = stops.last() else {
        return progress;
    };
    let (lx, ly) = (f64::from(last_x), f64::from(last_y));
    if progress > lx {
        let (px, py) = stop_pair(stops, stops.len() - 2);
        return linear_extrapolate(px, py, lx, ly, progress);
    }
    let mut index = 0usize;
    while index + 1 < stops.len() && stop_pair(stops, index + 1).0 <= progress {
        index += 1;
    }
    let (ax, ay) = stop_pair(stops, index);
    if index + 1 >= stops.len() {
        return ay;
    }
    let (bx, by) = stop_pair(stops, index + 1);
    let dx = bx - ax;
    if dx <= 0.0 {
        return by;
    }
    ay + (progress - ax) * (by - ay) / dx
}

#[cfg(test)]
mod tests {
    use super::Easing;
    use crate::limits::StyleLimits;

    fn parse(text: &str) -> Option<Easing> {
        Easing::parse(text, &StyleLimits::default())
    }

    fn output(text: &str, progress: f64, before: bool) -> f64 {
        parse(text).expect(text).output(progress, before)
    }

    fn assert_close(got: f64, expected: f64) {
        assert!(
            (got - expected).abs() < 1e-3,
            "got {got}, expected {expected}"
        );
    }

    #[test]
    fn easing_output_matches_css_easing() {
        assert_close(output("linear", 0.3, false), 0.3);
        assert_close(output("ease", 0.5, false), 0.8024);
        assert_close(output("ease-in", 0.5, false), 0.3154);
        assert_close(output("ease-out", 0.5, false), 0.6846);
        assert_close(output("ease-in-out", 0.5, false), 0.5);
        assert_close(output("cubic-bezier(0, 0, 1, 1)", 1.5, false), 1.5);
        assert_close(output("steps(4, jump-end)", 0.3, false), 0.25);
        assert_close(output("steps(4, jump-end)", 1.0, false), 1.0);
        assert_close(output("steps(4, jump-start)", 0.0, false), 0.25);
        assert_close(output("steps(4, jump-start)", 0.0, true), 0.0);
        assert_close(output("steps(2, jump-none)", 0.6, false), 1.0);
        assert_close(output("steps(1, jump-both)", 0.5, false), 0.5);
        assert_close(output("linear(0, 0.5 25%, 1)", 0.25, false), 0.5);
        assert_close(output("linear(0, 0.5 25%, 1)", 0.625, false), 0.75);
    }

    #[test]
    fn invalid_easing_is_rejected() {
        assert!(parse("cubic-bezier(2, 0, 1, 1)").is_none());
        assert!(parse("steps(0)").is_none());
        assert!(parse("steps(1, jump-none)").is_none());
        assert!(parse("linear()").is_none());
    }
}
