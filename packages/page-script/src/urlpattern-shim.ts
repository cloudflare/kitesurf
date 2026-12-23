// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Adds the two tentative URLPattern APIs workerd's native implementation lacks:
// URLPattern.compareComponent() and URLPattern.prototype.generate(). test() and exec() stay
// native: only those two methods are added, and the pattern is parsed lazily and cached per
// instance, so a pattern that never calls them costs nothing.

const COMPONENTS = [
  "protocol",
  "username",
  "password",
  "hostname",
  "port",
  "pathname",
  "search",
  "hash",
] as const;

type ComponentName = (typeof COMPONENTS)[number];

type PartType = "fixed-text" | "regexp" | "segment-wildcard" | "full-wildcard";
type PartModifier = "none" | "optional" | "zero-or-more" | "one-or-more";

/** One URLPattern part, as the pattern parser produces it (URLPattern §2.1.3). */
interface Part {
  type: PartType;
  /** Fixed text, or a custom regular expression's source; empty for both wildcard types. */
  value: string;
  /** Group name. Numeric for a group the pattern did not name. */
  name: string;
  /** Whether the pattern named this group, as generate() must refuse anonymous groups. */
  named: boolean;
  prefix: string;
  suffix: string;
  modifier: PartModifier;
}

interface ComponentOptions {
  /** The code point a segment wildcard stops at: "/" for a pathname, "." for a hostname. */
  delimiter: string;
  /** The code point folded into the fixed text before a group, or "". */
  prefix: string;
}

// URLPattern's compare ordering (liburlpattern's PartType and Modifier enums): more restrictive
// values sort later, so fixed text sorts after a wildcard and `none` after every modifier.
const PART_TYPE_RANK: Record<PartType, number> = {
  "full-wildcard": 0,
  "segment-wildcard": 1,
  regexp: 2,
  "fixed-text": 3,
};

const MODIFIER_RANK: Record<PartModifier, number> = {
  "zero-or-more": 0,
  optional: 1,
  "one-or-more": 2,
  none: 3,
};

const EMPTY_FIXED_PART: Part = {
  type: "fixed-text",
  value: "",
  name: "",
  named: false,
  prefix: "",
  suffix: "",
  modifier: "none",
};

// The pattern's parsed parts, per component, only for instances that asked for them.
const partCache = new WeakMap<object, Map<ComponentName, readonly Part[]>>();

const INSTALL_MARKER = Symbol.for("kitesurf.urlPatternShim");

// The full wildcard regexp value liburlpattern recognizes as a full-wildcard part.
const FULL_WILDCARD_REGEXP = ".*";

// liburlpattern's kRegexpSpecialCharacters, used to build the segment wildcard regexp.
const REGEXP_SPECIAL = new Set([
  ".",
  "+",
  "*",
  "?",
  "^",
  "$",
  "{",
  "}",
  "(",
  ")",
  "[",
  "]",
  "|",
  "/",
  "\\",
]);

const STANDARD_SCHEMES = new Set(["ftp", "file", "http", "https", "ws", "wss"]);

// URL canonicalization percent-encode sets, beyond the C0 control set every one implies.
const FRAGMENT_SET = new Set(['"', " ", "<", ">", "`"]);
const QUERY_SET = new Set([" ", '"', "#", "<", ">"]);
const PATH_SET = new Set([" ", '"', "#", "<", ">", "?", "`", "{", "}"]);
const EMPTY_SET: ReadonlySet<string> = new Set();
const USERINFO_SET = new Set([...PATH_SET, "/", ":", ";", "=", "@", "[", "\\", "]", "^", "|"]);

