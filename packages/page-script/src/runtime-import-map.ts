// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Runtime import maps for dynamically inserted <script type="importmap"> elements.
// HTML §8.1.6.5: maps merge in registration order; the first rule for a key persists, and a rule
// that would cover a module already resolved is dropped.

export interface RuntimeImportMap {
  readonly imports: Map<string, string | null>;
  readonly scopes: Map<string, Map<string, string | null>>;
  readonly integrity: Map<string, string>;
}

type Mappings = Map<string, string | null>;
type ResolvedImportRecord = readonly [referrer: string, specifier: string];

// One document's runtime import maps share this budget: pathological JSON cannot make resolution
// super-linear in the document's lifetime.
const MAX_IMPORT_MAP_ENTRIES = 10_000;
// A prefix rule only applies to a bare specifier or one of these schemes, as in the bake's
// resolver.
const SPECIAL_SCHEMES = new Set(["ftp:", "file:", "http:", "https:", "ws:", "wss:"]);
const IMPORT_MAP_KEYS = new Set(["imports", "scopes", "integrity"]);

const activeImportMap: RuntimeImportMap = {
  imports: new Map(),
  scopes: new Map(),
  integrity: new Map(),
};
// HTML §8.1.6.5: resolved (referrer, normalizedSpecifier) pairs stay immutable across later maps.
const resolvedImportSpecifiers = new Set<string>();
const resolvedImportPrefixes = new Set<string>();
const resolvedImportRecords = new Map<string, ResolvedImportRecord>();

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function tryParseUrl(value: string, baseUrl?: string): URL | null {
  try {
    return baseUrl === undefined ? new URL(value) : new URL(value, baseUrl);
  } catch {
    return null;
  }
}

// A URL-like value parses against the document base; anything else must parse as an absolute
// URL. A bare specifier does not parse, so it stays verbatim and is never percent-normalized.
function parseUrlLike(value: string, baseUrl: string): URL | null {
  const urlLike = value.startsWith("/") || value.startsWith("./") || value.startsWith("../");
  return tryParseUrl(value, urlLike ? baseUrl : undefined);
}

function byDescendingCodeUnits(a: string, b: string): number {
  if (a === b) return 0;
  return a < b ? 1 : -1;
}

// Most-specific prefix first, so the first matching key is the longest one.
function sortKeysDescending<V>(map: Map<string, V>): Map<string, V> {
  const sorted = [...map.entries()].sort((a, b) => byDescendingCodeUnits(a[0], b[0]));
  map.clear();
  for (const [key, value] of sorted) map.set(key, value);
  return map;
}

// Charges one entry against the document-wide import map budget; false stops the parse.
function chargeEntry(budget: { entries: number }, warnings: string[]): boolean {
  if (budget.entries >= MAX_IMPORT_MAP_ENTRIES) {
    warnings.push("Import map entry limit reached; the remaining entries are ignored.");
    return false;
  }
  budget.entries++;
  return true;
}

function parseSpecifierMap(
  raw: unknown,
  baseUrl: string,
  budget: { entries: number },
  warnings: string[],
): Mappings {
  const out: Mappings = new Map();
  if (raw === undefined) return out;
  if (!isPlainObject(raw)) throw new TypeError("Import map specifier map must be an object.");
  for (const [rawKey, rawValue] of Object.entries(raw)) {
    if (rawKey === "") {
      warnings.push("An import map specifier key must not be empty.");
      continue;
    }
    if (!chargeEntry(budget, warnings)) break;
    const key = parseUrlLike(rawKey, baseUrl)?.href ?? rawKey;
    const address =
      typeof rawValue === "string" ? (parseUrlLike(rawValue, baseUrl)?.href ?? null) : null;
    if (typeof rawValue !== "string") {
      warnings.push(`The import map value for "${rawKey}" is not a string.`);
    } else if (address === null) {
      warnings.push(`The import map address for "${rawKey}" is not a URL.`);
    }
    const validAddress =
      address !== null && key.endsWith("/") && !address.endsWith("/") ? null : address;
    if (validAddress !== address) {
      warnings.push(`The import map prefix "${rawKey}" must map to a URL ending in "/".`);
    }
    // Two raw keys can normalize to one key; the first wins, as in HTML's normalize step.
    if (!out.has(key)) out.set(key, validAddress);
  }
  return sortKeysDescending(out);
}

