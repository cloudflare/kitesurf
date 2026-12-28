// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

export interface Vec2 {
  x: number;
  y: number;
}

export function dotSum(n: number): number {
  let acc: number = 0.0;
  for (let i: number = 0; i < n; i++) {
    const a: Vec2 = { x: i * 0.5, y: i * 1.5 };
    const b: Vec2 = { x: 2.0, y: 3.0 };
    acc = acc + (a.x * b.x + a.y * b.y);
  }
  return Math.round(acc);
}
