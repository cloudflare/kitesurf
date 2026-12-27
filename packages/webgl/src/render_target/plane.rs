// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::state::Rect;
use crate::texture::{f16_to_f32, f32_to_f16};
use std::rc::Rc;

/// Converts a normalized `f32` channel to an 8-bit value with rounding.
#[inline(always)]
pub(super) fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Linear -> sRGB byte encode matching IEC 61966-2-1.
/// The toe uses the exact `12.92 * v` segment; above it a float-bit coarse table
/// plus one exact threshold compare reproduces `to_u8(srgb_encode(v))` for every `f32`.
/// NaN and negatives map to 0, and values at or above 1.0 map to 255.
#[inline(always)]
pub(crate) fn linear_to_srgb_u8(v: f32) -> u8 {
    if v.is_nan() || v <= 0.0 {
        return 0;
    }
    if v >= 1.0 {
        return 255;
    }
    if v <= 0.0031308 {
        let encoded = 12.92 * v;
        return (encoded * 255.0 + 0.5) as u8;
    }
    let index = ((v.to_bits() - SRGB_LINEAR_COARSE_BASE) >> SRGB_LINEAR_COARSE_SHIFT) as usize;
    let code = SRGB_LINEAR_COARSE[index];
    code + u8::from(v >= SRGB_LINEAR_THRESHOLDS[usize::from(code) + 1])
}

const SRGB_LINEAR_COARSE_BASE: u32 = 0x3B00_0000;
const SRGB_LINEAR_COARSE_SHIFT: u32 = 16;

/// Packs linear RGBA into sRGB bytes: RGB encoded, alpha linear.
#[cold]
#[inline(never)]
pub(super) fn srgb_pack(rgba: [f32; 4]) -> [u8; 4] {
    [
        linear_to_srgb_u8(rgba[0]),
        linear_to_srgb_u8(rgba[1]),
        linear_to_srgb_u8(rgba[2]),
        to_u8(rgba[3]),
    ]
}

/// sRGB -> linear decode for every 8-bit code, matching the scalar f32 powf formula.
#[rustfmt::skip]
static SRGB_TO_LINEAR_256: [f32; 256] = [
    0.0, 0.000303527, 0.000607054, 0.000910581,
    0.001214108, 0.001517635, 0.001821162, 0.0021246888,
    0.002428216, 0.002731743, 0.00303527, 0.0033465356,
    0.003676507, 0.004024717, 0.004391442, 0.0047769533,
    0.005181517, 0.0056053917, 0.0060488326, 0.006512091,
    0.00699541, 0.0074990317, 0.008023192, 0.008568125,
    0.009134057, 0.009721218, 0.010329823, 0.010960094,
    0.011612245, 0.012286487, 0.012983031, 0.013702081,
    0.014443844, 0.015208514, 0.015996292, 0.016807375,
    0.017641952, 0.018500218, 0.019382361, 0.020288562,
    0.02121901, 0.022173883, 0.023153365, 0.02415763,
    0.025186857, 0.026241222, 0.027320892, 0.028426038,
    0.029556833, 0.03071344, 0.03189603, 0.033104762,
    0.034339808, 0.035601314, 0.036889445, 0.038204364,
    0.039546236, 0.0409152, 0.04231141, 0.043735027,
    0.045186203, 0.046665084, 0.048171822, 0.049706563,
    0.051269468, 0.052860655, 0.05448028, 0.056128494,
    0.057805434, 0.05951124, 0.06124607, 0.06301004,
    0.06480328, 0.06662595, 0.06847818, 0.07036011,
    0.07227186, 0.07421358, 0.07618539, 0.07818743,
    0.08021983, 0.082282715, 0.084376216, 0.086500466,
    0.088655606, 0.09084173, 0.09305898, 0.095307484,
    0.09758736, 0.09989874, 0.10224175, 0.10461649,
    0.10702311, 0.10946172, 0.111932434, 0.11443538,
    0.11697067, 0.119538434, 0.1221388, 0.12477184,
    0.1274377, 0.13013649, 0.13286833, 0.13563335,
    0.13843162, 0.1412633, 0.14412849, 0.14702728,
    0.1499598, 0.15292616, 0.15592647, 0.15896086,
    0.1620294, 0.16513222, 0.1682694, 0.1714411,
    0.17464739, 0.17788841, 0.18116423, 0.18447499,
    0.18782076, 0.19120167, 0.19461781, 0.1980693,
    0.20155624, 0.2050787, 0.20863685, 0.21223073,
    0.21586053, 0.21952623, 0.22322798, 0.22696589,
    0.23074007, 0.23455065, 0.23839766, 0.2422812,
    0.2462014, 0.25015837, 0.25415218, 0.2581829,
    0.26225072, 0.26635566, 0.27049786, 0.27467737,
    0.27889434, 0.2831488, 0.2874409, 0.2917707,
    0.29613832, 0.30054384, 0.30498737, 0.30946895,
    0.31398875, 0.31854683, 0.32314324, 0.32777813,
    0.33245158, 0.33716366, 0.34191445, 0.3467041,
    0.3515327, 0.35640025, 0.36130688, 0.3662527,
    0.37123778, 0.37626222, 0.3813261, 0.38642952,
    0.39157256, 0.3967553, 0.40197787, 0.4072403,
    0.4125427, 0.41788515, 0.42326775, 0.42869055,
    0.4341537, 0.43965724, 0.44520125, 0.45078585,
    0.4564111, 0.46207705, 0.46778384, 0.47353154,
    0.47932023, 0.48514998, 0.4910209, 0.49693304,
    0.5028866, 0.50888145, 0.5149178, 0.5209957,
    0.5271152, 0.5332765, 0.5394796, 0.5457246,
    0.5520115, 0.5583405, 0.56471163, 0.5711249,
    0.5775805, 0.5840785, 0.5906189, 0.5972019,
    0.6038274, 0.6104956, 0.61720663, 0.62396044,
    0.6307572, 0.63759696, 0.64447975, 0.6514057,
    0.65837485, 0.66538733, 0.6724432, 0.67954254,
    0.68668544, 0.6938719, 0.701102, 0.70837593,
    0.71569365, 0.72305524, 0.7304609, 0.73791057,
    0.74540436, 0.7529423, 0.76052463, 0.7681513,
    0.77582234, 0.7835379, 0.79129803, 0.79910284,
    0.80695236, 0.8148467, 0.82278585, 0.83076996,
    0.8387991, 0.8468733, 0.8549927, 0.8631573,
    0.8713672, 0.87962234, 0.8879232, 0.8962694,
    0.90466136, 0.9130987, 0.92158204, 0.9301109,
    0.9386859, 0.9473066, 0.9559735, 0.9646863,
    0.9734455, 0.9822506, 0.9911022, 1.0,
];

