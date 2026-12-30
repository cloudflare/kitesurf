// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

export const textEncoder = new TextEncoder();
export const textDecoder = new TextDecoder();

export const RELOAD_HOOK_BINDING = "__kitesurf_internal_reload__";
export const CONTEXT_DESTROYED_MESSAGE = "Execution context was destroyed.";
export const NAVIGATION_DESTROYED_MESSAGE =
  "Execution context was destroyed, most likely because of a navigation.";
export const FORM_SUBMIT_BINDING = "__kitesurf_internal_form_submit__";

export const MAX_WORKER_IMPORTS = 64;
export const MAX_WORKER_IMPORT_ATTEMPTS = 256;
export const MAX_WORKER_IMPORT_BYTES = 8 * 1024 * 1024;
export const MAX_WORKER_IMPORT_TOTAL_BYTES = 32 * 1024 * 1024;
export const MAX_IMPORT_SCAN_CHARS = 1024 * 1024;
export const MAX_MODULE_SCRIPTS = 128;
export const MAX_MODULE_DEPTH = 32;
export const MAX_MODULE_BYTES = 16 * 1024 * 1024;
export const IMAGE_FETCH_CONCURRENCY = 16;
export const EVENT_STREAM_PREFIX_MS = 300;
export const EVENT_STREAM_PREFIX_BYTES = 65536;
export const STREAM_PARSE_THRESHOLD = 262144;
export const STREAM_PARSE_CHUNK = 256 * 1024;

export const REDIRECT_STATUSES = new Set<number>([301, 302, 303, 307, 308]);
export const MAX_REDIRECTS = 20;