function parseScopes(
  raw: unknown,
  baseUrl: string,
  budget: { entries: number },
  warnings: string[],
): Map<string, Mappings> {
  const out = new Map<string, Mappings>();
  if (raw === undefined) return out;
  if (!isPlainObject(raw)) throw new TypeError("Import map scopes must be an object.");
  for (const [rawScope, rawMappings] of Object.entries(raw)) {
    if (!isPlainObject(rawMappings)) {
      throw new TypeError(`The import map scope "${rawScope}" must be an object.`);
    }
    if (!chargeEntry(budget, warnings)) break;
    const scope = tryParseUrl(rawScope, baseUrl)?.href;
    if (scope === undefined) {
      warnings.push(`The import map scope "${rawScope}" is not a URL.`);
      continue;
    }
    out.set(scope, parseSpecifierMap(rawMappings, baseUrl, budget, warnings));
  }
  return sortKeysDescending(out);
}

function parseIntegrityMap(
  raw: unknown,
  baseUrl: string,
  budget: { entries: number },
  warnings: string[],
): Map<string, string> {
  const out = new Map<string, string>();
  if (raw === undefined) return out;
  if (!isPlainObject(raw)) throw new TypeError("Import map integrity must be an object.");
  for (const [rawUrl, rawIntegrity] of Object.entries(raw)) {
    if (!chargeEntry(budget, warnings)) break;
    const url = parseUrlLike(rawUrl, baseUrl)?.href ?? null;
    if (url === null) {
      warnings.push(`The import map integrity key "${rawUrl}" is not a URL.`);
    } else if (typeof rawIntegrity !== "string") {
      warnings.push(`The import map integrity value for "${rawUrl}" is not a string.`);
    } else {
      out.set(url, rawIntegrity);
    }
  }
  return out;
}

export interface ParsedImportMap {
  readonly map: RuntimeImportMap;
  readonly warnings: string[];
}

export function parseImportMapJson(source: string, baseUrl: string): ParsedImportMap {
  let parsed: unknown;
  try {
    parsed = JSON.parse(source);
  } catch {
    parsed = null;
  }
  if (!isPlainObject(parsed)) throw new TypeError("Import map JSON must be a JSON object.");
  const warnings = Object.keys(parsed)
    .filter((key) => !IMPORT_MAP_KEYS.has(key))
    .map((key) => `The import map key "${key}" is not recognized.`);
  const budget = { entries: 0 };
  return {
    map: {
      imports: parseSpecifierMap(parsed.imports, baseUrl, budget, warnings),
      scopes: parseScopes(parsed.scopes, baseUrl, budget, warnings),
      integrity: parseIntegrityMap(parsed.integrity, baseUrl, budget, warnings),
    },
    warnings,
  };
}

// A rule covers a specifier when it matches exactly or as a trailing-slash prefix.
function claimedByResolvedRule(key: string): boolean {
  if (resolvedImportSpecifiers.has(key)) return true;
  return key.endsWith("/") && resolvedImportPrefixes.has(key);
}

function scopeMatchesReferrer(scope: string, referrer: string): boolean {
  return scope === referrer || (scope.endsWith("/") && referrer.startsWith(scope));
}

export function recordResolvedModuleSpecifier(specifier: string, referrerUrl: string): void {
  const normalized = parseUrlLike(specifier, referrerUrl)?.href ?? specifier;
  if (resolvedImportSpecifiers.size < MAX_IMPORT_MAP_ENTRIES) {
    resolvedImportSpecifiers.add(normalized);
    // Index every trailing-slash prefix once so a later rule is a set lookup, not a full scan.
    let slash = normalized.indexOf("/");
    while (slash >= 0) {
      resolvedImportPrefixes.add(normalized.slice(0, slash + 1));
      slash = normalized.indexOf("/", slash + 1);
    }
  }
  if (resolvedImportRecords.size < MAX_IMPORT_MAP_ENTRIES) {
    resolvedImportRecords.set(`${referrerUrl}\0${normalized}`, [referrerUrl, normalized]);
  }
}