/// Linear threshold for each sRGB byte; index 256 is a sentinel for the top byte.
#[rustfmt::skip]
static SRGB_LINEAR_THRESHOLDS: [f32; 257] = [
    0.0, 0.00015176348, 0.0004552905, 0.0007588175,
    0.0010623444, 0.0013658715, 0.0016693984, 0.0019729254,
    0.0022764525, 0.0025799794, 0.0028835065, 0.003188301,
    0.0035092593, 0.0038483152, 0.0042057484, 0.004581833,
    0.004976838, 0.0053910245, 0.0058246506, 0.006277969,
    0.006751227, 0.007244668, 0.00775853, 0.008293048,
    0.008848452, 0.009424971, 0.010022826, 0.010642237,
    0.011283421, 0.011946592, 0.012631958, 0.01333973,
    0.014070112, 0.014823305, 0.015599506, 0.016398912,
    0.017221719, 0.018068116, 0.018938296, 0.019832447,
    0.020750748, 0.021693386, 0.02266054, 0.023652393,
    0.024669116, 0.025710888, 0.026777888, 0.027870275,
    0.028988224, 0.030131904, 0.031301484, 0.03249713,
    0.033718996, 0.034967247, 0.036242045, 0.037543554,
    0.038871925, 0.04022733, 0.0416099, 0.043019794,
    0.04445717, 0.045922183, 0.047414973, 0.048935693,
    0.05048449, 0.052061513, 0.0536669, 0.055300806,
    0.05696336, 0.058654718, 0.060375027, 0.062124398,
    0.06390299, 0.06571093, 0.067548364, 0.06941543,
    0.07131225, 0.07323897, 0.075195715, 0.07718262,
    0.07919983, 0.08124745, 0.083325624, 0.08543449,
    0.08757418, 0.089744784, 0.09194645, 0.09417932,
    0.09644349, 0.0987391, 0.101066284, 0.103425145,
    0.10581581, 0.10823841, 0.11069305, 0.11317987,
    0.11569897, 0.11825048, 0.120834544, 0.12345122,
    0.12610066, 0.12878297, 0.13149828, 0.13424669,
    0.13702832, 0.13984329, 0.1426917, 0.14557368,
    0.14848931, 0.15143874, 0.15442206, 0.1574394,
    0.16049086, 0.16357651, 0.16669649, 0.16985093,
    0.17303991, 0.17626356, 0.179522, 0.18281527,
    0.18614352, 0.18950683, 0.19290534, 0.19633915,
    0.19980834, 0.20331304, 0.20685333, 0.21042933,
    0.21404113, 0.21768883, 0.22137254, 0.22509237,
    0.22884846, 0.2326408, 0.23646954, 0.2403348,
    0.24423666, 0.24817523, 0.2521506, 0.25616288,
    0.26021215, 0.2642985, 0.26842207, 0.2725829,
    0.2767811, 0.28101683, 0.2852901, 0.28960103,
    0.29394972, 0.2983363, 0.3027608, 0.30722335,
    0.31172404, 0.31626296, 0.32084018, 0.3254558,
    0.33010998, 0.33480272, 0.33953416, 0.34430435,
    0.3491135, 0.35396153, 0.3588486, 0.36377484,
    0.36874026, 0.373745, 0.37878916, 0.3838728,
    0.38899603, 0.3941589, 0.39936155, 0.40460402,
    0.40988642, 0.41520885, 0.42057136, 0.42597404,
    0.43141702, 0.43690035, 0.44242412, 0.4479884,
    0.4535933, 0.4592389, 0.46492526, 0.4706525,
    0.47642067, 0.4822299, 0.4880802, 0.49397182,
    0.4999046, 0.50587875, 0.51189435, 0.5179515,
    0.5240502, 0.5301906, 0.5363728, 0.54259676,
    0.5488627, 0.55517066, 0.5615207, 0.56791294,
    0.5743474, 0.58082414, 0.58734334, 0.59390503,
    0.6005092, 0.6071561, 0.6138457, 0.6205781,
    0.62735337, 0.6341716, 0.6410329, 0.64793724,
    0.6548848, 0.6618756, 0.6689098, 0.6759875,
    0.6831085, 0.69027317, 0.69748145, 0.70473343,
    0.7120292, 0.7193689, 0.72675246, 0.7341801,
    0.74165183, 0.74916774, 0.7567279, 0.7643323,
    0.7719812, 0.7796745, 0.7874123, 0.79519475,
    0.8030219, 0.81089383, 0.8188105, 0.8267722,
    0.8347788, 0.8428305, 0.85092723, 0.8590692,
    0.86725646, 0.87548906, 0.8837672, 0.8920905,
    0.90045965, 0.90887415, 0.9173346, 0.92584056,
    0.93439263, 0.9429903, 0.9516342, 0.9603239,
    0.96906006, 0.97784203, 0.98667055, 0.99554527,
    f32::INFINITY,
];

