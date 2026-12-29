// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parses SRI metadata and checks fetched script bytes against its digests.

import {
  arrayPush,
  awaitable,
  captureSubtleDigest,
  nativeAtob,
  nativeBtoa,
  NativeUint8Array,
  nonThenable,
  regExpExec,
  stringCharAt,
  stringCharCodeAt,
  stringFromCharCode,
  stringIndexOf,
  stringSlice,
  stringToLowerCase,
  uint8ArraySet,
} from "./intrinsics.ts";

export type SriAlgorithm = "sha256" | "sha384" | "sha512";

export interface SriMetadataEntry {
  algorithm: SriAlgorithm;
  digest: string;
}

const ALGORITHM_STRENGTH: readonly SriAlgorithm[] = ["sha256", "sha384", "sha512"];

const subtleDigest = captureSubtleDigest();

const SUBTLE_NAME: Record<SriAlgorithm, string> = {
  sha256: "SHA-256",
  sha384: "SHA-384",
  sha512: "SHA-512",
};

const WHITESPACE_CHAR = /\s/;

function isSpaceAt(text: string, index: number): boolean {
  return regExpExec(WHITESPACE_CHAR, stringCharAt(text, index)) !== null;
}

function algorithmOf(name: string): SriAlgorithm | null {
  for (let index = 0; index < ALGORITHM_STRENGTH.length; index++) {
    const candidate = ALGORITHM_STRENGTH[index];
    if (candidate === name) return candidate;
  }
  return null;
}

export function parseIntegrity(attribute: string | null | undefined): SriMetadataEntry[] {
  if (!attribute) return [];
  const entries: SriMetadataEntry[] = [];
  let position = 0;
  while (position < attribute.length) {
    while (position < attribute.length && isSpaceAt(attribute, position)) position++;
    const tokenStart = position;
    while (position < attribute.length && !isSpaceAt(attribute, position)) position++;
    if (position === tokenStart) break;
    const token = stringSlice(attribute, tokenStart, position);
    const question = stringIndexOf(token, "?");
    const noOptions = question < 0 ? token : stringSlice(token, 0, question);
    const dash = stringIndexOf(noOptions, "-");
    if (dash <= 0) continue;
    const algorithm = algorithmOf(stringToLowerCase(stringSlice(noOptions, 0, dash)));
    const digest = stringSlice(noOptions, dash + 1);
    if (algorithm === null || digest === "") continue;
    arrayPush(entries, { algorithm, digest });
  }
  if (entries.length === 0) return [];
  let strongestRank = 0;
  for (let entryIndex = 0; entryIndex < entries.length; entryIndex++) {
    const entry = entries[entryIndex];
    if (entry === undefined) continue;
    for (let rank = 0; rank < ALGORITHM_STRENGTH.length; rank++) {
      if (ALGORITHM_STRENGTH[rank] === entry.algorithm && rank > strongestRank) {
        strongestRank = rank;
      }
    }
  }
  const strongestAlgorithm = ALGORITHM_STRENGTH[strongestRank];
  const strongest: SriMetadataEntry[] = [];
  // A weaker digest must not authorize bytes when stronger metadata is present.
  for (let entryIndex = 0; entryIndex < entries.length; entryIndex++) {
    const entry = entries[entryIndex];
    if (entry !== undefined && entry.algorithm === strongestAlgorithm) arrayPush(strongest, entry);
  }
  return strongest;
}

function decodeBase64(value: string): Uint8Array | null {
  const BASE64_QUANTUM_LENGTH = 4;
  const BASE64_INVALID_PADDING_REMAINDER = 1;
  let normalizedBase64 = "";
  for (let valueIndex = 0; valueIndex < value.length; valueIndex++) {
    const character = stringCharAt(value, valueIndex);
    if (character === "-") normalizedBase64 += "+";
    else if (character === "_") normalizedBase64 += "/";
    else if (!isSpaceAt(value, valueIndex)) normalizedBase64 += character;
  }
  const paddingLength = normalizedBase64.length % BASE64_QUANTUM_LENGTH;
  if (paddingLength === BASE64_INVALID_PADDING_REMAINDER) return null;
  if (paddingLength !== 0) {
    for (let padIndex = paddingLength; padIndex < BASE64_QUANTUM_LENGTH; padIndex++) {
      normalizedBase64 += "=";
    }
  }
  try {
    const binaryString = nativeAtob(normalizedBase64);
    const decodedBytes = new NativeUint8Array(binaryString.length);
    for (let byteIndex = 0; byteIndex < binaryString.length; byteIndex++) {
      decodedBytes[byteIndex] = stringCharCodeAt(binaryString, byteIndex);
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
  if (subtleDigest === null) return null;
  try {
    // Snapshot before WebCrypto yields so caller mutation cannot change the digest input.
    const copy = new NativeUint8Array(bytes.length);
    uint8ArraySet(copy, bytes);
    const digest = await awaitable(subtleDigest(SUBTLE_NAME[algorithm], copy));
    return nonThenable(new NativeUint8Array(digest));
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
  const actual = await awaitable(digestBytes(bytes, strongest.algorithm));
  if (actual === null) return false;
  for (let entryIndex = 0; entryIndex < metadata.length; entryIndex++) {
    const entry = metadata[entryIndex];
    if (entry === undefined) continue;
    const expected = decodeBase64(entry.digest);
    if (expected && bytesEqual(actual, expected)) return true;
  }
  return false;
}

export async function digestBase64(
  bytes: Uint8Array,
  algorithm: SriAlgorithm,
): Promise<string | null> {
  const digest = await awaitable(digestBytes(bytes, algorithm));
  if (digest === null) return null;
  try {
    let binaryString = "";
    for (let byteIndex = 0; byteIndex < digest.length; byteIndex++) {
      binaryString += stringFromCharCode(digest[byteIndex] ?? 0);
    }
    return `${algorithm}-${nativeBtoa(binaryString)}`;
  } catch {
    return null;
  }
}
