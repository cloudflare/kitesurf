// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Color space conversions, ported from Stylo color/convert.rs.
#![allow(clippy::excessive_precision)]
use super::{Color, ColorSpace, ALPHA_NONE};
pub(crate) fn normalize(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v
    }
}
pub(crate) fn normalize_hue(h: f32) -> f32 {
    if !h.is_finite() {
        return 0.0;
    }
    h - 360.0 * (h / 360.0).floor()
}
fn pick(cond: bool, a: f32, b: f32) -> f32 {
    if cond {
        a
    } else {
        b
    }
}
mod mats {
    pub type M = [[f32; 3]; 3];
    pub const SRGB_TO_XYZ: M = [
        [0.4123907992659595, 0.35758433938387796, 0.1804807884018343],
        [0.21263900587151036, 0.7151686787677559, 0.07219231536073371],
        [0.01933081871559185, 0.11919477979462599, 0.9505321522496606],
    ];
    pub const XYZ_TO_SRGB: M = [
        [3.2409699419045213, -1.5373831775700935, -0.4986107602930033],
        [-0.9692436362808798, 1.8759675015077206, 0.04155505740717561],
        [
            0.05563007969699361,
            -0.20397695888897657,
            1.0569715142428786,
        ],
    ];
    pub const P3_TO_XYZ: M = [
        [0.48657094864821626, 0.26566769316909294, 0.1982172852343625],
        [0.22897456406974884, 0.6917385218365062, 0.079286914093745],
        [0.0, 0.045113381858902575, 1.0439443689009757],
    ];
    pub const P3_FROM_XYZ: M = [
        [
            2.4934969119414245,
            -0.9313836179191236,
            -0.40271078445071684,
        ],
        [-0.829488969561575, 1.7626640603183468, 0.02362468584194359],
        [
            0.035845830243784335,
            -0.07617238926804171,
            0.9568845240076873,
        ],
    ];
    pub const A98_TO_XYZ: M = [
        [
            0.5766690429101308,
            0.29734497525053616,
            0.027031361386412378,
        ],
        [0.18555823790654627, 0.627363566255466, 0.07068885253582714],
        [0.18822864623499472, 0.07529145849399789, 0.9913375368376389],
    ];
    pub const A98_FROM_XYZ: M = [
        [2.041587903810746, -0.9692436362808798, 0.013444280632031024],
        [
            -0.5650069742788596,
            1.8759675015077206,
            -0.11836239223101824,
        ],
        [-0.3447313507783295, 0.04155505740717561, 1.0151749943912054],
    ];
    pub const PROPHOTO_TO_XYZ: M = [
        [0.7977604896723027, 0.2880711282292934, 0.0],
        [0.13518583717574031, 0.7118432178101014, 0.0],
        [
            0.0313493495815248,
            0.00008565396060525902,
            0.8251046025104601,
        ],
    ];
    pub const PROPHOTO_FROM_XYZ: M = [
        [1.3457989731028281, -0.5446224939028347, 0.0],
        [-0.25558010007997534, 1.5082327413132781, 0.0],
        [
            -0.05110628506753401,
            0.02053603239147973,
            1.2119675456389454,
        ],
    ];
    pub const REC2020_TO_XYZ: M = [
        [0.6369580483012913, 0.26270021201126703, 0.0],
        [0.14461690358620838, 0.677998071518871, 0.028072693049087508],
        [
            0.16888097516417205,
            0.059301716469861945,
            1.0609850577107909,
        ],
    ];
    pub const REC2020_FROM_XYZ: M = [
        [1.7166511879712676, -0.666684351832489, 0.017639857445310915],
        [
            -0.3556707837763924,
            1.616481236634939,
            -0.042770613257808655,
        ],
        [-0.2533662813736598, 0.01576854581391113, 0.942103121235474],
    ];
    pub const D65_TO_D50: M = [
        [
            1.0479298208405488,
            0.022946793341019088,
            -0.05019222954313557,
        ],
        [
            0.029627815688159344,
            0.990434484573249,
            -0.01707382502938514,
        ],
        [
            -0.009243058152591178,
            0.015055144896577895,
            0.7518742899580008,
        ],
    ];
    pub const D50_TO_D65: M = [
        [
            0.9554734527042182,
            -0.023098536874261423,
            0.0632593086610217,
        ],
        [
            -0.028369706963208136,
            1.0099954580058226,
            0.021041398966943008,
        ],
        [
            0.012314001688319899,
            -0.020507696433477912,
            1.3303659366080753,
        ],
    ];
    pub const XYZ_TO_LMS: M = [
        [0.8190224432164319, 0.3619062562801221, -0.12887378261216414],
        [0.0329836671980271, 0.9292868468965546, 0.03614466816999844],
        [
            0.048177199566046255,
            0.26423952494422764,
            0.6335478258136937,
        ],
    ];
    pub const LMS_TO_OKLAB: M = [
        [0.2104542553, 0.7936177850, -0.0040720468],
        [1.9779984951, -2.4285922050, 0.4505937099],
        [0.0259040371, 0.7827717662, -0.8086757660],
    ];
    pub const LMS_TO_XYZ: M = [
        [1.2268798733741557, -0.5578149965554813, 0.28139105017721583],
        [
            -0.04057576262431372,
            1.1122868293970594,
            -0.07171106666151701,
        ],
        [
            -0.07637294974672142,
            -0.4214933239627914,
            1.5869240244272418,
        ],
    ];
    pub const OKLAB_TO_LMS: M = [
        [0.9999999984505198, 0.39633779217376786, 0.2158037580607588],
        [
            1.0000000088817608,
            -0.10556134232365635,
            -0.0638541747717059,
        ],
        [
            1.0000000546724109,
            -0.08948418209496576,
            -1.2914855378640917,
        ],
    ];
}
use self::mats::*;
#[inline(never)]
fn mat3(m: &M, v: [f32; 3]) -> [f32; 3] {
    m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
}
// Transfer curves: each field keeps the exact op order and threshold sense of its
// per-space formula so results stay bit-identical (incl: the linear branch takes a <= cut).
mod curves {
    pub struct Lin {
        pub shift: f32,
        pub unshift: f32,
        pub div: f32,
        pub exp: f32,
        pub cut: f32,
        pub lin: f32,
        pub incl: bool,
    }
    pub struct Gam {
        pub scale: f32,
        pub offset: f32,
        pub exp: f32,
        pub cut: f32,
        pub lin: f32,
        pub incl: bool,
    }
    pub const SRGB_LIN: Lin = Lin {
        shift: 0.055,
        unshift: 0.0,
        div: 1.055,
        exp: 2.4,
        cut: 0.04045,
        lin: 12.92,
        incl: false,
    };
    pub const PROPHOTO_LIN: Lin = Lin {
        shift: 0.0,
        unshift: 0.0,
        div: 1.0,
        exp: 1.8,
        cut: 16.0 / 512.0,
        lin: 16.0,
        incl: true,
    };
    pub const REC_LIN: Lin = Lin {
        shift: 1.09929682680944,
        unshift: -1.0,
        div: 1.09929682680944,
        exp: 1.0 / 0.45,
        cut: 0.018053968510807 * 4.5,
        lin: 4.5,
        incl: false,
    };
    pub const SRGB_GAM: Gam = Gam {
        scale: 1.055,
        offset: -0.055,
        exp: 1.0 / 2.4,
        cut: 0.0031308,
        lin: 12.92,
        incl: false,
    };
    pub const PROPHOTO_GAM: Gam = Gam {
        scale: 1.0,
        offset: 0.0,
        exp: 1.0 / 1.8,
        cut: 1.0 / 512.0,
        lin: 16.0,
        incl: true,
    };
    pub const REC_GAM: Gam = Gam {
        scale: 1.09929682680944,
        offset: -(1.09929682680944 - 1.0),
        exp: 0.45,
        cut: 0.018053968510807,
        lin: 4.5,
        incl: false,
    };
}
use self::curves::*;
#[inline(never)]
fn lin(t: &Lin, v: f32) -> f32 {
    let a = v.abs();
    let base = ((a + t.shift) + t.unshift) / t.div;
    let hi = v.signum() * ((base as f64).powf(t.exp as f64) as f32);
    pick(a < t.cut || (t.incl && a == t.cut), v / t.lin, hi)
}
#[inline(never)]
fn gam(t: &Gam, v: f32) -> f32 {
    let a = v.abs();
    let hi = v.signum() * (t.scale * ((a as f64).powf(t.exp as f64) as f32) + t.offset);
    let high = if t.incl { a >= t.cut } else { a > t.cut };
    pick(high, hi, t.lin * v)
}
#[inline(never)]
fn rgb_to_hue_min_max(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let r_hue = (g - b) / d + if g < b { 6.0 } else { 0.0 };
    let hue = if d == 0.0 {
        f32::NAN
    } else if max == r {
        60.0 * r_hue
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    (hue, min, max)
}
#[inline(never)]
fn hsl_to_rgb(from: &[f32; 3]) -> [f32; 3] {
    fn h2r(t1: f32, t2: f32, hue: f32) -> f32 {
        let hue = normalize_hue(hue);
        let first = pick(hue * 6.0 < 360.0, t1 + (t2 - t1) * hue / 60.0, t2);
        let second = pick(hue * 3.0 < 720.0, t1 + (t2 - t1) * (240.0 - hue) / 60.0, t1);
        pick(hue * 2.0 < 360.0, first, second)
    }
    let hue = normalize_hue(normalize(from[0]));
    let s = normalize(from[1]) / 100.0;
    let l = normalize(from[2]) / 100.0;
    let t2 = pick(l <= 0.5, l * (s + 1.0), l + s - l * s);
    let t1 = l * 2.0 - t2;
    [hue + 120.0, hue, hue - 120.0].map(|h| h2r(t1, t2, h))
}
#[inline(never)]
fn rgb_to_hsl(from: &[f32; 3]) -> [f32; 3] {
    let (hue, min, max) = rgb_to_hue_min_max(from[0], from[1], from[2]);
    let (l, d) = ((min + max) / 2.0, max - min);
    let zero = d == 0.0 || l == 0.0 || l == 1.0;
    let s = pick(zero, 0.0, (max - l) / l.min(1.0 - l));
    [hue, s * 100.0, l * 100.0]
}
#[inline(never)]
fn hwb_to_rgb(from: &[f32; 3]) -> [f32; 3] {
    let hue = normalize(from[0]);
    let w = normalize(from[1]) / 100.0;
    let b = normalize(from[2]) / 100.0;
    let gray = w / (w + b);
    let x = 1.0 - w - b;
    let rgb = hsl_to_rgb(&[hue, 100.0, 50.0]).map(|v| v * x + w);
    if w + b >= 1.0 {
        [gray, gray, gray]
    } else {
        rgb
    }
}
#[inline(never)]
fn rgb_to_hwb(from: &[f32; 3]) -> [f32; 3] {
    let (hue, min, max) = rgb_to_hue_min_max(from[0], from[1], from[2]);
    [hue, min * 100.0, (1.0 - max) * 100.0]
}
#[inline(never)]
fn orth_to_polar(from: &[f32; 3], e: f32) -> [f32; 3] {
    let (l, a, b) = (from[0], from[1], from[2]);
    let chroma = (a * a + b * b).sqrt();
    let powerless = (a.abs() < e && b.abs() < e) || chroma.abs() < e;
    let hue = pick(
        powerless,
        f32::NAN,
        normalize_hue((b as f64).atan2(a as f64).to_degrees() as f32),
    );
    [l, chroma, hue]
}
#[inline(never)]
fn polar_to_orth(from: &[f32; 3]) -> [f32; 3] {
    let (l, c, h) = (from[0], from[1], from[2]);
    if h.is_nan() {
        return [l, 0.0, 0.0];
    }
    let radians = h.to_radians() as f64;
    [l, c * (radians.cos() as f32), c * (radians.sin() as f32)]
}
#[inline(never)]
fn lab_to_xyz(from: &[f32; 3]) -> [f32; 3] {
    let (kappa, eps) = (24389.0f32 / 27.0, 216.0f32 / 24389.0);
    let (l, a, b) = (from[0], from[1], from[2]);
    let f1 = (l + 16.0) / 116.0;
    let (f0, f2) = (f1 + a / 500.0, f1 - b / 200.0);
    let (f0c, f2c) = (f0 * f0 * f0, f2 * f2 * f2);
    let x = pick(f0c > eps, f0c, (116.0 * f0 - 16.0) / kappa);
    let y = pick(l > kappa * eps, f1 * f1 * f1, l / kappa);
    let z = pick(f2c > eps, f2c, (116.0 * f2 - 16.0) / kappa);
    [x * 0.9642956764295677, y, z * 0.8251046025104602]
}
#[inline(never)]
fn lab_from_xyz(from: &[f32; 3]) -> [f32; 3] {
    let (kappa, eps) = (24389.0f32 / 27.0, 216.0f32 / 24389.0);
    let adapted = [
        from[0] / 0.9642956764295677,
        from[1],
        from[2] / 0.8251046025104602,
    ];
    let f = adapted.map(|v| {
        pick(
            v > eps,
            (v as f64).cbrt() as f32,
            (kappa * v + 16.0) / 116.0,
        )
    });
    let l = 116.0 * f[1] - 16.0;
    [l, 500.0 * (f[0] - f[1]), 200.0 * (f[1] - f[2])]
}
#[inline(never)]
fn oklab_to_xyz(from: &[f32; 3]) -> [f32; 3] {
    mat3(&LMS_TO_XYZ, mat3(&OKLAB_TO_LMS, *from).map(|v| v * v * v))
}
#[inline(never)]
fn oklab_from_xyz(from: &[f32; 3]) -> [f32; 3] {
    mat3(
        &LMS_TO_OKLAB,
        mat3(&XYZ_TO_LMS, *from).map(|v| (v as f64).cbrt() as f32),
    )
}
/// Matrix family of a color space; the Lab and Oklab ladders have no matrix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Family {
    Srgb,
    P3,
    A98,
    Prophoto,
    Rec2020,
    Lab,
    Lch,
    Oklab,
    Oklch,
    Xyz,
}
impl Family {
    fn matrices(self) -> Option<(&'static M, &'static M)> {
        Some(match self {
            Self::Srgb => (&SRGB_TO_XYZ, &XYZ_TO_SRGB),
            Self::P3 => (&P3_TO_XYZ, &P3_FROM_XYZ),
            Self::A98 => (&A98_TO_XYZ, &A98_FROM_XYZ),
            Self::Prophoto => (&PROPHOTO_TO_XYZ, &PROPHOTO_FROM_XYZ),
            Self::Rec2020 => (&REC2020_TO_XYZ, &REC2020_FROM_XYZ),
            _ => return None,
        })
    }
}
/// Transfer curve applied before the to-XYZ matrix and after the from-XYZ one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Curve {
    Linear,
    Srgb,
    Prophoto,
    Rec,
    A98,
    Hsl,
    Hwb,
}
/// One row per `ColorSpace`, indexed by `ColorSpace as usize`.
#[derive(Clone, Copy)]
struct ConvertSpec {
    space: ColorSpace,
    family: Family,
    curve: Curve,
}
const CONVERT_SPECS: [ConvertSpec; 15] = [
    ConvertSpec::new(ColorSpace::Srgb, Family::Srgb, Curve::Srgb),
    ConvertSpec::new(ColorSpace::Hsl, Family::Srgb, Curve::Hsl),
    ConvertSpec::new(ColorSpace::Hwb, Family::Srgb, Curve::Hwb),
    ConvertSpec::new(ColorSpace::Lab, Family::Lab, Curve::Linear),
    ConvertSpec::new(ColorSpace::Lch, Family::Lch, Curve::Linear),
    ConvertSpec::new(ColorSpace::Oklab, Family::Oklab, Curve::Linear),
    ConvertSpec::new(ColorSpace::Oklch, Family::Oklch, Curve::Linear),
    ConvertSpec::new(ColorSpace::SrgbLinear, Family::Srgb, Curve::Linear),
    ConvertSpec::new(ColorSpace::DisplayP3, Family::P3, Curve::Srgb),
    ConvertSpec::new(ColorSpace::DisplayP3Linear, Family::P3, Curve::Linear),
    ConvertSpec::new(ColorSpace::A98Rgb, Family::A98, Curve::A98),
    ConvertSpec::new(ColorSpace::ProphotoRgb, Family::Prophoto, Curve::Prophoto),
    ConvertSpec::new(ColorSpace::Rec2020, Family::Rec2020, Curve::Rec),
    ConvertSpec::new(ColorSpace::XyzD50, Family::Xyz, Curve::Linear),
    ConvertSpec::new(ColorSpace::XyzD65, Family::Xyz, Curve::Linear),
];
impl ConvertSpec {
    const fn new(space: ColorSpace, family: Family, curve: Curve) -> Self {
        Self {
            space,
            family,
            curve,
        }
    }
    fn encode(self, c: [f32; 3]) -> [f32; 3] {
        match self.curve {
            Curve::Linear => c,
            Curve::Srgb => c.map(|v| lin(&SRGB_LIN, v)),
            Curve::Prophoto => c.map(|v| lin(&PROPHOTO_LIN, v)),
            Curve::Rec => c.map(|v| lin(&REC_LIN, v)),
            Curve::A98 => c.map(|v| v.signum() * ((v.abs() as f64).powf(2.19921875) as f32)),
            Curve::Hsl => hsl_to_rgb(&c).map(|v| lin(&SRGB_LIN, v)),
            Curve::Hwb => hwb_to_rgb(&c).map(|v| lin(&SRGB_LIN, v)),
        }
    }
    fn decode(self, v: [f32; 3]) -> [f32; 3] {
        match self.curve {
            Curve::Linear => v,
            Curve::Srgb => v.map(|x| gam(&SRGB_GAM, x)),
            Curve::Prophoto => v.map(|x| gam(&PROPHOTO_GAM, x)),
            Curve::Rec => v.map(|x| gam(&REC_GAM, x)),
            Curve::A98 => {
                v.map(|x| x.signum() * ((x.abs() as f64).powf(0.4547069271758437) as f32))
            }
            Curve::Hsl => rgb_to_hsl(&v.map(|x| gam(&SRGB_GAM, x))),
            Curve::Hwb => rgb_to_hwb(&v.map(|x| gam(&SRGB_GAM, x))),
        }
    }
}
fn spec_of(space: ColorSpace) -> &'static ConvertSpec {
    let spec = &CONVERT_SPECS[space as usize];
    debug_assert_eq!(spec.space, space, "CONVERT_SPECS row order drifted");
    spec
}
#[inline(never)]
fn to_xyz(space: ColorSpace, c: [f32; 3]) -> [f32; 3] {
    let spec = spec_of(space);
    let Some((to, _)) = spec.family.matrices() else {
        return match spec.family {
            Family::Lab => lab_to_xyz(&c),
            Family::Lch => lab_to_xyz(&polar_to_orth(&c)),
            Family::Oklab => oklab_to_xyz(&c),
            Family::Oklch => oklab_to_xyz(&polar_to_orth(&c)),
            _ => c,
        };
    };
    mat3(to, spec.encode(c))
}
#[inline(never)]
fn from_xyz(space: ColorSpace, xyz: [f32; 3], source_d50: bool) -> [f32; 3] {
    let xyz = match (source_d50, space.is_d50()) {
        (true, false) => mat3(&D50_TO_D65, xyz),
        (false, true) => mat3(&D65_TO_D50, xyz),
        _ => xyz,
    };
    let spec = spec_of(space);
    let Some((_, from)) = spec.family.matrices() else {
        return match spec.family {
            Family::Lab => lab_from_xyz(&xyz),
            Family::Lch => orth_to_polar(&lab_from_xyz(&xyz), 0.001),
            Family::Oklab => oklab_from_xyz(&xyz),
            Family::Oklch => orth_to_polar(&oklab_from_xyz(&xyz), 1.0e-5),
            _ => xyz,
        };
    };
    spec.decode(mat3(from, xyz))
}

