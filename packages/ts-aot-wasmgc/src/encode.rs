// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Low-level WasmGC binary encoding helpers (LEB128, sections, GC value/heap types).

pub const VAL_I32: u8 = 0x7F;
pub const VAL_I64: u8 = 0x7E;
pub const VAL_F64: u8 = 0x7C;
pub const VAL_V128: u8 = 0x7B;
pub const VAL_EXTERNREF: u8 = 0x6F;
pub const PACKED_I8: u8 = 0x78;
pub const PACKED_I16: u8 = 0x77;
pub const TYPE_FUNC: u8 = 0x60;
pub const TYPE_STRUCT: u8 = 0x5F;
pub const TYPE_ARRAY: u8 = 0x5E;
pub const REF_NULL: u8 = 0x63;
pub const BLOCK_VOID: u8 = 0x40;

pub fn uleb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        out.push(if value == 0 { byte } else { byte | 0x80 });
        if value == 0 {
            return;
        }
    }
}

pub fn sleb(out: &mut Vec<u8>, mut value: i64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        let done = (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0);
        out.push(if done { byte } else { byte | 0x80 });
        if done {
            return;
        }
    }
}

pub fn write_str(out: &mut Vec<u8>, s: &str) {
    uleb(out, s.len() as u64);
    out.extend_from_slice(s.as_bytes());
}

pub fn write_section(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    if body.is_empty() {
        return;
    }
    out.push(id);
    uleb(out, body.len() as u64);
    out.extend_from_slice(body);
}

pub fn write_ref_null(out: &mut Vec<u8>, type_idx: u32) {
    out.push(REF_NULL);
    sleb(out, i64::from(type_idx));
}

pub fn local_get(out: &mut Vec<u8>, idx: u32) {
    out.push(0x20);
    uleb(out, u64::from(idx));
}

pub fn local_set(out: &mut Vec<u8>, idx: u32) {
    out.push(0x21);
    uleb(out, u64::from(idx));
}

pub fn local_tee(out: &mut Vec<u8>, idx: u32) {
    out.push(0x22);
    uleb(out, u64::from(idx));
}

pub fn i32_const(out: &mut Vec<u8>, value: i32) {
    out.push(0x41);
    sleb(out, i64::from(value));
}

pub fn f64_const(out: &mut Vec<u8>, value: f64) {
    out.push(0x44);
    out.extend_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leb128_encodes_minimal_code_size() {
        let mut out = Vec::new();
        uleb(&mut out, 0);
        assert_eq!(out, [0x00]);
        out.clear();
        uleb(&mut out, 127);
        assert_eq!(out, [0x7F]);
        out.clear();
        uleb(&mut out, 128);
        assert_eq!(out, [0x80, 0x01]);
        out.clear();
        sleb(&mut out, -1);
        assert_eq!(out, [0x7F]);
        out.clear();
        sleb(&mut out, 63);
        assert_eq!(out, [0x3F]);
        out.clear();
        sleb(&mut out, -64);
        assert_eq!(out, [0x40]);
        out.clear();
        sleb(&mut out, 64);
        assert_eq!(out, [0xC0, 0x00]);
        out.clear();
        sleb(&mut out, -65);
        assert_eq!(out, [0xBF, 0x7F]);
    }

    #[test]
    fn local_and_const_encoders_emit_compact_bytes() {
        let mut out = Vec::new();
        local_get(&mut out, 0);
        assert_eq!(out, [0x20, 0x00]);
        out.clear();
        local_set(&mut out, 28);
        assert_eq!(out, [0x21, 0x1C]);
        out.clear();
        local_tee(&mut out, 130);
        assert_eq!(out, [0x22, 0x82, 0x01]);
        out.clear();
        i32_const(&mut out, -1);
        assert_eq!(out, [0x41, 0x7F]);
        out.clear();
        f64_const(&mut out, 1.0);
        assert_eq!(out, [0x44, 0, 0, 0, 0, 0, 0, 0xF0, 0x3F]);
    }

    #[test]
    fn sections_strings_and_reference_types_encode_compactly() {
        let mut out = Vec::new();
        write_section(&mut out, 1, &[]);
        assert!(out.is_empty());
        write_section(&mut out, 1, &[0x01, 0x60]);
        assert_eq!(out, [0x01, 0x02, 0x01, 0x60]);
        out.clear();
        write_str(&mut out, "ab");
        assert_eq!(out, [0x02, b'a', b'b']);
        out.clear();
        write_ref_null(&mut out, 0);
        assert_eq!(out, [REF_NULL, 0x00]);
        out.clear();
        write_ref_null(&mut out, 64);
        assert_eq!(out, [REF_NULL, 0xC0, 0x00]);
    }
}