/// Encode byte at the start of each 7-mantissa-bit bucket in `(0.0031308, 1.0)`.
#[rustfmt::skip]
static SRGB_LINEAR_COARSE: [u8; 1152] = [
    6, 6, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7, 7,
    7, 7, 7, 7, 7, 7, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8,
    8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 9, 9, 9, 9, 9, 9,
    9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 9, 10, 10, 10,
    10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10, 10,
    10, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11, 11,
    11, 11, 11, 11, 11, 11, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12,
    12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 12, 13, 13, 13,
    13, 13, 13, 13, 13, 13, 13, 13, 13, 13, 14, 14, 14, 14, 14, 14,
    14, 14, 14, 14, 14, 14, 14, 15, 15, 15, 15, 15, 15, 15, 15, 15,
    15, 15, 15, 15, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16, 16,
    16, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 17, 18,
    18, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18, 18, 19, 19,
    19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 19, 20, 20,
    20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 20, 21, 21,
    21, 21, 21, 21, 21, 21, 21, 21, 21, 21, 21, 21, 21, 21, 21, 22,
    22, 22, 22, 22, 22, 22, 22, 22, 23, 23, 23, 23, 23, 23, 23, 23,
    23, 24, 24, 24, 24, 24, 24, 24, 24, 24, 24, 25, 25, 25, 25, 25,
    25, 25, 25, 25, 25, 26, 26, 26, 26, 26, 26, 26, 26, 26, 26, 27,
    27, 27, 27, 27, 27, 27, 27, 27, 27, 28, 28, 28, 28, 28, 28, 28,
    28, 28, 28, 28, 29, 29, 29, 29, 29, 29, 29, 29, 29, 29, 29, 30,
    30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 30, 31, 31, 31, 31, 31,
    31, 31, 31, 31, 31, 31, 31, 32, 32, 32, 32, 32, 32, 32, 32, 32,
    32, 32, 32, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33, 33,
    34, 34, 34, 34, 34, 34, 34, 35, 35, 35, 35, 35, 35, 35, 36, 36,
    36, 36, 36, 36, 36, 37, 37, 37, 37, 37, 37, 37, 38, 38, 38, 38,
    38, 38, 38, 39, 39, 39, 39, 39, 39, 39, 40, 40, 40, 40, 40, 40,
    40, 40, 41, 41, 41, 41, 41, 41, 41, 41, 42, 42, 42, 42, 42, 42,
    42, 42, 43, 43, 43, 43, 43, 43, 43, 43, 43, 44, 44, 44, 44, 44,
    44, 44, 44, 45, 45, 45, 45, 45, 45, 45, 45, 45, 46, 46, 46, 46,
    46, 46, 46, 46, 46, 47, 47, 47, 47, 47, 47, 47, 47, 47, 48, 48,
    48, 48, 48, 48, 48, 48, 48, 49, 49, 49, 49, 49, 49, 49, 49, 49,
    49, 50, 50, 50, 50, 50, 51, 51, 51, 51, 51, 52, 52, 52, 52, 52,
    53, 53, 53, 53, 53, 54, 54, 54, 54, 54, 55, 55, 55, 55, 55, 55,
    56, 56, 56, 56, 56, 57, 57, 57, 57, 57, 57, 58, 58, 58, 58, 58,
    58, 59, 59, 59, 59, 59, 59, 60, 60, 60, 60, 60, 60, 61, 61, 61,
    61, 61, 61, 62, 62, 62, 62, 62, 62, 63, 63, 63, 63, 63, 63, 64,
    64, 64, 64, 64, 64, 64, 65, 65, 65, 65, 65, 65, 66, 66, 66, 66,
    66, 66, 66, 67, 67, 67, 67, 67, 67, 67, 68, 68, 68, 68, 68, 68,
    68, 69, 69, 69, 69, 69, 69, 69, 70, 70, 70, 70, 70, 70, 70, 71,
    71, 71, 71, 72, 72, 72, 72, 73, 73, 73, 73, 74, 74, 74, 74, 75,
    75, 75, 75, 76, 76, 76, 77, 77, 77, 77, 77, 78, 78, 78, 78, 79,
    79, 79, 79, 80, 80, 80, 80, 81, 81, 81, 81, 82, 82, 82, 82, 83,
    83, 83, 83, 83, 84, 84, 84, 84, 85, 85, 85, 85, 85, 86, 86, 86,
    86, 87, 87, 87, 87, 87, 88, 88, 88, 88, 88, 89, 89, 89, 89, 90,
    90, 90, 90, 90, 91, 91, 91, 91, 91, 92, 92, 92, 92, 92, 93, 93,
    93, 93, 93, 94, 94, 94, 94, 94, 95, 95, 95, 95, 95, 96, 96, 96,
    96, 96, 96, 97, 97, 97, 97, 97, 98, 98, 98, 98, 98, 99, 99, 99,
    99, 99, 100, 100, 101, 101, 101, 102, 102, 102, 103, 103, 103, 104, 104, 104,
    105, 105, 105, 106, 106, 106, 107, 107, 107, 108, 108, 108, 109, 109, 109, 110,
    110, 110, 111, 111, 111, 112, 112, 112, 113, 113, 113, 114, 114, 114, 115, 115,
    115, 115, 116, 116, 116, 117, 117, 117, 118, 118, 118, 118, 119, 119, 119, 120,
    120, 120, 120, 121, 121, 121, 122, 122, 122, 122, 123, 123, 123, 124, 124, 124,
    124, 125, 125, 125, 126, 126, 126, 126, 127, 127, 127, 127, 128, 128, 128, 129,
    129, 129, 129, 130, 130, 130, 130, 131, 131, 131, 131, 132, 132, 132, 132, 133,
    133, 133, 133, 134, 134, 134, 134, 135, 135, 135, 135, 136, 136, 136, 136, 137,
    137, 137, 138, 138, 139, 139, 140, 140, 141, 141, 142, 142, 143, 143, 144, 144,
    145, 145, 145, 146, 146, 147, 147, 148, 148, 149, 149, 149, 150, 150, 151, 151,
    152, 152, 153, 153, 153, 154, 154, 155, 155, 155, 156, 156, 157, 157, 158, 158,
    158, 159, 159, 160, 160, 160, 161, 161, 162, 162, 162, 163, 163, 164, 164, 164,
    165, 165, 166, 166, 166, 167, 167, 167, 168, 168, 169, 169, 169, 170, 170, 170,
    171, 171, 172, 172, 172, 173, 173, 173, 174, 174, 174, 175, 175, 176, 176, 176,
    177, 177, 177, 178, 178, 178, 179, 179, 179, 180, 180, 180, 181, 181, 181, 182,
    182, 183, 183, 183, 184, 184, 184, 185, 185, 185, 186, 186, 186, 187, 187, 187,
    188, 188, 189, 189, 190, 191, 191, 192, 193, 193, 194, 195, 195, 196, 196, 197,
    198, 198, 199, 199, 200, 201, 201, 202, 202, 203, 204, 204, 205, 205, 206, 207,
    207, 208, 208, 209, 209, 210, 211, 211, 212, 212, 213, 213, 214, 214, 215, 216,
    216, 217, 217, 218, 218, 219, 219, 220, 220, 221, 221, 222, 223, 223, 224, 224,
    225, 225, 226, 226, 227, 227, 228, 228, 229, 229, 230, 230, 231, 231, 232, 232,
    233, 233, 234, 234, 235, 235, 236, 236, 237, 237, 238, 238, 239, 239, 239, 240,
    240, 241, 241, 242, 242, 243, 243, 244, 244, 245, 245, 246, 246, 246, 247, 247,
    248, 248, 249, 249, 250, 250, 251, 251, 251, 252, 252, 253, 253, 254, 254, 255,
];