function mergeIntoActive(incoming: RuntimeImportMap): void {
  for (const [key, address] of incoming.imports) {
    if (!activeImportMap.imports.has(key) && !claimedByResolvedRule(key)) {
      activeImportMap.imports.set(key, address);
    }
  }
  sortKeysDescending(activeImportMap.imports);
  const resolvedRecords = [...resolvedImportRecords.values()];
  for (const [scope, mappings] of incoming.scopes) {
    const scopesAtCap = activeImportMap.scopes.size >= MAX_IMPORT_MAP_ENTRIES;
    if (scopesAtCap && !activeImportMap.scopes.has(scope)) continue;
    const existing = activeImportMap.scopes.get(scope) ?? new Map<string, string | null>();
    activeImportMap.scopes.set(scope, existing);
    // An empty scope has no rule to filter, so skip the scan over resolved records.
    const resolvedInScope =
      mappings.size === 0
        ? []
        : resolvedRecords.filter(([referrer]) => scopeMatchesReferrer(scope, referrer));
    for (const [key, address] of mappings) {
      if (existing.has(key)) continue;
      if (resolvedInScope.some(([, specifier]) => scopeMatchesReferrer(key, specifier))) continue;
      existing.set(key, address);
    }
    sortKeysDescending(existing);
  }
  sortKeysDescending(activeImportMap.scopes);
  for (const [url, integrity] of incoming.integrity) {
    if (activeImportMap.integrity.has(url)) continue;
    if (activeImportMap.integrity.size >= MAX_IMPORT_MAP_ENTRIES) break;
    activeImportMap.integrity.set(url, integrity);
  }
}

export function registerRuntimeImportMap(source: string, baseUrl: string): ParsedImportMap {
  const result = parseImportMapJson(source, baseUrl);
  mergeIntoActive(result.map);
  return result;
}

function resolveInSpecifierMap(
  normalized: string,
  asUrl: URL | null,
  mappings: ReadonlyMap<string, string | null>,
): string | null | undefined {
  // A key present with a null address blocks the specifier.
  if (mappings.has(normalized)) return mappings.get(normalized) ?? null;
  if (asUrl !== null && !SPECIAL_SCHEMES.has(asUrl.protocol)) return undefined;
  for (const [key, address] of mappings) {
    if (!key.endsWith("/") || !normalized.startsWith(key)) continue;
    if (address === null) return null;
    const resolved = tryParseUrl(normalized.slice(key.length), address)?.href;
    // A relative address must not backtrack past its mapped prefix: "safe/../secret.js" is
    // blocked rather than resolved outside the prefix.
    return resolved?.startsWith(address) ? resolved : null;
  }
  return undefined;
}

function resolveInMap(
  specifier: string,
  referrerUrl: string,
  map: RuntimeImportMap,
): string | null {
  const asUrl = parseUrlLike(specifier, referrerUrl);
  const normalized = asUrl ? asUrl.href : specifier;
  for (const [scope, mappings] of map.scopes) {
    if (!scopeMatchesReferrer(scope, referrerUrl)) continue;
    const resolved = resolveInSpecifierMap(normalized, asUrl, mappings);
    if (resolved === undefined) continue;
    if (resolved === null) throw new TypeError("Import map blocked module specifier: " + specifier);
    return resolved;
  }
  const mapped = resolveInSpecifierMap(normalized, asUrl, map.imports);
  if (mapped === undefined) return null;
  if (mapped === null) throw new TypeError("Import map blocked module specifier: " + specifier);
  return mapped;
}

// null means no runtime import map was registered or it has no rule for the specifier, so the
// caller falls back to the bake-time map.
export function resolveActiveRuntimeImportMap(
  specifier: string,
  referrerUrl: string,
): string | null {
  return resolveInMap(specifier, referrerUrl, activeImportMap);
}

export function getActiveImportMapIntegrity(url: string): string | null {
  return activeImportMap.integrity.get(url) ?? null;
}

export function resetRuntimeImportMap(): void {
  activeImportMap.imports.clear();
  activeImportMap.scopes.clear();
  activeImportMap.integrity.clear();
  resolvedImportRecords.clear();
  resolvedImportSpecifiers.clear();
  resolvedImportPrefixes.clear();
}
