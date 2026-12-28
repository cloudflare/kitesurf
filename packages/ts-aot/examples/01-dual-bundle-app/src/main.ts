// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { hashAscii } from "./hash.ts";
import { sieveCount } from "./sieve.ts";
import { dotSum } from "./vec.ts";

export function runApp(): string {
  const dot: number = dotSum(20000);
  const primes: number = sieveCount(20000);
  const sample: string = '{"id":1042,"name":"kitesurf_aot","active":true,"score":9876}';
  const hash: number = hashAscii(sample);
  return `${dot}:${primes}:${hash}`;
}

runApp();
