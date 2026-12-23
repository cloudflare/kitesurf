// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// @ks-declaration-twin for the baked classic-script bucket

export declare function run(): Promise<void>;
export declare const deferSteps: ReadonlyArray<() => Promise<void>> | undefined;
declare const _default: {
  run(): Promise<void>;
  deferSteps?: ReadonlyArray<() => Promise<void>>;
};
export default _default;
