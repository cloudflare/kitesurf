// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

const readNull = () => {
  try {
    return null.x;
  } catch (e) {
    return e.message;
  }
};

// Only V8 starts this message with a capital letter.
export const native = readNull().startsWith('Cannot read');