/// Decodes one sRGB byte to linear light through the const LUT.
#[inline(always)]
pub(super) fn srgb_to_linear_u8(b: u8) -> f32 {
    SRGB_TO_LINEAR_256[usize::from(b)]
}

/// Decodes one sRGB byte to linear light through the shared table.
#[inline(always)]
pub(super) fn srgb_decode(b: u8) -> f32 {
    srgb_to_linear_u8(b)
}

/// Number of `channels`-wide elements in a `w * h` plane, saturating on overflow.
pub(super) fn plane_len(w: u32, h: u32, channels: usize) -> usize {
    (w as usize)
        .saturating_mul(h as usize)
        .saturating_mul(channels)
}

/// Shared RGBA8 byte payload. Cloning shares the allocation, and mutable access copies on
/// write while another owner (an FBO texture attachment) still holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba8Shared(Rc<Vec<u8>>);

impl Rgba8Shared {
    fn from_vec(bytes: Vec<u8>) -> Self {
        Self(Rc::new(bytes))
    }

    /// Mutable bytes, copying the shared buffer only when another owner exists.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        Rc::make_mut(&mut self.0).as_mut_slice()
    }

    /// Shared byte allocation, for zero-copy FBO/texture handoff.
    pub fn shared_rc(&self) -> &Rc<Vec<u8>> {
        &self.0
    }
}

impl core::ops::Deref for Rgba8Shared {
    type Target = Vec<u8>;

    fn deref(&self) -> &Vec<u8> {
        &self.0
    }
}

impl core::ops::DerefMut for Rgba8Shared {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        Rc::make_mut(&mut self.0)
    }
}

/// RGBA8 bytes of one color plane, either linear or sRGB-encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgba8Bytes {
    /// Packed RGBA bytes, four per texel, in target row order.
    pub bytes: Rgba8Shared,
    /// True when `bytes` hold sRGB-encoded RGB; alpha stays linear in both encodings.
    pub srgb: bool,
}

impl Rgba8Bytes {
    /// Allocates a zeroed plane with the requested encoding.
    pub fn new(width: u32, height: u32, srgb: bool) -> Self {
        Self {
            bytes: Rgba8Shared::from_vec(vec![0; plane_len(width, height, 4)]),
            srgb,
        }
    }

    /// Packed RGBA bytes, in the order the target stores them.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Mutable bytes, copying the shared buffer only when another owner exists.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.bytes.as_mut_slice()
    }

    /// Shared byte allocation, for zero-copy FBO/texture handoff.
    pub fn shared_rc(&self) -> &Rc<Vec<u8>> {
        self.bytes.shared_rc()
    }

    /// Reallocates to `width` x `height`, keeping the encoding and zeroing the contents.
    pub fn reset(&mut self, width: u32, height: u32) {
        let bytes = Rc::make_mut(&mut self.bytes.0);
        bytes.clear();
        bytes.resize(plane_len(width, height, 4), 0);
    }

    /// Encodes one normalized linear RGB channel to its sRGB byte with the table encoder.
    #[inline(always)]
    pub(crate) fn encode_srgb_channel(v: f32) -> u8 {
        linear_to_srgb_u8(v)
    }
}

