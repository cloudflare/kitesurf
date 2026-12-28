// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Pure-JS reader for Kitesurf's `ks.abi` and `ks.meta` custom WebAssembly sections.

export const KS_ABI_VERSION = 1;
export const KS_ABI_SECTION = "ks.abi";
export const KS_META_SECTION = "ks.meta";

const decoder = new TextDecoder();

/**
 * Reads an unsigned LEB128 integer from `bytes` starting at `state.pos`.
 * @param {Uint8Array} bytes
 * @param {{ pos: number }} state
 * @returns {number | null}
 */
function readUleb(bytes, state) {
  let out = 0;
  let shift = 0;
  while (state.pos < bytes.length && shift < 35) {
    const byte = bytes[state.pos++];
    out |= (byte & 0x7f) << shift;
    if ((byte & 0x80) === 0) return out >>> 0;
    shift += 7;
  }
  return null;
}

/**
 * Reads a named custom section (`id = 0`) from a WebAssembly binary.
 * @param {Uint8Array} bytes
 * @param {string} want
 * @returns {Uint8Array | null}
 */
export function readCustomSection(bytes, want) {
  if (
    bytes.length < 8 ||
    bytes[0] !== 0x00 ||
    bytes[1] !== 0x61 ||
    bytes[2] !== 0x73 ||
    bytes[3] !== 0x6d
  ) {
    return null;
  }
  const state = { pos: 8 };
  while (state.pos < bytes.length) {
    const id = bytes[state.pos++];
    const len = readUleb(bytes, state);
    if (len === null) return null;
    const end = state.pos + len;
    if (end > bytes.length) return null;
    if (id === 0) {
      const inner = { pos: state.pos };
      const nameLen = readUleb(bytes, inner);
      if (nameLen === null) return null;
      const nameEnd = inner.pos + nameLen;
      if (nameEnd <= end && decoder.decode(bytes.subarray(inner.pos, nameEnd)) === want) {
        return bytes.subarray(nameEnd, end);
      }
    }
    state.pos = end;
  }
  return null;
}

/**
 * Reads the `ks.abi` integer version from a `.gale.wasm` binary, or null if absent.
 * @param {Uint8Array} bytes
 * @returns {number | null}
 */
export function readKsAbiVersion(bytes) {
  const payload = readCustomSection(bytes, KS_ABI_SECTION);
  if (!payload) return null;
  return readUleb(payload, { pos: 0 });
}

/**
 * Reads the embedded Gale link metadata (`ks.meta`) from a self-contained `.gale.wasm`.
 * @param {Uint8Array} bytes
 * @returns {Uint8Array | null}
 */
export function readKsMetaSection(bytes) {
  return readCustomSection(bytes, KS_META_SECTION);
}