pub(crate) fn convert(color: Color, space: ColorSpace) -> Color {
    if color.space == space {
        return color;
    }
    let comps = [color.c0(), color.c1(), color.c2()].map(|v| normalize(v.unwrap_or(0.0)));
    let result = match (color.space, space) {
        (ColorSpace::Srgb, ColorSpace::Hsl) => rgb_to_hsl(&comps),
        (ColorSpace::Srgb, ColorSpace::Hwb) => rgb_to_hwb(&comps),
        (ColorSpace::Hsl, ColorSpace::Srgb) => hsl_to_rgb(&comps),
        (ColorSpace::Hwb, ColorSpace::Srgb) => hwb_to_rgb(&comps),
        (ColorSpace::Lab, ColorSpace::Lch) => orth_to_polar(&comps, 0.001),
        (ColorSpace::Oklab, ColorSpace::Oklch) => orth_to_polar(&comps, 1.0e-5),
        (ColorSpace::Lch, ColorSpace::Lab) | (ColorSpace::Oklch, ColorSpace::Oklab) => {
            polar_to_orth(&comps)
        }
        _ => from_xyz(space, to_xyz(color.space, comps), color.space.is_d50()),
    };
    let opt = |v: f32| (!v.is_nan()).then_some(v);
    let alpha = (color.flags & ALPHA_NONE == 0).then_some(color.alpha);
    Color::from_options(space, result.map(opt), alpha)
}

#[cfg(test)]
mod convert_spec_tests {
    use super::*;
    #[test]
    fn convert_spec_rows_match_space_ids() {
        for (index, spec) in CONVERT_SPECS.iter().enumerate() {
            assert_eq!(spec.space as usize, index, "row {index}");
        }
    }
}
