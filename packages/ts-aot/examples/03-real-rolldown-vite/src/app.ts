// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

export function sumSquares(n: number): number {
  let acc: number = 0;
  for (let i: number = 1; i <= n; i++) {
    acc = (acc + Math.imul(i, i)) | 0;
  }
  return acc;
}

sumSquares(1000);