impl core::ops::Deref for Rgba8Bytes {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl core::ops::DerefMut for Rgba8Bytes {
    fn deref_mut(&mut self) -> &mut [u8] {
        &mut self.bytes
    }
}

/// One color attachment plane: normalized 8-bit, sRGB-encoded 8-bit, unclamped half-float
/// RGBA, or unclamped f32 RGBA. Float payloads are shared with their FBO texture attachment,
/// so writes copy on write only when a reader still holds the old plane.
#[derive(Clone, Debug)]
pub enum ColorPlane {
    Rgba8(Rgba8Bytes),
    Rgba16F(Rc<Vec<u16>>),
    Rgba32F(Rc<Vec<f32>>),
}

impl ColorPlane {
    pub fn new_rgba8(w: u32, h: u32) -> Self {
        Self::Rgba8(Rgba8Bytes::new(w, h, false))
    }

    pub fn new_srgb8_alpha8(w: u32, h: u32) -> Self {
        Self::Rgba8(Rgba8Bytes::new(w, h, true))
    }

    pub fn new_rgba16f(w: u32, h: u32) -> Self {
        Self::Rgba16F(Rc::new(vec![0u16; plane_len(w, h, 4)]))
    }

    pub fn new_rgba32f(w: u32, h: u32) -> Self {
        Self::Rgba32F(Rc::new(vec![0.0; plane_len(w, h, 4)]))
    }

    pub fn byte_size(&self) -> usize {
        match self {
            Self::Rgba8(v) => v.len(),
            Self::Rgba16F(v) => v.len() * core::mem::size_of::<u16>(),
            Self::Rgba32F(v) => v.len() * core::mem::size_of::<f32>(),
        }
    }

    /// Half-float RGBA texels when this is a 16-bit float plane.
    #[inline(always)]
    pub fn as_f16_slice(&self) -> Option<&[u16]> {
        match self {
            Self::Rgba16F(v) => Some(v.as_slice()),
            Self::Rgba8(_) | Self::Rgba32F(_) => None,
        }
    }

    /// Mutable half-float RGBA texels, cloning the shared buffer only when another owner exists.
    #[inline(always)]
    pub fn as_f16_mut(&mut self) -> Option<&mut [u16]> {
        self.cow_f16_mut().map(Vec::as_mut_slice)
    }

    /// Unique half-float payload, cloning the shared buffer only when another owner exists.
    #[inline(always)]
    pub fn cow_f16_mut(&mut self) -> Option<&mut Vec<u16>> {
        match self {
            Self::Rgba16F(v) => {
                if Rc::strong_count(v) != 1 || Rc::weak_count(v) != 0 {
                    cow_f16_rc(v);
                }
                Rc::get_mut(v)
            }
            Self::Rgba8(_) | Self::Rgba32F(_) => None,
        }
    }

    /// Shared half-float plane allocation, for zero-copy FBO/texture handoff.
    pub fn shared_f16_rc(&self) -> Option<&Rc<Vec<u16>>> {
        match self {
            Self::Rgba16F(v) => Some(v),
            Self::Rgba8(_) | Self::Rgba32F(_) => None,
        }
    }

    /// Float RGBA texels when this is a 32-bit float plane.
    #[inline(always)]
    pub fn as_f32_slice(&self) -> Option<&[f32]> {
        match self {
            Self::Rgba32F(v) => Some(v.as_slice()),
            Self::Rgba8(_) | Self::Rgba16F(_) => None,
        }
    }

    /// Mutable float RGBA texels, cloning the shared buffer only when another owner exists.
    #[inline(always)]
    pub fn as_f32_mut(&mut self) -> Option<&mut [f32]> {
        match self {
            Self::Rgba32F(v) => {
                if Rc::strong_count(v) != 1 || Rc::weak_count(v) != 0 {
                    cow_f32_mut(v);
                }
                match Rc::get_mut(v) {
                    Some(vec) => Some(vec.as_mut_slice()),
                    None => {
                        debug_assert!(false, "float plane must be unique after CoW");
                        None
                    }
                }
            }
            Self::Rgba8(_) | Self::Rgba16F(_) => None,
        }
    }

    /// Mutable float RGBA texels without copying, or `None` when the plane is still shared.
    #[inline(always)]
    pub(crate) fn try_as_f32_mut(&mut self) -> Option<&mut [f32]> {
        match self {
            Self::Rgba32F(v) => Rc::get_mut(v).map(Vec::as_mut_slice),
            Self::Rgba8(_) | Self::Rgba16F(_) => None,
        }
    }

    /// Shared float plane allocation, for zero-copy FBO/texture handoff.
    #[allow(dead_code)]
    pub(crate) fn shared_f32(&self) -> Option<&Rc<Vec<f32>>> {
        match self {
            Self::Rgba32F(v) => Some(v),
            Self::Rgba8(_) | Self::Rgba16F(_) => None,
        }
    }

    /// Makes a shared float plane uniquely owned before a rasterizer draw writes it.
    pub(crate) fn ensure_f32_unique(&mut self) {
        if let Self::Rgba32F(rc) = self {
            if Rc::strong_count(rc) != 1 || Rc::weak_count(rc) != 0 {
                cow_f32_mut(rc);
            }
        }
    }

    /// Storage format of this plane.
    pub fn format(&self) -> ColorFormat {
        match self {
            Self::Rgba8(px) if px.srgb => ColorFormat::Srgb8Alpha8,
            Self::Rgba8(_) => ColorFormat::Rgba8,
            Self::Rgba16F(_) => ColorFormat::Rgba16F,
            Self::Rgba32F(_) => ColorFormat::Rgba32F,
        }
    }

