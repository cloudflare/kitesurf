// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Backend seam and Wasm ABI custom section helpers shared across backends (Gale-Wind AOT now,
//! WasmGC + JS String Builtins in Phase 5).

use crate::ir::ModuleIr;

/// Current Kitesurf Gale-Wind AOT ABI version (`ks.abi` custom section payload).
pub const KS_ABI_VERSION: u32 = 1;
/// Custom section name stamped into `.gale.wasm` artifacts.
pub const KS_ABI_SECTION: &str = "ks.abi";
/// Custom section name embedding Gale link metadata inside self-contained `.gale.wasm` bundles.
pub const KS_META_SECTION: &str = "ks.meta";

/// Common trait implemented by all AOT codegen backends off `ts-aot-ir`.
pub trait AotBackend {
    type Artifact;

    /// Stable backend identifier (e.g. `"gale-wind-v1"`, `"wasmgc-v1"`).
    fn name(&self) -> &'static str;

    /// Lowers a validated, optimized `ModuleIr` into the backend's target artifact.
    fn emit(&self, module: &ModuleIr) -> Result<Self::Artifact, String>;
}

/// Appends a standard Wasm custom section (`id = 0`, `name`, `payload`) to `wasm`.
pub fn append_custom_section(wasm: &mut Vec<u8>, name: &str, payload: &[u8]) {
    let mut body = Vec::with_capacity(name.len() + payload.len() + 8);
    write_uleb(&mut body, name.len() as u64);
    body.extend_from_slice(name.as_bytes());
    body.extend_from_slice(payload);
    wasm.push(0x00);
    write_uleb(wasm, body.len() as u64);
    wasm.extend_from_slice(&body);
}

/// Appends the `ks.abi` custom section encoding `version` as an unsigned LEB128 integer.
pub fn append_abi_section(wasm: &mut Vec<u8>, version: u32) {
    let mut payload = Vec::with_capacity(5);
    write_uleb(&mut payload, u64::from(version));
    append_custom_section(wasm, KS_ABI_SECTION, &payload);
}

/// Appends the `ks.meta` custom section containing Gale link metadata bytes.
pub fn append_meta_section(wasm: &mut Vec<u8>, meta: &[u8]) {
    append_custom_section(wasm, KS_META_SECTION, meta);
}

/// Reads the raw payload of a named custom section from a Wasm binary.
pub fn read_custom_section<'a>(wasm: &'a [u8], want: &str) -> Option<&'a [u8]> {
    if wasm.len() < 8 || &wasm[..4] != b"\0asm" {
        return None;
    }
    let mut pos = 8;
    while pos < wasm.len() {
        let id = wasm[pos];
        pos += 1;
        let len = read_uleb(wasm, &mut pos)? as usize;
        let end = pos.checked_add(len)?;
        if end > wasm.len() {
            return None;
        }
        if id == 0 {
            let mut cur = pos;
            let name_len = read_uleb(wasm, &mut cur)? as usize;
            let name_end = cur.checked_add(name_len)?;
            if name_end <= end && &wasm[cur..name_end] == want.as_bytes() {
                return Some(&wasm[name_end..end]);
            }
        }
        pos = end;
    }
    None
}

/// Reads the `ks.abi` custom section version from a Wasm binary, if present.
pub fn read_abi_version(wasm: &[u8]) -> Option<u32> {
    let payload = read_custom_section(wasm, KS_ABI_SECTION)?;
    let mut pos = 0;
    read_uleb(payload, &mut pos).and_then(|v| u32::try_from(v).ok())
}

/// Reads the embedded `ks.meta` custom section payload from a self-contained `.gale.wasm`.
pub fn read_meta_section(wasm: &[u8]) -> Option<&[u8]> {
    read_custom_section(wasm, KS_META_SECTION)
}

fn write_uleb(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        out.push(if value == 0 { byte } else { byte | 0x80 });
        if value == 0 {
            return;
        }
    }
}

fn read_uleb(bytes: &[u8], pos: &mut usize) -> Option<u64> {
    let mut out = 0u64;
    let mut shift = 0u32;
    while *pos < bytes.len() && shift < 64 {
        let byte = bytes[*pos];
        *pos += 1;
        out |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Some(out);
        }
        shift += 7;
    }
    None
}
