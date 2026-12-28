// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

/**
 * A small generator with a seed, so that both engines and both visits see known data.
 * @returns {() => number}
 */
export function randomFrom(seed) {
  let state = seed * 2654435761 + 1;
  return () => {
    state = (Math.imul(state ^ (state >>> 15), 2246822519) + 0x9e3779b9) | 0;
    return ((state ^ (state >>> 13)) >>> 0) / 4294967296;
  };
}

/** Short enough to print, long enough to notice a difference. @returns {string} */
export function checksum(text) {
  let hash = 5381;
  for (let i = 0; i < text.length; i++) hash = (Math.imul(hash, 33) ^ text.charCodeAt(i)) | 0;
  return `${(hash >>> 0).toString(16)}:${text.length}`;
}

const WORDS =
  "amber basin cedar delta ember fjord grove harbor island jasper kelp lagoon meadow nectar".split(
    " ",
  );
/** @returns {string} */
export const words = (random, count) =>
  Array.from({ length: count }, () => WORDS[Math.floor(random() * WORDS.length)]).join(" ");