    #[inline(always)]
    pub fn read_rgba(&self, pixel_idx: usize) -> [f32; 4] {
        let base = pixel_idx * 4;
        match self {
            // An sRGB plane decodes RGB to linear light; alpha is always linear.
            Self::Rgba8(px) if px.srgb => {
                let Some(v) = px.bytes.get(base..base + 4) else {
                    return [0.0; 4];
                };
                let Some(v) = <&[u8; 4]>::try_from(v).ok() else {
                    return [0.0; 4];
                };
                [
                    srgb_decode(v[0]),
                    srgb_decode(v[1]),
                    srgb_decode(v[2]),
                    v[3] as f32 / 255.0,
                ]
            }
            Self::Rgba8(px) => {
                let Some(v) = px.bytes.get(base..base + 4) else {
                    return [0.0; 4];
                };
                let Some(v) = <&[u8; 4]>::try_from(v).ok() else {
                    return [0.0; 4];
                };
                [
                    v[0] as f32 / 255.0,
                    v[1] as f32 / 255.0,
                    v[2] as f32 / 255.0,
                    v[3] as f32 / 255.0,
                ]
            }
            Self::Rgba16F(v) => {
                let Some(v) = v.get(base..base + 4) else {
                    return [0.0; 4];
                };
                let Some(v) = <&[u16; 4]>::try_from(v).ok() else {
                    return [0.0; 4];
                };
                [
                    f16_to_f32(v[0]),
                    f16_to_f32(v[1]),
                    f16_to_f32(v[2]),
                    f16_to_f32(v[3]),
                ]
            }
            Self::Rgba32F(v) => {
                let Some(v) = v.get(base..base + 4) else {
                    return [0.0; 4];
                };
                let Some(v) = <&[f32; 4]>::try_from(v).ok() else {
                    return [0.0; 4];
                };
                [v[0], v[1], v[2], v[3]]
            }
        }
    }

    #[inline(always)]
    pub fn write_rgba(&mut self, pixel_idx: usize, rgba: [f32; 4], color_mask: [bool; 4]) {
        let base = pixel_idx * 4;
        match self {
            // Linear RGB is encoded to sRGB before it reaches an sRGB plane.
            Self::Rgba8(px) if px.srgb => {
                if color_mask == [true; 4] {
                    let Some(dst) = px.bytes.get_mut(base..base + 4) else {
                        return;
                    };
                    for (slot, value) in dst.iter_mut().zip(srgb_pack(rgba)) {
                        *slot = value;
                    }
                    return;
                }
                for (ch, enabled) in color_mask.into_iter().enumerate() {
                    if enabled {
                        if let Some(slot) = px.bytes.get_mut(base + ch) {
                            *slot = if ch == 3 {
                                to_u8(rgba[3])
                            } else {
                                linear_to_srgb_u8(rgba[ch])
                            };
                        }
                    }
                }
            }
            Self::Rgba8(px) => {
                if color_mask == [true; 4] {
                    let packed = rgba.map(to_u8);
                    let Some(dst) = px.bytes.get_mut(base..base + 4) else {
                        return;
                    };
                    for (slot, value) in dst.iter_mut().zip(packed) {
                        *slot = value;
                    }
                    return;
                }
                for (ch, enabled) in color_mask.into_iter().enumerate() {
                    if enabled {
                        if let Some(slot) = px.bytes.get_mut(base + ch) {
                            *slot = to_u8(rgba[ch]);
                        }
                    }
                }
            }
            Self::Rgba16F(v) => {
                if Rc::strong_count(v) != 1 || Rc::weak_count(v) != 0 {
                    cow_f16_rc(v);
                }
                let Some(v) = Rc::get_mut(v) else {
                    return;
                };
                if color_mask == [true; 4] {
                    let Some(dst) = v.get_mut(base..base + 4) else {
                        return;
                    };
                    for (slot, value) in dst.iter_mut().zip(rgba.map(f32_to_f16)) {
                        *slot = value;
                    }
                    return;
                }
                for (ch, enabled) in color_mask.into_iter().enumerate() {
                    if enabled {
                        if let Some(slot) = v.get_mut(base + ch) {
                            *slot = f32_to_f16(rgba[ch]);
                        }
                    }
                }
            }
            Self::Rgba32F(v) => {
                if Rc::strong_count(v) != 1 || Rc::weak_count(v) != 0 {
                    cow_f32_mut(v);
                }
                let Some(v) = Rc::get_mut(v) else {
                    return;
                };
                if color_mask == [true; 4] {
                    let Some(dst) = v.get_mut(base..base + 4) else {
                        return;
                    };
                    for (slot, value) in dst.iter_mut().zip(rgba) {
                        *slot = value;
                    }
                    return;
                }
                for (ch, enabled) in color_mask.into_iter().enumerate() {
                    if enabled {
                        if let Some(slot) = v.get_mut(base + ch) {
                            *slot = rgba[ch];
                        }
                    }
                }
            }
        }
    }
}

/// Copy-on-write clone for a still-shared float plane, kept out of hot flush code.
#[cold]
#[inline(never)]
fn cow_f32_mut(rc: &mut Rc<Vec<f32>>) {
    let _ = Rc::make_mut(rc);
}

/// Copy-on-write clone for a still-shared half-float plane, kept out of hot flush code.
#[cold]
#[inline(never)]
fn cow_f16_rc(rc: &mut Rc<Vec<u16>>) {
    let _ = Rc::make_mut(rc);
}

/// Storage format of one color attachment plane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorFormat {
    Rgba8,
    /// sRGB-encoded RGB with linear alpha, stored as 4 bytes per texel.
    Srgb8Alpha8,
    /// Unclamped half-float RGBA, stored as 4 halves per texel.
    Rgba16F,
    Rgba32F,
}