const HOST_FORBIDDEN = /[\u0000\t\n\r #/:<>?@\\^|]/;

interface URLPatternConstructor {
  new (input?: unknown, baseURL?: string, options?: unknown): object;
  readonly prototype: object;
}

interface InstallState {
  readonly getters: Partial<Record<ComponentName, () => string>>;
}

/**
 * Installs compareComponent() and generate() over the realm's native URLPattern. Idempotent: a
 * second install, or a realm whose URLPattern already has compareComponent(), is left alone.
 */
export function installUrlPatternShim(targetGlobal: object): void {
  const value: unknown = Reflect.get(targetGlobal, "URLPattern");
  if (typeof value !== "function") return;
  const ctor = value as URLPatternConstructor;
  if (Reflect.get(ctor, INSTALL_MARKER) === true) return;
  // A native implementation is always better than this shim.
  if (typeof Reflect.get(ctor, "compareComponent") === "function") return;
  const proto: unknown = Reflect.get(ctor, "prototype");
  if (typeof proto !== "object" || proto === null) return;

  const getters: Partial<Record<ComponentName, () => string>> = {};
  for (const component of COMPONENTS) {
    const descriptor = Object.getOwnPropertyDescriptor(proto, component);
    if (descriptor && typeof descriptor.get === "function") getters[component] = descriptor.get;
  }
  if (getters.protocol === undefined || getters.pathname === undefined) return;

  const state: InstallState = { getters };
  Object.defineProperty(ctor, "compareComponent", {
    value: makeCompareComponent(state),
    writable: true,
    enumerable: true,
    configurable: true,
  });
  Object.defineProperty(proto, "generate", {
    value: makeGenerate(state),
    writable: true,
    enumerable: true,
    configurable: true,
  });
  Object.defineProperty(ctor, INSTALL_MARKER, { value: true, configurable: true });
}

// The WebIDL enum conversion: a string stays as is, anything else stringifies (a Symbol throws).
function componentName(value: unknown): ComponentName {
  const name = typeof value === "string" ? value : String(value);
  if (!(COMPONENTS as readonly string[]).includes(name)) {
    throw new TypeError(`URLPattern: '${name}' is not a valid component.`);
  }
  return name as ComponentName;
}

function isURLPattern(state: InstallState, value: unknown): value is object {
  if (typeof value !== "object" || value === null) return false;
  const getter = state.getters.protocol;
  if (getter === undefined) return false;
  try {
    // A native getter throws unless the receiver carries URLPattern's internal slots.
    Reflect.apply(getter, value, []);
    return true;
  } catch {
    return false;
  }
}

function componentPattern(state: InstallState, pattern: object, component: ComponentName): string {
  const getter = state.getters[component];
  if (getter === undefined) return "*";
  return Reflect.apply(getter, pattern, []) as string;
}

function makeCompareComponent(state: InstallState): (...args: unknown[]) => number {
  return function compareComponent(component: unknown, left: unknown, right: unknown): number {
    if (arguments.length < 3) {
      throw new TypeError(
        "Failed to execute 'compareComponent' on 'URLPattern': 3 arguments required, " +
          `but only ${arguments.length} present.`,
      );
    }
    const name = componentName(component);
    if (!isURLPattern(state, left) || !isURLPattern(state, right)) {
      throw new TypeError(
        "Failed to execute 'compareComponent' on 'URLPattern': parameter 2 and 3 must be " +
          "URLPattern objects.",
      );
    }
    return comparePartLists(partsFor(state, left, name), partsFor(state, right, name));
  };
}

function makeGenerate(state: InstallState): (...args: unknown[]) => string {
  return function generate(this: unknown, component: unknown, groups: unknown = {}): string {
    if (!isURLPattern(state, this)) throw new TypeError("Illegal invocation");
    const pattern = this as object;
    const name = componentName(component);
    const groupsObject = groupsRecord(groups);
    const protocol = componentPattern(state, pattern, "protocol");
    const parts = partsFor(state, pattern, name);
    let generated = "";
    for (const part of parts) {
      if (part.modifier !== "none") {
        throw new TypeError("URLPattern: patterns with modifiers cannot be generated.");
      }
      if (part.type === "regexp" || part.type === "full-wildcard") {
        throw new TypeError(
          "URLPattern: patterns with regular expressions or wildcards cannot be generated.",
        );
      }
      if (part.type === "fixed-text") {
        generated += part.value;
        continue;
      }
      if (!part.named) {
        throw new TypeError("URLPattern: anonymous segment wildcards cannot be generated.");
      }
      const value = groupsObject(part.name);
      if (value === undefined) {
        throw new TypeError(`URLPattern: no input found for '${part.name}'.`);
      }
      const canonical = canonicalizeComponent(name, value, protocol);
      const delimiter = componentOptions(name, protocol).delimiter;
      if (delimiter !== "" && canonical.includes(delimiter)) {
        throw new TypeError(`URLPattern: '${canonical}' contains the delimiter '${delimiter}'.`);
      }
      generated += part.prefix + canonical + part.suffix;
    }
    if (generated === "") return generated;
    // Round-trip guard: the generated string must read back as one literal part. A value that
    // introduced pattern syntax (or a host the URL parser rewrote) would not match the pattern.
    const roundTripped = parsePatternString(generated, componentOptions(name, protocol));
    const only = roundTripped[0];
    if (
      roundTripped.length !== 1 ||
      only === undefined ||
      only.type !== "fixed-text" ||
      only.value !== generated
    ) {
      throw new TypeError(`URLPattern: '${generated}' is not a valid ${name}.`);
    }
    return generated;
  };
}

// A record<USVString, USVString> view: an object or undefined/null, keys read on demand.
function groupsRecord(groups: unknown): (name: string) => string | undefined {
  if (groups === undefined || groups === null) return () => undefined;
  if (typeof groups !== "object" && typeof groups !== "function") {
    throw new TypeError("URLPattern: groups must be an object.");
  }
  return (name: string): string | undefined => {
    if (!Object.prototype.hasOwnProperty.call(groups, name)) return undefined;
    const value: unknown = Reflect.get(groups, name);
    if (value === undefined) return undefined;
    return toUSVString(value);
  };
}

function partsFor(state: InstallState, pattern: object, component: ComponentName): readonly Part[] {
  let byComponent = partCache.get(pattern);
  if (byComponent === undefined) {
    byComponent = new Map<ComponentName, readonly Part[]>();
    partCache.set(pattern, byComponent);
  }
  const cached = byComponent.get(component);
  if (cached !== undefined) return cached;
  const protocol = componentPattern(state, pattern, "protocol");
  const options = componentOptions(component, protocol);
  const parts = parsePatternString(componentPattern(state, pattern, component), options);
  byComponent.set(component, parts);
  return parts;
}

function componentOptions(component: ComponentName, protocolPattern: string): ComponentOptions {
  if (component === "hostname") return { delimiter: ".", prefix: "" };
  if (component === "pathname" && isSpecialProtocol(protocolPattern)) {
    return { delimiter: "/", prefix: "/" };
  }
  return { delimiter: "", prefix: "" };
}

// A wildcard or unspecified protocol uses the standard URL rules, as URLPattern does when it
// compiles an unspecified component from "*".
function isSpecialProtocol(protocolPattern: string): boolean {
  if (protocolPattern === "*") return true;
  return STANDARD_SCHEMES.has(protocolPattern);
}

function comparePartLists(left: readonly Part[], right: readonly Part[]): number {
  const shared = Math.min(left.length, right.length);
  for (let i = 0; i < shared; i++) {
    const leftPart = left[i];
    const rightPart = right[i];
    if (leftPart === undefined || rightPart === undefined) break;
    const result = comparePart(leftPart, rightPart);
    if (result !== 0) return result;
  }
  // One list ran out: the longer one wins, as its next part is compared to empty fixed text.
  if (shared === left.length && shared !== right.length) {
    const rightPart = right[shared];
    return rightPart === undefined ? 0 : comparePart(EMPTY_FIXED_PART, rightPart);
  }
  if (shared !== left.length && shared === right.length) {
    const leftPart = left[shared];
    return leftPart === undefined ? 0 : comparePart(leftPart, EMPTY_FIXED_PART);
  }
  return 0;
}

function comparePart(left: Part, right: Part): number {
  return (
    compareNumber(PART_TYPE_RANK[left.type], PART_TYPE_RANK[right.type]) ||
    compareNumber(MODIFIER_RANK[left.modifier], MODIFIER_RANK[right.modifier]) ||
    compareText(left.prefix, right.prefix) ||
    compareText(left.value, right.value) ||
    compareText(left.suffix, right.suffix)
  );
}

function compareNumber(left: number, right: number): number {
  if (left < right) return -1;
  if (left > right) return 1;
  return 0;
}

function compareText(left: string, right: string): number {
  if (left < right) return -1;
  if (left > right) return 1;
  return 0;
}

// URLPattern §2.1.2 "parse a pattern string", as liburlpattern implements it. The pattern string
// is the canonical one the native getters return, so the values are already URL-encoded and only
// escapes, groups, wildcards and modifiers remain to be split out.
function parsePatternString(pattern: string, options: ComponentOptions): readonly Part[] {
  return new PatternParser(tokenize(pattern), options).parse();
}

type TokenType =
  | "char"
  | "escaped-char"
  | "open"
  | "close"
  | "name"
  | "regex"
  | "asterisk"
  | "other-modifier"
  | "end";

interface Token {
  type: TokenType;
  value: string;
}

function codePointAt(text: string, index: number): string {
  const codePoint = text.codePointAt(index);
  return codePoint === undefined ? "" : String.fromCodePoint(codePoint);
}

function isNameCodePoint(character: string, first: boolean): boolean {
  const codePoint = character.codePointAt(0);
  if (codePoint === undefined) return false;
  if (codePoint === 0x24 || codePoint === 0x5f) return true; // $ and _
  const isLetter =
    (codePoint >= 0x41 && codePoint <= 0x5a) || (codePoint >= 0x61 && codePoint <= 0x7a);
  if (first) return isLetter;
  return isLetter || (codePoint >= 0x30 && codePoint <= 0x39);
}

function tokenize(pattern: string): readonly Token[] {
  const tokens: Token[] = [];
  let index = 0;
  while (index < pattern.length) {
    const character = codePointAt(pattern, index);
    if (character === "*") {
      tokens.push({ type: "asterisk", value: "*" });
      index += 1;
      continue;
    }
    if (character === "+" || character === "?") {
      tokens.push({ type: "other-modifier", value: character });
      index += 1;
      continue;
    }
    if (character === "\\") {
      const escaped = index + 1 < pattern.length ? codePointAt(pattern, index + 1) : "";
      if (escaped === "") throw new TypeError("URLPattern: trailing escape character.");
      tokens.push({ type: "escaped-char", value: escaped });
      index += 1 + escaped.length;
      continue;
    }
    if (character === "{") {
      tokens.push({ type: "open", value: "{" });
      index += 1;
      continue;
    }
    if (character === "}") {
      tokens.push({ type: "close", value: "}" });
      index += 1;
      continue;
    }
    if (character === ":") {
      const start = index + 1;
      let end = start;
      let first = true;
      while (end < pattern.length) {
        const candidate = codePointAt(pattern, end);
        if (!isNameCodePoint(candidate, first)) break;
        first = false;
        end += candidate.length;
      }
      if (end === start) throw new TypeError("URLPattern: missing group name.");
      tokens.push({ type: "name", value: pattern.slice(start, end) });
      index = end;
      continue;
    }
    if (character === "(") {
      const regex = scanRegexp(pattern, index);
      tokens.push({ type: "regex", value: regex.value });
      index = regex.next;
      continue;
    }
    tokens.push({ type: "char", value: character });
    index += character.length;
  }
  tokens.push({ type: "end", value: "" });
  return tokens;
}

function scanRegexp(pattern: string, openIndex: number): { value: string; next: number } {
  let depth = 1;
  let index = openIndex + 1;
  const start = index;
  while (index < pattern.length) {
    const character = codePointAt(pattern, index);
    if (character === "\\") {
      const escaped = index + 1 < pattern.length ? codePointAt(pattern, index + 1) : "";
      if (escaped === "") throw new TypeError("URLPattern: trailing escape in a regexp.");
      index += 1 + escaped.length;
      continue;
    }
    if (character === ")") {
      depth -= 1;
      if (depth === 0) break;
    } else if (character === "(") {
      if (pattern[index + 1] !== "?") {
        throw new TypeError("URLPattern: unnamed capturing groups are not allowed.");
      }
      depth += 1;
    }
    index += character.length;
  }
  if (depth !== 0) throw new TypeError("URLPattern: unbalanced regexp group.");
  const value = pattern.slice(start, index);
  if (value === "") throw new TypeError("URLPattern: missing regexp.");
  return { value, next: index + 1 };
}

function escapeRegexp(value: string): string {
  let escaped = "";
  for (const character of value) {
    escaped += REGEXP_SPECIAL.has(character) ? "\\" + character : character;
  }
  return escaped;
}

class PatternParser {
  readonly #tokens: readonly Token[];
  readonly #options: ComponentOptions;
  readonly #segmentWildcardRegexp: string;
  #index = 0;
  #pending = "";
  #nextKey = 0;
  readonly #parts: Part[] = [];

  constructor(tokens: readonly Token[], options: ComponentOptions) {
    this.#tokens = tokens;
    this.#options = options;
    this.#segmentWildcardRegexp = `[^${escapeRegexp(options.delimiter)}]+?`;
  }

  parse(): readonly Part[] {
    while (this.#index < this.#tokens.length) {
      const charToken = this.#tryConsume("char");
      const nameToken = this.#tryConsume("name");
      let regexpToken = this.#tryConsume("regex");
      if (nameToken === null && regexpToken === null) {
        regexpToken = this.#tryConsume("asterisk");
      }
      if (nameToken !== null || regexpToken !== null) {
        let prefix = charToken === null ? "" : charToken.value;
        if (!this.#options.prefix.includes(prefix)) {
          this.#pending += prefix;
          prefix = "";
        }
        this.#flushPending();
        const modifier = this.#tryConsumeModifier();
        this.#addPart(prefix, nameToken, regexpToken, "", modifier);
        continue;
      }
      const fixedToken = charToken ?? this.#tryConsume("escaped-char");
      if (fixedToken !== null) {
        this.#pending += fixedToken.value;
        continue;
      }
      const openToken = this.#tryConsume("open");
      if (openToken !== null) {
        const prefix = this.#consumeText();
        const name = this.#tryConsume("name");
        let regexp = this.#tryConsume("regex");
        if (name === null && regexp === null) regexp = this.#tryConsume("asterisk");
        const suffix = this.#consumeText();
        this.#mustConsume("close");
        const modifier = this.#tryConsumeModifier();
        this.#addPart(prefix, name, regexp, suffix, modifier);
        continue;
      }
      this.#flushPending();
      this.#mustConsume("end");
    }
    return this.#parts;
  }

  #tryConsume(type: TokenType): Token | null {
    const token = this.#tokens[this.#index];
    if (token === undefined || token.type !== type) return null;
    this.#index += 1;
    return token;
  }

  #mustConsume(type: TokenType): void {
    if (this.#tryConsume(type) === null) {
      throw new TypeError(`URLPattern: expected ${type} in the pattern.`);
    }
  }

  #tryConsumeModifier(): PartModifier {
    const modifier = this.#tryConsume("other-modifier") ?? this.#tryConsume("asterisk");
    if (modifier === null) return "none";
    if (modifier.value === "?") return "optional";
    if (modifier.value === "+") return "one-or-more";
    return "zero-or-more";
  }

  #consumeText(): string {
    let text = "";
    for (;;) {
      const token = this.#tryConsume("char") ?? this.#tryConsume("escaped-char");
      if (token === null) return text;
      text += token.value;
    }
  }

  #flushPending(): void {
    if (this.#pending === "") return;
    this.#parts.push({
      type: "fixed-text",
      value: this.#pending,
      name: "",
      named: false,
      prefix: "",
      suffix: "",
      modifier: "none",
    });
    this.#pending = "";
  }

  #addPart(
    prefix: string,
    nameToken: Token | null,
    regexpToken: Token | null,
    suffix: string,
    modifier: PartModifier,
  ): void {
    if (nameToken === null && regexpToken === null && modifier === "none") {
      this.#pending += prefix;
      return;
    }
    this.#flushPending();
    if (nameToken === null && regexpToken === null) {
      if (prefix === "") return;
      this.#parts.push({
        type: "fixed-text",
        value: prefix,
        name: "",
        named: false,
        prefix: "",
        suffix: "",
        modifier,
      });
      return;
    }
    let value: string;
    if (regexpToken === null) value = this.#segmentWildcardRegexp;
    else if (regexpToken.type === "asterisk") value = FULL_WILDCARD_REGEXP;
    else value = regexpToken.value;
    let type: PartType = "regexp";
    if (value === this.#segmentWildcardRegexp) {
      type = "segment-wildcard";
      value = "";
    } else if (value === FULL_WILDCARD_REGEXP) {
      type = "full-wildcard";
      value = "";
    }
    const name = nameToken === null ? String(this.#nextKey++) : nameToken.value;
    this.#parts.push({
      type,
      value,
      name,
      named: nameToken !== null,
      prefix,
      suffix,
      modifier,
    });
  }
}

