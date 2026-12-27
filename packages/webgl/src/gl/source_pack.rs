// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lossless GLSL source packing: a tiny LZSS codec with no dependencies and no `unsafe`.

/// Sources shorter than this stay raw; LZSS framing costs more than it saves.
const MIN_PACK_BYTES: usize = 256;

/// Sliding-window size for back-references, encoded as a 12-bit distance.
const WINDOW: usize = 4096;

/// Longest back-reference the token format can encode.
const MAX_MATCH: usize = 258;

/// Shortest match worth a token: a match costs two bytes plus one flag bit.
const MIN_MATCH: usize = 4;

/// Matches this long or longer carry their length in a third token byte.
const LONG_MATCH: usize = 19;

/// Bits of the 4-byte match hash table index.
const HASH_BITS: u32 = 12;

/// Hash table slots, one most-recent position per hash.
const HASH_SLOTS: usize = 1 << HASH_BITS;

/// A shader source held either verbatim or as an LZSS stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackedSource {
    Raw(Box<[u8]>),
    Lzss { orig_len: u32, data: Box<[u8]> },
}

impl PackedSource {
    /// Packs `source`, keeping it raw when compression would not shrink it.
    pub fn pack(source: &str) -> Self {
        let bytes = source.as_bytes();
        if bytes.len() < MIN_PACK_BYTES || bytes.len() > u32::MAX as usize {
            return Self::Raw(bytes.into());
        }
        let packed = compress(bytes);
        if packed.len() >= bytes.len() {
            return Self::Raw(bytes.into());
        }
        Self::Lzss {
            orig_len: bytes.len() as u32,
            data: packed.into_boxed_slice(),
        }
    }

    /// Rebuilds the exact source text; every packed byte round-trips unchanged.
    pub fn unpack(&self) -> String {
        let bytes = match self {
            Self::Raw(bytes) => bytes.to_vec(),
            Self::Lzss { orig_len, data } => decompress(data, *orig_len as usize),
        };
        String::from_utf8(bytes).expect("packed source is valid UTF-8")
    }

    /// Retained heap bytes: the payload only, so the counter matches `Box<[u8]>` exactly.
    pub fn heap_bytes(&self) -> usize {
        match self {
            Self::Raw(bytes) => bytes.len(),
            Self::Lzss { data, .. } => data.len(),
        }
    }
}