impl ColorFormat {
    /// True for unclamped float storage, half or full precision.
    pub fn is_float(self) -> bool {
        matches!(self, Self::Rgba16F | Self::Rgba32F)
    }

    /// Bytes per texel of one color plane.
    pub fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgba8 | Self::Srgb8Alpha8 => 4,
            Self::Rgba16F => 8,
            Self::Rgba32F => 16,
        }
    }

    pub(super) fn allocate(self, width: u32, height: u32) -> ColorPlane {
        match self {
            Self::Rgba8 => ColorPlane::new_rgba8(width, height),
            Self::Srgb8Alpha8 => ColorPlane::new_srgb8_alpha8(width, height),
            Self::Rgba16F => ColorPlane::new_rgba16f(width, height),
            Self::Rgba32F => ColorPlane::new_rgba32f(width, height),
        }
    }
}

/// Edge length, in pixels, of one tile in the clean-plane bitset.
pub const TILE_CLEAN_SIZE: usize = 32;

/// Per-plane 32x32 grid bitsets: a set bit means every pixel of that tile equals the
/// stored clear value, so a tile load can fill from it without reading the plane.
/// Any plane mutation must clear the bits of the tiles it touches.
#[derive(Clone, Debug, Default)]
pub struct TileClean {
    pub(super) tiles_x: usize,
    pub(super) tiles_y: usize,
    color0: Vec<u64>,
    pub(super) color0_val: [u8; 4],
    pub(super) color0_f32_val: [u32; 4],
    pub(super) color0_f32: bool,
    pub(super) depth: Vec<u64>,
    pub(super) depth_val: f32,
    pub(super) stencil: Vec<u64>,
    pub(super) stencil_val: u8,
    /// True while a whole-plane depth clear has not yet written the backing plane.
    pub(super) depth_deferred: bool,
    /// True while a whole-plane stencil clear has not yet written the backing plane.
    pub(super) stencil_deferred: bool,
}

impl TileClean {
    pub(super) fn grid(width: u32, height: u32) -> (usize, usize) {
        let tiles_x = (width as usize).div_ceil(TILE_CLEAN_SIZE);
        let tiles_y = (height as usize).div_ceil(TILE_CLEAN_SIZE);
        (tiles_x, tiles_y)
    }

    pub(super) fn words(tiles_x: usize, tiles_y: usize) -> usize {
        tiles_x.saturating_mul(tiles_y).div_ceil(64)
    }

    /// Rebuilds the bitset for a fresh target: each allocated plane holds its clear value.
    pub(super) fn reset(
        &mut self,
        width: u32,
        height: u32,
        color0: bool,
        depth: bool,
        stencil: bool,
    ) {
        *self = Self::fresh(width, height, color0, depth, stencil);
    }

    /// The bitset for a fresh target: each allocated plane holds its clear value.
    pub(super) fn fresh(width: u32, height: u32, color0: bool, depth: bool, stencil: bool) -> Self {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        let words = Self::words(tiles_x, tiles_y);
        Self {
            tiles_x,
            tiles_y,
            color0: Self::bits(words, color0),
            color0_val: [0; 4],
            color0_f32_val: [0; 4],
            color0_f32: false,
            depth: Self::bits(words, depth),
            depth_val: 1.0,
            stencil: Self::bits(words, stencil),
            stencil_val: 0,
            depth_deferred: false,
            stencil_deferred: false,
        }
    }

    fn bits(words: usize, clean: bool) -> Vec<u64> {
        if clean {
            vec![!0u64; words]
        } else {
            Vec::new()
        }
    }

    fn assign(bits: &mut Vec<u64>, words: usize, clean: bool) {
        bits.clear();
        if clean {
            bits.resize(words, !0u64);
        }
    }