function toUSVString(value: unknown): string {
  const text = String(value);
  let result = "";
  for (let index = 0; index < text.length; index++) {
    const codeUnit = text.charCodeAt(index);
    if (codeUnit >= 0xd800 && codeUnit <= 0xdbff) {
      const next = text.charCodeAt(index + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        result += text[index] + text[index + 1];
        index += 1;
      } else {
        result += "\uFFFD";
      }
    } else if (codeUnit >= 0xdc00 && codeUnit <= 0xdfff) {
      result += "\uFFFD";
    } else {
      result += text[index];
    }
  }
  return result;
}

// Percent-encodes with the C0 control set plus `extra`, upper-case hex as the URL serializer does.
function percentEncode(value: string, extra: ReadonlySet<string>): string {
  let encoded = "";
  for (const character of value) {
    const codePoint = character.codePointAt(0) ?? 0;
    if (codePoint >= 0x20 && codePoint <= 0x7e && !extra.has(character)) {
      encoded += character;
      continue;
    }
    for (const byte of utf8Bytes(codePoint)) {
      encoded += "%" + byte.toString(16).toUpperCase().padStart(2, "0");
    }
  }
  return encoded;
}

function utf8Bytes(codePoint: number): readonly number[] {
  if (codePoint <= 0x7f) return [codePoint];
  if (codePoint <= 0x7ff) {
    return [0xc0 | (codePoint >> 6), 0x80 | (codePoint & 0x3f)];
  }
  if (codePoint <= 0xffff) {
    return [0xe0 | (codePoint >> 12), 0x80 | ((codePoint >> 6) & 0x3f), 0x80 | (codePoint & 0x3f)];
  }
  return [
    0xf0 | (codePoint >> 18),
    0x80 | ((codePoint >> 12) & 0x3f),
    0x80 | ((codePoint >> 6) & 0x3f),
    0x80 | (codePoint & 0x3f),
  ];
}

