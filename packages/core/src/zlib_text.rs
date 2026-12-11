// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Chunked zlib text compression for compact engine-side retention of rarely-read strings.

use std::io::{Cursor, Read, Write};

use flate2::{read::ZlibDecoder, write::ZlibEncoder, Compression};
use wasm_bindgen::prelude::*;

const MAX_READ_CHUNK_BYTES: usize = 256 * 1024;

/// Streaming zlib encoder fed in bounded UTF-8 chunks so wasm memory never holds a full document.
#[wasm_bindgen]
pub struct ZlibTextEncoder {
    encoder: Option<ZlibEncoder<Vec<u8>>>,
}

impl Default for ZlibTextEncoder {
    fn default() -> Self {
        Self::new()
    }
}

#[wasm_bindgen]
impl ZlibTextEncoder {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        Self {
            encoder: Some(ZlibEncoder::new(Vec::new(), Compression::fast())),
        }
    }

    pub fn push(&mut self, chunk: &[u8]) -> Result<(), JsValue> {
        self.push_bytes(chunk).map_err(|e| JsValue::from_str(&e))
    }

    pub fn finish(&mut self) -> Result<Vec<u8>, JsValue> {
        self.finish_bytes().map_err(|e| JsValue::from_str(&e))
    }
}

impl ZlibTextEncoder {
    fn push_bytes(&mut self, chunk: &[u8]) -> Result<(), String> {
        let enc = self
            .encoder
            .as_mut()
            .ok_or_else(|| "zlib encoder already finished".to_string())?;
        enc.write_all(chunk)
            .map_err(|e| format!("zlib compress write: {e}"))
    }

    fn finish_bytes(&mut self) -> Result<Vec<u8>, String> {
        let enc = self
            .encoder
            .take()
            .ok_or_else(|| "zlib encoder already finished".to_string())?;
        enc.finish()
            .map_err(|e| format!("zlib compress finish: {e}"))
    }
}

/// Streaming zlib decoder that yields bounded UTF-8 chunks and enforces a total byte cap.
#[wasm_bindgen]
pub struct ZlibTextDecoder {
    decoder: ZlibDecoder<Cursor<Vec<u8>>>,
    remaining: usize,
    done: bool,
}

#[wasm_bindgen]
impl ZlibTextDecoder {
    #[wasm_bindgen(constructor)]
    pub fn new(input: Vec<u8>, max_bytes: u32) -> Self {
        Self {
            decoder: ZlibDecoder::new(Cursor::new(input)),
            remaining: max_bytes as usize,
            done: false,
        }
    }

    #[wasm_bindgen(js_name = "readChunk")]
    pub fn read_chunk(&mut self, max_chunk_bytes: u32) -> Result<Vec<u8>, JsValue> {
        self.read_next_chunk(max_chunk_bytes as usize)
            .map_err(|e| JsValue::from_str(&e))
    }
}

impl ZlibTextDecoder {
    fn read_next_chunk(&mut self, max_chunk_bytes: usize) -> Result<Vec<u8>, String> {
        if self.done {
            return Ok(Vec::new());
        }
        let target = max_chunk_bytes.clamp(1, MAX_READ_CHUNK_BYTES);
        // Probe one byte past `remaining` so streams larger than the cap fail explicitly.
        let limit = target.min(self.remaining.saturating_add(1));
        let mut buf = vec![0u8; limit];
        let mut filled = 0;
        while filled < limit {
            let n = self
                .decoder
                .read(&mut buf[filled..limit])
                .map_err(|e| format!("zlib decompress: {e}"))?;
            if n == 0 {
                self.done = true;
                break;
            }
            filled += n;
        }
        if filled > self.remaining {
            self.done = true;
            return Err("zlib decompress: output exceeds max_bytes".to_string());
        }
        self.remaining -= filled;
        buf.truncate(filled);
        Ok(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(input: &str, push_size: usize, read_size: usize, max_bytes: u32) -> String {
        let mut enc = ZlibTextEncoder::new();
        for chunk in input.as_bytes().chunks(push_size.max(1)) {
            enc.push_bytes(chunk).expect("push");
        }
        let compressed = enc.finish_bytes().expect("finish");
        let mut dec = ZlibTextDecoder::new(compressed, max_bytes);
        let mut out = Vec::new();
        loop {
            let chunk = dec.read_next_chunk(read_size).expect("read");
            if chunk.is_empty() {
                break;
            }
            out.extend_from_slice(&chunk);
        }
        String::from_utf8(out).expect("utf8")
    }

    #[test]
    fn roundtrips_multichunk_and_unicode() {
        let sample = "<!doctype html><div>café 日本語 🚀</div>".repeat(2000);
        let decoded = roundtrip(&sample, 4096, 1024, sample.len() as u32);
        assert_eq!(decoded, sample);
    }

    #[test]
    fn roundtrips_empty_input() {
        assert_eq!(roundtrip("", 64, 64, 0), "");
    }

    #[test]
    fn rejects_output_above_max_bytes() {
        let mut enc = ZlibTextEncoder::new();
        enc.push_bytes(b"hello world").expect("push");
        let compressed = enc.finish_bytes().expect("finish");
        let mut dec = ZlibTextDecoder::new(compressed, 5);
        let err = dec.read_next_chunk(64).expect_err("should exceed cap");
        assert!(err.contains("exceeds max_bytes"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_corrupt_input() {
        let mut dec = ZlibTextDecoder::new(vec![0x00, 0x01, 0x02, 0x03], 1024);
        assert!(dec.read_next_chunk(64).is_err());
    }
}