    /// Marks every color tile clean at `val`, after a whole-plane clear.
    pub(super) fn set_color0_all(&mut self, width: u32, height: u32, val: [u8; 4]) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.color0_val = val;
        self.color0_f32 = false;
        Self::assign(&mut self.color0, Self::words(tiles_x, tiles_y), true);
    }

    /// Marks every color tile clean at the RGBA32F clear bits, after a whole-plane clear.
    pub(super) fn set_color0_all_f32(&mut self, width: u32, height: u32, bits: [u32; 4]) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.color0_f32_val = bits;
        self.color0_f32 = true;
        Self::assign(&mut self.color0, Self::words(tiles_x, tiles_y), true);
    }

    /// True when every color tile is still clean at `val`.
    pub(super) fn color0_all_clean_u8(&self, width: u32, height: u32, val: [u8; 4]) -> bool {
        !self.color0_f32 && self.color0_val == val && self.color0_all_clean(width, height)
    }

    /// True when every color tile is still clean at the RGBA32F clear bits.
    pub(super) fn color0_all_clean_f32(&self, width: u32, height: u32, bits: [u32; 4]) -> bool {
        self.color0_f32 && self.color0_f32_val == bits && self.color0_all_clean(width, height)
    }

    /// True when no tile of the color grid has been marked dirty.
    fn color0_all_clean(&self, width: u32, height: u32) -> bool {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        let words = Self::words(tiles_x, tiles_y);
        self.color0.len() == words && self.color0.iter().all(|word| *word == !0u64)
    }

    /// True when the bitset covers the grid and every tile is still clean.
    pub(super) fn all_clean(bits: &[u64], tiles_x: usize, tiles_y: usize) -> bool {
        let words = Self::words(tiles_x, tiles_y);
        bits.len() == words && bits.iter().all(|word| *word == !0u64)
    }

    /// Marks every depth tile clean at `val` (clamped to 0..1), after a whole-plane clear.
    pub(super) fn set_depth_all(&mut self, width: u32, height: u32, val: f32) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.depth_val = val.clamp(0.0, 1.0);
        Self::assign(&mut self.depth, Self::words(tiles_x, tiles_y), true);
    }

    /// Marks every stencil tile clean at `val`, after a whole-plane clear.
    pub(super) fn set_stencil_all(&mut self, width: u32, height: u32, val: u8) {
        let (tiles_x, tiles_y) = Self::grid(width, height);
        self.tiles_x = tiles_x;
        self.tiles_y = tiles_y;
        self.stencil_val = val;
        Self::assign(&mut self.stencil, Self::words(tiles_x, tiles_y), true);
    }

    fn get(bits: &[u64], tiles_x: usize, tx: usize, ty: usize) -> bool {
        let index = ty.saturating_mul(tiles_x).saturating_add(tx);
        bits.get(index / 64)
            .is_some_and(|word| (word >> (index % 64)) & 1 != 0)
    }

    /// True when the grid tile at (`tx`, `ty`) still equals the color clear value.
    pub fn is_color0_tile_clean(&self, tx: usize, ty: usize) -> bool {
        Self::get(&self.color0, self.tiles_x, tx, ty)
    }

    /// True when the grid tile at (`tx`, `ty`) still equals the depth clear value.
    pub fn is_depth_tile_clean(&self, tx: usize, ty: usize) -> bool {
        Self::get(&self.depth, self.tiles_x, tx, ty)
    }

    /// True when the grid tile at (`tx`, `ty`) still equals the stencil clear value.
    pub fn is_stencil_tile_clean(&self, tx: usize, ty: usize) -> bool {
        Self::get(&self.stencil, self.tiles_x, tx, ty)
    }

    fn mark(bits: &mut [u64], tiles_x: usize, tiles_y: usize, rect: Rect) {
        if tiles_x == 0 || tiles_y == 0 || rect.is_empty() {
            return;
        }
        let tx0 = (rect.x.max(0) as usize) / TILE_CLEAN_SIZE;
        let ty0 = (rect.y.max(0) as usize) / TILE_CLEAN_SIZE;
        let tx1 = (((rect.x + rect.w).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
        let ty1 = (((rect.y + rect.h).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
        let tx1 = tx1.min(tiles_x - 1);
        let ty1 = ty1.min(tiles_y - 1);
        if tx0 > tx1 || ty0 > ty1 {
            return;
        }
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                let index = ty * tiles_x + tx;
                if let Some(word) = bits.get_mut(index / 64) {
                    *word &= !(1u64 << (index % 64));
                }
            }
        }
    }

    /// Records that the pixel rectangle no longer holds the plane's clear value.
    pub fn mark_color0_dirty(&mut self, rect: Rect) {
        Self::mark(&mut self.color0, self.tiles_x, self.tiles_y, rect);
    }

    /// Records that the pixel rectangle no longer holds the plane's clear value.
    pub fn mark_depth_dirty(&mut self, rect: Rect) {
        Self::mark(&mut self.depth, self.tiles_x, self.tiles_y, rect);
    }

    /// Records that the pixel rectangle no longer holds the plane's clear value.
    pub fn mark_stencil_dirty(&mut self, rect: Rect) {
        Self::mark(&mut self.stencil, self.tiles_x, self.tiles_y, rect);
    }

    pub(super) fn invalidate_color0(&mut self) {
        self.color0.fill(0);
    }

    pub(super) fn invalidate_depth(&mut self) {
        self.depth.fill(0);
    }

    pub(super) fn invalidate_stencil(&mut self) {
        self.stencil.fill(0);
    }

    pub(super) fn invalidate_all(&mut self) {
        self.invalidate_color0();
        self.invalidate_depth();
        self.invalidate_stencil();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reference_decode(b: u8) -> f32 {
        let c = b as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn reference_encode_u8(v: f32) -> u8 {
        let encoded = if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (encoded.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
    }

    #[test]
    fn srgb_decode_lut_matches_powf_for_every_byte() {
        // Platform libm `f32::powf` (macOS, glibc, wasm) can round one ULP away from the table.
        const TOLERANCE: i64 = 1;
        for b in 0..=255u8 {
            let want = reference_decode(b);
            let got = srgb_to_linear_u8(b);
            let delta = i64::from(got.to_bits()) - i64::from(want.to_bits());
            assert!(
                delta.abs() <= TOLERANCE,
                "byte {b}: {got} vs {want} ({delta} ULP)"
            );
        }
        assert_eq!(srgb_to_linear_u8(0).to_bits(), 0.0f32.to_bits());
        assert_eq!(srgb_to_linear_u8(255).to_bits(), 1.0f32.to_bits());
    }

    #[test]
    fn linear_to_srgb_matches_powf_across_range_and_edges() {
        for i in 0..=100_000u32 {
            let v = i as f32 / 100_000.0;
            let want = reference_encode_u8(v);
            let got = linear_to_srgb_u8(v);
            assert_eq!(got, want, "v={v} ({:#x})", v.to_bits());
        }
        let edges = [
            -1.0,
            -0.0,
            0.0,
            f32::from_bits(0.0031308f32.to_bits() - 1),
            0.0031308,
            f32::from_bits(0.0031308f32.to_bits() + 1),
            0.5,
            1.0,
            2.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MIN_POSITIVE,
        ];
        for v in edges {
            let want = reference_encode_u8(v);
            let got = linear_to_srgb_u8(v);
            assert_eq!(got, want, "edge v={v:?} ({:#x})", v.to_bits());
        }
    }
}
