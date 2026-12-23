// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOM-Parsing dynamic-markup argument coercion used by Document.write and writeln.

export function coerceWriteMarkup(args: readonly unknown[], newline: boolean = false): string {
  let out = "";
  for (const arg of args) out += String(arg);
  return newline ? `${out}\n` : out;
}
