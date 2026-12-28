// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

export function sieveCount(limit: number): number {
  const flags = new Int32Array(limit);
  let count: number = 0;
  for (let i: number = 2; i < limit; i++) {
    if (flags[i] === 0) {
      count = count + 1;
      let j: number = i + i;
      while (j < limit) {
        flags[j] = 1;
        j = j + i;
      }
    }
  }
  return count;
}