function asciiLowerCase(value: string): string {
  let lowered = "";
  for (let index = 0; index < value.length; index++) {
    const codeUnit = value.charCodeAt(index);
    lowered +=
      codeUnit >= 0x41 && codeUnit <= 0x5a ? String.fromCharCode(codeUnit + 0x20) : value[index];
  }
  return lowered;
}

// URLPattern's encode callbacks: each component canonicalizes a generated group value the way the
// URL parser would, so a pattern built from a decoded string matches the URL that string names.
function canonicalizeComponent(
  component: ComponentName,
  value: string,
  protocolPattern: string,
): string {
  switch (component) {
    case "protocol":
      return canonicalizeProtocol(value);
    case "username":
      return percentEncode(value, USERINFO_SET);
    case "password":
      return percentEncode(value, USERINFO_SET);
    case "hostname":
      return canonicalizeHostname(value);
    case "port":
      return canonicalizePort(value);
    case "pathname":
      return isSpecialProtocol(protocolPattern)
        ? percentEncode(value, PATH_SET)
        : percentEncode(value, EMPTY_SET);
    case "search":
      return percentEncode(value, QUERY_SET);
    case "hash":
      return percentEncode(value, FRAGMENT_SET);
  }
}

function canonicalizeProtocol(value: string): string {
  if (!/^[A-Za-z][A-Za-z0-9+.-]*$/.test(value)) {
    throw new TypeError(`URLPattern: '${value}' is not a valid protocol.`);
  }
  return asciiLowerCase(value);
}

function canonicalizeHostname(value: string): string {
  if (value === "") return "";
  if (HOST_FORBIDDEN.test(value)) {
    throw new TypeError(`URLPattern: '${value}' is not a valid hostname.`);
  }
  return new URL(`http://${value}/`).hostname;
}

function canonicalizePort(value: string): string {
  if (value === "") return "";
  if (!/^[0-9]+$/.test(value)) {
    throw new TypeError(`URLPattern: '${value}' is not a valid port.`);
  }
  const port = Number(value);
  if (port > 65535) throw new TypeError(`URLPattern: '${value}' is not a valid port.`);
  return String(port);
}