/// Most recent position (stored biased by one) for one 4-byte sequence.
fn hash_at(bytes: &[u8], index: usize) -> usize {
    let word = u32::from_le_bytes([
        bytes[index],
        bytes[index + 1],
        bytes[index + 2],
        bytes[index + 3],
    ]);
    (word.wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize
}

/// Longest match between `start` and `index`, bounded by the window and the token format.
fn match_len(bytes: &[u8], start: usize, index: usize) -> usize {
    let limit = (bytes.len() - index).min(MAX_MATCH);
    let mut len = 0;
    while len < limit && bytes[start + len] == bytes[index + len] {
        len += 1;
    }
    len
}

fn compress(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut table = vec![0u32; HASH_SLOTS];
    let mut index = 0;
    let mut flag_pos = 0;
    let mut flag_bit = 0u8;
    let mut flags = 0u8;
    while index < bytes.len() {
        if flag_bit == 0 {
            flag_pos = out.len();
            out.push(0);
        }
        let mut matched = 0;
        let mut distance = 0;
        if index + MIN_MATCH <= bytes.len() {
            let hash = hash_at(bytes, index);
            let candidate = table[hash];
            table[hash] = (index + 1) as u32;
            if candidate != 0 {
                let start = (candidate - 1) as usize;
                if start < index && index - start <= WINDOW {
                    let len = match_len(bytes, start, index);
                    if len >= MIN_MATCH {
                        matched = len;
                        distance = index - start;
                    }
                }
            }
        }
        if matched >= MIN_MATCH {
            let nibble = if matched < LONG_MATCH {
                (matched - MIN_MATCH) as u16
            } else {
                15
            };
            let token = ((distance - 1) as u16 & 0x0FFF) | (nibble << 12);
            out.extend_from_slice(&token.to_le_bytes());
            if matched >= LONG_MATCH {
                out.push((matched - LONG_MATCH) as u8);
            }
            // Index the skipped positions so later text can still find them.
            for skipped in index + 1..index + matched {
                if skipped + MIN_MATCH <= bytes.len() {
                    let hash = hash_at(bytes, skipped);
                    table[hash] = (skipped + 1) as u32;
                }
            }
            flags |= 1 << flag_bit;
            index += matched;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
        flag_bit += 1;
        if flag_bit == 8 {
            out[flag_pos] = flags;
            flag_bit = 0;
            flags = 0;
        }
    }
    if flag_bit != 0 {
        out[flag_pos] = flags;
    }
    out
}

fn decompress(data: &[u8], orig_len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(orig_len);
    let mut pos = 0;
    while pos < data.len() && out.len() < orig_len {
        let flags = data[pos];
        pos += 1;
        for bit in 0..8 {
            if pos >= data.len() || out.len() >= orig_len {
                break;
            }
            if flags & (1 << bit) == 0 {
                out.push(data[pos]);
                pos += 1;
                continue;
            }
            let (Some(&low), Some(&high)) = (data.get(pos), data.get(pos + 1)) else {
                return out;
            };
            let token = u16::from_le_bytes([low, high]);
            pos += 2;
            let distance = (token & 0x0FFF) as usize + 1;
            let nibble = (token >> 12) as usize;
            let len = if nibble == 15 {
                let Some(&extra) = data.get(pos) else {
                    return out;
                };
                pos += 1;
                LONG_MATCH + extra as usize
            } else {
                MIN_MATCH + nibble
            };
            let Some(start) = out.len().checked_sub(distance) else {
                return out;
            };
            // Copy one byte at a time so overlapping matches repeat their pattern.
            for offset in 0..len {
                if out.len() >= orig_len {
                    break;
                }
                out.push(out[start + offset]);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::PackedSource;

    /// Deterministic printable ASCII, which has few 4-byte repeats and stays valid UTF-8.
    fn incompressible(len: usize) -> String {
        let mut state = 0x2545_F491u32;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (0x20 + (state % 0x5F) as u8) as char
            })
            .collect()
    }

    /// A Three.js/MapLibre-shaped fragment shader: long, indented, and highly repetitive.
    fn realistic_glsl() -> String {
        let mut src = String::from(
            "#version 300 es\nprecision highp float;\n\
             #define PI 3.141592653589793\n#define SATURATE(x) clamp(x, 0.0, 1.0)\n\
             in vec3 v_view_position;\nin vec2 v_uv;\nin vec3 v_normal;\n\
             out vec4 fragColor;\n\
             uniform sampler2D u_diffuse;\nuniform sampler2D u_normal_map;\n\
             uniform sampler2D u_shadow_map;\nuniform vec4 u_tint;\n\
             uniform vec3 u_light_direction;\nuniform vec3 u_light_color;\n\
             uniform mat4 u_shadow_matrix;\nuniform float u_roughness;\n\
             uniform float u_metallic;\nuniform float u_exposure;\n",
        );
        for index in 0..12 {
            src.push_str(&format!(
                "uniform vec4 u_layer_{index};\nuniform sampler2D u_layer_tex_{index};\n"
            ));
        }
        src.push_str("vec3 fresnel(vec3 f0, float cos_theta) {\n    return f0 + (1.0 - f0) * pow(1.0 - cos_theta, 5.0);\n}\n");
        for index in 0..6 {
            src.push_str(&format!(
                "float layer_{index}(vec2 uv, vec3 normal) {{\n\
                 \x20   vec3 n = normalize(normal + vec3({index}.0, 0.0, 0.0));\n\
                 \x20   vec4 texel = texture(u_layer_tex_{index}, uv);\n\
                 \x20   float ndotl = max(dot(n, normalize(u_light_direction)), 0.0);\n\
                 \x20   float shadow = texture(u_shadow_map, uv).r;\n\
                 \x20   vec3 f = fresnel(vec3(u_metallic), ndotl);\n\
                 \x20   return SATURATE(ndotl * shadow * texel.a * u_roughness) + f.r;\n\
                 }}\n"
            ));
        }
        src.push_str("void main() {\n    vec2 uv = v_uv;\n    vec3 color = texture(u_diffuse, uv).rgb;\n    vec3 normal = texture(u_normal_map, uv).xyz * 2.0 - 1.0;\n    color += layer_0(uv, normal) * u_layer_0.rgb;\n");
        for index in 1..6 {
            src.push_str(&format!(
                "    color += layer_{index}(uv, normal) * u_layer_{index}.rgb;\n"
            ));
        }
        src.push_str(
            "    color *= u_tint.rgb * u_light_color;\n    color = vec3(1.0) - exp(-color * u_exposure);\n    fragColor = vec4(color, 1.0);\n}\n",
        );
        src
    }

    fn round_trip(source: &str) {
        let packed = PackedSource::pack(source);
        assert_eq!(packed.unpack(), source);
        assert_eq!(packed.unpack().len(), source.len());
        assert!(
            packed.heap_bytes() <= source.len(),
            "packing grew {} B",
            source.len()
        );
    }

    #[test]
    fn round_trips_sources_at_every_threshold() {
        round_trip("");
        round_trip("a");
        round_trip(&"x".repeat(255));
        round_trip(&"x".repeat(256));
        round_trip(&"x".repeat(257));
        round_trip(&"uniform float u;\n".repeat(4096));
        round_trip(&incompressible(4096));
        round_trip(&realistic_glsl());
    }

    #[test]
    fn incompressible_sources_stay_raw() {
        let source = incompressible(4096);
        let packed = PackedSource::pack(&source);
        assert!(
            matches!(packed, PackedSource::Raw(_)),
            "pseudo-random text was compressed"
        );
        assert_eq!(packed.heap_bytes(), source.len());
    }

    #[test]
    fn repetitive_sources_shrink_well_below_half() {
        let source = "uniform vec4 u_color;\nvoid main(){gl_FragColor = u_color;}\n".repeat(64);
        let packed = PackedSource::pack(&source);
        assert!(
            matches!(packed, PackedSource::Lzss { .. }),
            "repetitive text stayed raw"
        );
        assert!(
            packed.heap_bytes() * 4 < source.len(),
            "only {} B",
            packed.heap_bytes()
        );
    }

    #[test]
    fn realistic_glsl_compresses_at_least_two_and_a_half_times() {
        let source = realistic_glsl();
        assert!(
            source.len() > 2048,
            "test shader is only {} B",
            source.len()
        );
        let packed = PackedSource::pack(&source);
        assert_eq!(packed.unpack(), source);
        let ratio = source.len() as f64 / packed.heap_bytes() as f64;
        assert!(ratio >= 2.5, "ratio {ratio:.2}x on {} B", source.len());
    }
}
