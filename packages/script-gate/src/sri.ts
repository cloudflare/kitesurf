// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parses SRI metadata and checks fetched script bytes against its digests.

export type SriAlgorithm = "sha256" | "sha384" | "sha512";

export interface SriMetadataEntry {
  algorithm: SriAlgorithm;
  digest: string;
}

const ALGORITHM_STRENGTH: readonly SriAlgorithm[] = ["sha256", "sha384", "sha512"];

interface SubtleDigest {
  digest(algorithm: string, data: Uint8Array): Promise<ArrayBuffer>;
}

function subtleCrypto(): SubtleDigest | null {
  const cryptoApi = (globalThis as { crypto?: { subtle?: SubtleDigest } }).crypto;
  return cryptoApi?.subtle ?? null;
}

const SUBTLE_NAME: Record<SriAlgorithm, string> = {
  sha256: "SHA-256",
  sha384: "SHA-384",
  sha512: "SHA-512",
};

const SRI_WHITESPACE = /[\t\n\f\r ]+/;
const BASE64_DIGEST_PATTERN = /^[A-Za-z0-9+/\-_]+={0,2}$/;

// SRI §3.3.1 option-expression = 1*( VCHAR ): every `?option` segment must be non-empty
// printable ASCII (0x21..0x7E).
function isValidSriOptions(options: string): boolean {
  if (options === "") return false;
  for (let index = 0; index < options.length; index++) {
    const code = options.charCodeAt(index);
    if (code < 0x21 || code > 0x7e) return false;
  }
  return true;
}

export function parseIntegrity(attribute: string | null | undefined): SriMetadataEntry[] {
  if (!attribute) return [];
  const entries: SriMetadataEntry[] = [];
  for (const token of attribute.split(SRI_WHITESPACE)) {
    if (!token) continue;
    const question = token.indexOf("?");
    if (question >= 0) {
      const options = token.slice(question + 1).split("?");
      if (!options.every(isValidSriOptions)) continue;
    }
    const noOptions = question < 0 ? token : token.slice(0, question);
    const dash = noOptions.indexOf("-");
    if (dash <= 0) continue;
    const normalizedAlgorithm = noOptions.slice(0, dash).toLowerCase();
    const algorithm = ALGORITHM_STRENGTH.find((candidate) => candidate === normalizedAlgorithm);
    const digest = noOptions.slice(dash + 1);
    if (!algorithm || !digest) continue;
    // Validate base64/base64url grammar BEFORE strongest-algorithm selection so a malformed
    // stronger token (e.g. `sha512-bad! sha256-<valid>`) cannot erase a valid weaker digest.
    // Grammar-valid tokens whose length cannot decode (e.g. `sha256-AAAAA`) stay in the set so
    // `integrityMatches` fails closed rather than dropping metadata and allowing the load.
    if (!BASE64_DIGEST_PATTERN.test(digest)) continue;
    entries.push({ algorithm, digest });
  }
  if (entries.length === 0) return [];
  let strongestRank = 0;
  for (const entry of entries) {
    const rank = ALGORITHM_STRENGTH.indexOf(entry.algorithm);
    if (rank > strongestRank) strongestRank = rank;
  }
  const strongestAlgorithm = ALGORITHM_STRENGTH[strongestRank];
  // A weaker digest must not authorize bytes when stronger metadata is present.
  return entries.filter((entry) => entry.algorithm === strongestAlgorithm);
}

function decodeBase64(value: string): Uint8Array | null {
  const BASE64_QUANTUM_LENGTH = 4;
  const BASE64_INVALID_PADDING_REMAINDER = 1;
  let normalizedBase64 = value.replace(/-/g, "+").replace(/_/g, "/").replace(/\s+/g, "");
  const paddingLength = normalizedBase64.length % BASE64_QUANTUM_LENGTH;
  if (paddingLength === BASE64_INVALID_PADDING_REMAINDER) return null;
  if (paddingLength !== 0) {
    normalizedBase64 += "=".repeat(BASE64_QUANTUM_LENGTH - paddingLength);
  }
  try {
    const binaryString = atob(normalizedBase64);
    const decodedBytes = new Uint8Array(binaryString.length);
    for (let byteIndex = 0; byteIndex < binaryString.length; byteIndex++) {
      decodedBytes[byteIndex] = binaryString.charCodeAt(byteIndex);
    }
    return decodedBytes;
  } catch {
    return null;
  }
}

function bytesEqual(left: Uint8Array, right: Uint8Array): boolean {
  if (left.length !== right.length) return false;
  let difference = 0;
  for (let byteIndex = 0; byteIndex < left.length; byteIndex++) {
    difference |= (left[byteIndex] as number) ^ (right[byteIndex] as number);
  }
  return difference === 0;
}

async function digestBytes(bytes: Uint8Array, algorithm: SriAlgorithm): Promise<Uint8Array | null> {
  const subtle = subtleCrypto();
  if (!subtle) return null;
  try {
    // Snapshot before WebCrypto yields so caller mutation cannot change the digest input.
    const copy = new Uint8Array(bytes.length);
    copy.set(bytes);
    return new Uint8Array(await subtle.digest(SUBTLE_NAME[algorithm], copy));
  } catch {
    return null;
  }
}

export async function integrityMatches(
  bytes: Uint8Array,
  metadata: readonly SriMetadataEntry[],
): Promise<boolean> {
  const strongest = metadata[0];
  if (!strongest) return true;
  const actual = await digestBytes(bytes, strongest.algorithm);
  if (actual === null) return false;
  for (const entry of metadata) {
    const expected = decodeBase64(entry.digest);
    if (expected && bytesEqual(actual, expected)) return true;
  }
  return false;
}

export async function digestBase64(
  bytes: Uint8Array,
  algorithm: SriAlgorithm,
): Promise<string | null> {
  const digest = await digestBytes(bytes, algorithm);
  if (digest === null) return null;
  try {
    let binaryString = "";
    for (const byte of digest) binaryString += String.fromCharCode(byte);
    return `${algorithm}-${btoa(binaryString)}`;
  } catch {
    return null;
  }
}
