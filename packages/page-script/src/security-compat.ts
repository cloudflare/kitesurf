// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Trusted Types, SecurityPolicyViolationEvent, and the Reporting API seam. Self-contained so the
// realm can install it before dom-shim wiring; branding lives in per-install WeakMaps.

export const MAX_TRACKED_POLICY_NAMES = 4096;
export const MAX_VIOLATION_SAMPLE_LENGTH = 40;
export const MAX_REPORT_QUEUE_DEPTH = 100;

const INTERNAL_TOKEN = Symbol("kitesurf.securityCompat");
const ILLEGAL_CONSTRUCTOR = "Illegal constructor";
const ILLEGAL_INVOCATION = "Illegal invocation";
const XHTML_NAMESPACE = "http://www.w3.org/1999/xhtml";
const SVG_NAMESPACE = "http://www.w3.org/2000/svg";
const MATHML_NAMESPACE = "http://www.w3.org/1998/Math/MathML";
const XLINK_NAMESPACE = "http://www.w3.org/1999/xlink";
// The CSP grammar for a trusted-types policy name; used only by the '*' wildcard branch.
const TRUSTED_TYPE_POLICY_NAME = /^[A-Za-z0-9#=_/@.%-]+$/;

export interface CspPolicyLike {
  readonly directives: ReadonlyMap<string, readonly string[]>;
  readonly text: string;
}

export interface CspViolationInit {
  documentURI?: string;
  referrer?: string;
  blockedURI?: string;
  effectiveDirective?: string;
  violatedDirective?: string;
  originalPolicy?: string;
  sourceFile?: string;
  sample?: string;
  disposition?: "enforce" | "report";
  statusCode?: number;
  lineNumber?: number;
  columnNumber?: number;
}

export interface EventInitLike {
  bubbles?: boolean;
  cancelable?: boolean;
  composed?: boolean;
}

export interface EventCtorLike {
  new (type: string, init?: EventInitLike): object;
}

export interface TrustedValueLike {
  toString(): string;
  toJSON(): string;
}

export interface TrustedValueCtorLike extends Function {
  new (...args: never[]): TrustedValueLike;
  readonly prototype: TrustedValueLike;
}

export interface TrustedTypePolicyOptionsLike {
  readonly createHTML?: ((input: string, ...args: readonly unknown[]) => unknown) | null;
  readonly createScript?: ((input: string, ...args: readonly unknown[]) => unknown) | null;
  readonly createScriptURL?: ((input: string, ...args: readonly unknown[]) => unknown) | null;
}

export interface TrustedTypePolicyLike {
  readonly name: string;
  createHTML(input: string, ...args: readonly unknown[]): TrustedValueLike;
  createScript(input: string, ...args: readonly unknown[]): TrustedValueLike;
  createScriptURL(input: string, ...args: readonly unknown[]): TrustedValueLike;
}

export interface TrustedTypePolicyCtorLike extends Function {
  new (...args: never[]): TrustedTypePolicyLike;
  readonly prototype: TrustedTypePolicyLike;
}

export interface TrustedTypePolicyFactoryLike {
  createPolicy(
    policyName: string,
    policyOptions?: TrustedTypePolicyOptionsLike,
  ): TrustedTypePolicyLike;
  isHTML(value: unknown): boolean;
  isScript(value: unknown): boolean;
  isScriptURL(value: unknown): boolean;
  readonly emptyHTML: TrustedValueLike;
  readonly emptyScript: TrustedValueLike;
  readonly defaultPolicy: TrustedTypePolicyLike | null;
  getAttributeType(
    tagName: string,
    attribute: string,
    elementNs?: string | null,
    attrNs?: string | null,
  ): string | null;
  getPropertyType(tagName: string, property: string, elementNs?: string | null): string | null;
}

export interface TrustedTypePolicyFactoryCtorLike extends Function {
  new (...args: never[]): TrustedTypePolicyFactoryLike;
  readonly prototype: TrustedTypePolicyFactoryLike;
}

export interface SecurityPolicyViolationEventLike {
  readonly documentURI: string;
  readonly referrer: string;
  readonly blockedURI: string;
  readonly effectiveDirective: string;
  readonly violatedDirective: string;
  readonly originalPolicy: string;
  readonly sourceFile: string;
  readonly sample: string;
  readonly disposition: "enforce" | "report";
  readonly statusCode: number;
  readonly lineNumber: number;
  readonly columnNumber: number;
}

export interface SecurityPolicyViolationEventCtor {
  new (
    type?: string,
    eventInitDict?: Readonly<Record<string, unknown>> | null,
  ): SecurityPolicyViolationEventLike;
  readonly prototype: object;
}

export interface SecurityCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly window?: object | null;
  readonly document?: object | null;
  readonly Event?: EventCtorLike;
  /** Optional existing dom-shim Report / ReportBody hooks from buildDocument(). */
  readonly Report?: Function;
  readonly ReportBody?: Function;
  /** Optional live CSP provider (from script-policy.ts gateContext). */
  readonly getCspPolicies?: () => {
    readonly enforcing: readonly CspPolicyLike[];
    readonly reportOnly: readonly CspPolicyLike[];
  };
  readonly getDocumentUrl?: () => string;
  readonly getReferrer?: () => string;
  readonly getStatusCode?: () => number;
  readonly dispatchTrustedEvent?: (target: object, event: object) => boolean;
  /** Publish `trustedTypes` globally (defaults to `true`; false until sink enforcement). */
  readonly exposeTrustedTypes?: boolean;
}

export interface SecurityCompatHandle {
  readonly trustedTypes: TrustedTypePolicyFactoryLike;
  readonly TrustedTypePolicyFactory: TrustedTypePolicyFactoryCtorLike;
  readonly TrustedTypePolicy: TrustedTypePolicyCtorLike;
  readonly TrustedHTML: TrustedValueCtorLike;
  readonly TrustedScript: TrustedValueCtorLike;
  readonly TrustedScriptURL: TrustedValueCtorLike;
  readonly SecurityPolicyViolationEvent: SecurityPolicyViolationEventCtor;
  readonly Report: Function;
  readonly ReportBody: Function;
  /** Dispatches `securitypolicyviolation` and queues a `csp-violation` report. */
  readonly emitCspViolation: (
    violation: CspViolationInit,
    target?: object | null,
  ) => SecurityPolicyViolationEventLike;
  /** Queues an arbitrary typed report (e.g. `csp-violation`, `deprecation`). */
  readonly queueSecurityReport: (
    type: string,
    url: string,
    bodyFields: Record<string, unknown>,
  ) => void;
  /** Drains the bounded buffer of queued reports. */
  readonly takeQueuedReports: () => readonly unknown[];
  readonly reset: () => void;
}

type PolicyCallback = Function;
type PolicyKind = "createHTML" | "createScript" | "createScriptURL";

interface PolicyCallbacks {
  readonly createHTML: PolicyCallback | undefined;
  readonly createScript: PolicyCallback | undefined;
  readonly createScriptURL: PolicyCallback | undefined;
}

interface PolicyState extends PolicyCallbacks {
  readonly name: string;
}

interface FactoryState {
  readonly env: SecurityCompatEnv;
  readonly createdNames: Set<string>;
  defaultPolicy: TrustedTypePolicyLike | null;
  readonly reportBuffer: unknown[];
}

interface ViolationState {
  readonly documentURI: string;
  readonly referrer: string;
  readonly blockedURI: string;
  readonly effectiveDirective: string;
  readonly violatedDirective: string;
  readonly originalPolicy: string;
  readonly sourceFile: string;
  readonly sample: string;
  readonly disposition: "enforce" | "report";
  readonly statusCode: number;
  readonly lineNumber: number;
  readonly columnNumber: number;
}

interface ReportState {
  readonly type: string;
  readonly url: string;
  readonly body: object | null;
}

// Only folds A-Z: String.prototype.toLowerCase would also fold U+017F, which WPT requires to miss.
function asciiLower(value: string): string {
  let lowered = "";
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    const folded = code >= 0x41 && code <= 0x5a ? code + 0x20 : code;
    lowered += String.fromCharCode(folded);
  }
  return lowered;
}

// USVString conversion replaces lone surrogates instead of carrying them into the value.
function toUsvString(value: string): string {
  let converted = "";
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    const pair = value.charCodeAt(index + 1);
    if (code >= 0xd800 && code <= 0xdbff && pair >= 0xdc00 && pair <= 0xdfff) {
      converted += value.charAt(index) + value.charAt(index + 1);
      index += 1;
      continue;
    }
    const loneSurrogate = (code >= 0xd800 && code <= 0xdbff) || (code >= 0xdc00 && code <= 0xdfff);
    converted += loneSurrogate ? "\uFFFD" : value.charAt(index);
  }
  return converted;
}

function toUint16(value: unknown): number {
  return (value === undefined ? 0 : Number(value)) & 0xffff;
}

function toUint32(value: unknown): number {
  return (value === undefined ? 0 : Number(value)) >>> 0;
}

function isObjectLike(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function requireArgument(count: number, method: string, owner: string): void {
  if (count >= 1) return;
  throw new TypeError(
    `Failed to execute '${method}' on '${owner}': 1 argument required, but only 0 present.`,
  );
}

function tagInterface(target: object, tag: string): void {
  Object.defineProperty(target, Symbol.toStringTag, {
    value: tag,
    writable: false,
    enumerable: false,
    configurable: true,
  });
}

function isBranded(values: WeakMap<object, string>, value: unknown): boolean {
  return typeof value === "object" && value !== null && values.has(value);
}

function defaultDispatchEvent(target: object, event: object): boolean {
  const dispatch = Reflect.get(target, "dispatchEvent");
  if (typeof dispatch !== "function") return false;
  return Boolean(Reflect.apply(dispatch, target, [event]));
}

function readPolicyCallback(options: object, member: string): PolicyCallback | undefined {
  const value: unknown = Reflect.get(options, member);
  if (value === undefined || value === null) return undefined;
  if (typeof value !== "function") {
    throw new TypeError(
      "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': " +
        `The provided value for '${member}' is not a function.`,
    );
  }
  return value;
}

function readPolicyCallbacks(options: unknown): PolicyCallbacks {
  if (options === undefined || options === null) {
    return { createHTML: undefined, createScript: undefined, createScriptURL: undefined };
  }
  if (!isObjectLike(options)) {
    throw new TypeError(
      "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': " +
        "The provided value is not of type 'TrustedTypePolicyOptions'.",
    );
  }
  return {
    createHTML: readPolicyCallback(options, "createHTML"),
    createScript: readPolicyCallback(options, "createScript"),
    createScriptURL: readPolicyCallback(options, "createScriptURL"),
  };
}

function nameViolatesDirective(
  tokens: readonly string[],
  name: string,
  alreadyCreated: boolean,
): boolean {
  const keywords = tokens.map(asciiLower);
  if (keywords.includes("'none'")) return true;
  if (alreadyCreated && !keywords.includes("'allow-duplicates'")) return true;
  if (tokens.includes("*")) return !TRUSTED_TYPE_POLICY_NAME.test(name);
  return !tokens.includes(name);
}

function runPolicyCallback(
  policyState: PolicyState,
  kind: PolicyKind,
  input: unknown,
  args: readonly unknown[],
): string {
  const callback = policyState[kind];
  if (callback === undefined) throw new TypeError(`Policy ${policyState.name} disallowed ${kind}.`);
  const result: unknown = Reflect.apply(callback, undefined, [String(input), ...args]);
  if (result === null || result === undefined) return "";
  const text = String(result);
  return kind === "createScriptURL" ? toUsvString(text) : text;
}

function attributeTypeFor(
  tagName: string,
  attribute: string,
  elementNamespace: string,
  attributeNamespace: string,
): string | null {
  const tag = asciiLower(tagName);
  const name = asciiLower(attribute);
  const htmlOrEmpty = elementNamespace === "" || elementNamespace === XHTML_NAMESPACE;
  const handlerNamespace =
    htmlOrEmpty || elementNamespace === SVG_NAMESPACE || elementNamespace === MATHML_NAMESPACE;
  if (attributeNamespace === "" && handlerNamespace && EVENT_HANDLER_ATTRIBUTES.has(name)) {
    return "TrustedScript";
  }
  if (attributeNamespace === "" && htmlOrEmpty) {
    if (tag === "iframe" && name === "srcdoc") return "TrustedHTML";
    if (tag === "script" && name === "src") return "TrustedScriptURL";
  }
  const svgScriptHref = elementNamespace === SVG_NAMESPACE && tag === "script" && name === "href";
  if (svgScriptHref && (attributeNamespace === "" || attributeNamespace === XLINK_NAMESPACE)) {
    return "TrustedScriptURL";
  }
  return null;
}

function propertyTypeFor(
  tagName: string,
  property: string,
  elementNamespace: string,
): string | null {
  const tag = asciiLower(tagName);
  if (property === "innerHTML" || property === "outerHTML") return "TrustedHTML";
  if (elementNamespace !== "" && elementNamespace !== XHTML_NAMESPACE) return null;
  if (tag === "iframe" && property === "srcdoc") return "TrustedHTML";
  if (tag !== "script") return null;
  if (property === "text" || property === "innerText" || property === "textContent") {
    return "TrustedScript";
  }
  return property === "src" ? "TrustedScriptURL" : null;
}

function readString(init: object, key: string): string {
  const raw: unknown = Reflect.get(init, key);
  return raw === undefined ? "" : String(raw);
}

function readBoolean(init: object, key: string): boolean {
  const raw: unknown = Reflect.get(init, key);
  return raw === undefined ? false : Boolean(raw);
}

function readDisposition(init: object): "enforce" | "report" {
  const raw: unknown = Reflect.get(init, "disposition");
  if (raw === undefined) return "enforce";
  const value = String(raw);
  if (value === "enforce" || value === "report") return value;
  throw new TypeError(
    "Failed to construct 'SecurityPolicyViolationEvent': The provided value '" +
      value +
      "' is not a valid enum value of type SecurityPolicyViolationEventDisposition.",
  );
}

function callToJSON(body: object): Record<string, unknown> | null {
  const toJSON = Reflect.get(body, "toJSON");
  if (typeof toJSON !== "function") return null;
  const json: unknown = Reflect.apply(toJSON, body, []);
  return isRecord(json) ? { ...json } : null;
}

const EVENT_HANDLER_ATTRIBUTES: ReadonlySet<string> = new Set([
  "onabort",
  "onafterprint",
  "onauxclick",
  "onbeforeinput",
  "onbeforematch",
  "onbeforeprint",
  "onbeforetoggle",
  "onbeforeunload",
  "onblur",
  "oncancel",
  "oncanplay",
  "oncanplaythrough",
  "onchange",
  "onclick",
  "onclose",
  "oncommand",
  "oncontextlost",
  "oncontextmenu",
  "oncontextrestored",
  "oncopy",
  "oncuechange",
  "oncut",
  "ondblclick",
  "ondrag",
  "ondragend",
  "ondragenter",
  "ondragleave",
  "ondragover",
  "ondragstart",
  "ondrop",
  "ondurationchange",
  "onemptied",
  "onended",
  "onerror",
  "onfocus",
  "onformdata",
  "onhashchange",
  "oninput",
  "oninvalid",
  "onkeydown",
  "onkeypress",
  "onkeyup",
  "onlanguagechange",
  "onload",
  "onloadeddata",
  "onloadedmetadata",
  "onloadstart",
  "onmessage",
  "onmessageerror",
  "onmousedown",
  "onmouseenter",
  "onmouseleave",
  "onmousemove",
  "onmouseout",
  "onmouseover",
  "onmouseup",
  "onoffline",
  "ononline",
  "onpagehide",
  "onpagereveal",
  "onpageshow",
  "onpageswap",
  "onpaste",
  "onpause",
  "onplay",
  "onplaying",
  "onpopstate",
  "onprogress",
  "onratechange",
  "onrejectionhandled",
  "onreset",
  "onresize",
  "onscroll",
  "onscrollend",
  "onsecuritypolicyviolation",
  "onseeked",
  "onseeking",
  "onselect",
  "onslotchange",
  "onstalled",
  "onstorage",
  "onsubmit",
  "onsuspend",
  "ontimeupdate",
  "ontoggle",
  "onunhandledrejection",
  "onunload",
  "onvolumechange",
  "onwaiting",
  "onwheel",
]);

export function installSecurityCompat(env: SecurityCompatEnv): SecurityCompatHandle {
  const trustedHtmlValues = new WeakMap<object, string>();
  const trustedScriptValues = new WeakMap<object, string>();
  const trustedScriptUrlValues = new WeakMap<object, string>();
  const policyStates = new WeakMap<object, PolicyState>();
  const factoryStates = new WeakMap<object, FactoryState>();
  const violationStates = new WeakMap<object, ViolationState>();
  const reportBodyFields = new WeakMap<object, Readonly<Record<string, unknown>>>();
  const reportStates = new WeakMap<object, ReportState>();

  const state: FactoryState = {
    env,
    createdNames: new Set(),
    defaultPolicy: null,
    reportBuffer: [],
  };

  function policyStateOf(policy: object): PolicyState {
    const found = policyStates.get(policy);
    if (found === undefined) throw new TypeError(ILLEGAL_INVOCATION);
    return found;
  }

  function factoryStateOf(factory: object): FactoryState {
    const found = factoryStates.get(factory);
    if (found === undefined) throw new TypeError(ILLEGAL_INVOCATION);
    return found;
  }

  function violationStateOf(event: object): ViolationState {
    const found = violationStates.get(event);
    if (found === undefined) throw new TypeError(ILLEGAL_INVOCATION);
    return found;
  }

  function reportBodyFieldsOf(body: object): Readonly<Record<string, unknown>> {
    const found = reportBodyFields.get(body);
    if (found === undefined) throw new TypeError(ILLEGAL_INVOCATION);
    return found;
  }

  function reportStateOf(report: object): ReportState {
    const found = reportStates.get(report);
    if (found === undefined) throw new TypeError(ILLEGAL_INVOCATION);
    return found;
  }

  class TrustedHTML {
    constructor(token?: symbol, value?: string) {
      if (token !== INTERNAL_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
      trustedHtmlValues.set(this, value ?? "");
    }

    toString(): string {
      const value = trustedHtmlValues.get(this);
      if (value === undefined) throw new TypeError(ILLEGAL_INVOCATION);
      return value;
    }

    toJSON(): string {
      return this.toString();
    }
  }

  class TrustedScript {
    constructor(token?: symbol, value?: string) {
      if (token !== INTERNAL_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
      trustedScriptValues.set(this, value ?? "");
    }

    toString(): string {
      const value = trustedScriptValues.get(this);
      if (value === undefined) throw new TypeError(ILLEGAL_INVOCATION);
      return value;
    }

    toJSON(): string {
      return this.toString();
    }
  }

  class TrustedScriptURL {
    constructor(token?: symbol, value?: string) {
      if (token !== INTERNAL_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
      trustedScriptUrlValues.set(this, value ?? "");
    }

    toString(): string {
      const value = trustedScriptUrlValues.get(this);
      if (value === undefined) throw new TypeError(ILLEGAL_INVOCATION);
      return value;
    }

    toJSON(): string {
      return this.toString();
    }
  }

  class TrustedTypePolicy {
    constructor(token?: symbol, policyState?: PolicyState) {
      if (token !== INTERNAL_TOKEN || policyState === undefined) {
        throw new TypeError(ILLEGAL_CONSTRUCTOR);
      }
      policyStates.set(this, policyState);
    }

    get name(): string {
      return policyStateOf(this).name;
    }

    createHTML(input: string, ...args: readonly unknown[]): TrustedHTML {
      const policyState = policyStateOf(this);
      requireArgument(arguments.length, "createHTML", "TrustedTypePolicy");
      const value = runPolicyCallback(policyState, "createHTML", input, args);
      return new TrustedHTML(INTERNAL_TOKEN, value);
    }

    createScript(input: string, ...args: readonly unknown[]): TrustedScript {
      const policyState = policyStateOf(this);
      requireArgument(arguments.length, "createScript", "TrustedTypePolicy");
      const value = runPolicyCallback(policyState, "createScript", input, args);
      return new TrustedScript(INTERNAL_TOKEN, value);
    }

    createScriptURL(input: string, ...args: readonly unknown[]): TrustedScriptURL {
      const policyState = policyStateOf(this);
      requireArgument(arguments.length, "createScriptURL", "TrustedTypePolicy");
      const value = runPolicyCallback(policyState, "createScriptURL", input, args);
      return new TrustedScriptURL(INTERNAL_TOKEN, value);
    }
  }

  class TrustedTypePolicyFactory {
    constructor(token?: symbol) {
      if (token !== INTERNAL_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
      factoryStates.set(this, state);
    }

    get emptyHTML(): TrustedHTML {
      factoryStateOf(this);
      return EMPTY_HTML;
    }

    get emptyScript(): TrustedScript {
      factoryStateOf(this);
      return EMPTY_SCRIPT;
    }

    get defaultPolicy(): TrustedTypePolicyLike | null {
      return factoryStateOf(this).defaultPolicy;
    }

    isHTML(value: unknown): boolean {
      factoryStateOf(this);
      return isBranded(trustedHtmlValues, value);
    }

    isScript(value: unknown): boolean {
      factoryStateOf(this);
      return isBranded(trustedScriptValues, value);
    }

    isScriptURL(value: unknown): boolean {
      factoryStateOf(this);
      return isBranded(trustedScriptUrlValues, value);
    }

    createPolicy(policyName: string, policyOptions: unknown = {}): TrustedTypePolicy {
      const factoryState = factoryStateOf(this);
      requireArgument(arguments.length, "createPolicy", "TrustedTypePolicyFactory");
      const name = String(policyName);
      if (name === "default" && factoryState.defaultPolicy !== null) {
        throw new TypeError(
          "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': " +
            'a "default" policy already exists.',
        );
      }
      const callbacks = readPolicyCallbacks(policyOptions);
      const alreadyCreated = factoryState.createdNames.has(name);
      if (!alreadyCreated && factoryState.createdNames.size >= MAX_TRACKED_POLICY_NAMES) {
        throw new TypeError(
          "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': " +
            `Policy limit (${MAX_TRACKED_POLICY_NAMES}) exceeded.`,
        );
      }
      applyTrustedTypesDirectives(factoryState, name, alreadyCreated);
      const policy = new TrustedTypePolicy(INTERNAL_TOKEN, { name, ...callbacks });
      factoryState.createdNames.add(name);
      if (name === "default") factoryState.defaultPolicy = policy;
      return policy;
    }

    getAttributeType(
      tagName: string,
      attribute: string,
      elementNs: string | null = "",
      attrNs: string | null = "",
    ): string | null {
      factoryStateOf(this);
      const elementNamespace = elementNs === null ? "" : String(elementNs);
      const attributeNamespace = attrNs === null ? "" : String(attrNs);
      return attributeTypeFor(
        String(tagName),
        String(attribute),
        elementNamespace,
        attributeNamespace,
      );
    }

    getPropertyType(
      tagName: string,
      property: string,
      elementNs: string | null = "",
    ): string | null {
      factoryStateOf(this);
      const elementNamespace = elementNs === null ? "" : String(elementNs);
      return propertyTypeFor(String(tagName), String(property), elementNamespace);
    }
  }

  const BaseEvent: EventCtorLike = env.Event ?? Event;

  class SecurityPolicyViolationEvent extends BaseEvent {
    constructor(type?: string, eventInitDict: Readonly<Record<string, unknown>> | null = {}) {
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to construct 'SecurityPolicyViolationEvent': 1 argument required, " +
            "but only 0 present.",
        );
      }
      const init = eventInitDict ?? {};
      if (!isObjectLike(init)) {
        throw new TypeError(
          "Failed to construct 'SecurityPolicyViolationEvent': " +
            "The provided value is not of type 'SecurityPolicyViolationEventInit'.",
        );
      }
      const disposition = readDisposition(init);
      super(String(type), {
        bubbles: readBoolean(init, "bubbles"),
        cancelable: readBoolean(init, "cancelable"),
        composed: readBoolean(init, "composed"),
      });
      violationStates.set(this, {
        documentURI: readString(init, "documentURI"),
        referrer: readString(init, "referrer"),
        blockedURI: readString(init, "blockedURI"),
        effectiveDirective: readString(init, "effectiveDirective"),
        violatedDirective: readString(init, "violatedDirective"),
        originalPolicy: readString(init, "originalPolicy"),
        sourceFile: readString(init, "sourceFile"),
        sample: readString(init, "sample"),
        disposition,
        statusCode: toUint16(Reflect.get(init, "statusCode")),
        lineNumber: toUint32(Reflect.get(init, "lineNumber")),
        columnNumber: toUint32(Reflect.get(init, "columnNumber")),
      });
    }

    get documentURI(): string {
      return violationStateOf(this).documentURI;
    }

    get referrer(): string {
      return violationStateOf(this).referrer;
    }

    get blockedURI(): string {
      return violationStateOf(this).blockedURI;
    }

    get effectiveDirective(): string {
      return violationStateOf(this).effectiveDirective;
    }

    get violatedDirective(): string {
      return violationStateOf(this).violatedDirective;
    }

    get originalPolicy(): string {
      return violationStateOf(this).originalPolicy;
    }

    get sourceFile(): string {
      return violationStateOf(this).sourceFile;
    }

    get sample(): string {
      return violationStateOf(this).sample;
    }

    get disposition(): "enforce" | "report" {
      return violationStateOf(this).disposition;
    }

    get statusCode(): number {
      return violationStateOf(this).statusCode;
    }

    get lineNumber(): number {
      return violationStateOf(this).lineNumber;
    }

    get columnNumber(): number {
      return violationStateOf(this).columnNumber;
    }
  }

  class ReportBodyFallback {
    constructor(token?: symbol, fields?: Readonly<Record<string, unknown>>) {
      if (token !== INTERNAL_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
      reportBodyFields.set(this, { ...(fields ?? {}) });
    }

    toJSON(): Record<string, unknown> {
      return { ...reportBodyFieldsOf(this) };
    }
  }

  class ReportFallback {
    constructor(token?: symbol, type?: string, url?: string, body?: object | null) {
      if (token !== INTERNAL_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
      reportStates.set(this, {
        type: String(type ?? ""),
        url: String(url ?? ""),
        body: body ?? null,
      });
    }

    get type(): string {
      return reportStateOf(this).type;
    }

    get url(): string {
      return reportStateOf(this).url;
    }

    get body(): object | null {
      return reportStateOf(this).body;
    }

    toJSON(): { type: string; url: string; body: Record<string, unknown> | null } {
      const reportState = reportStateOf(this);
      const body = reportState.body;
      return {
        type: reportState.type,
        url: reportState.url,
        body: body === null ? null : callToJSON(body),
      };
    }
  }

  tagInterface(TrustedHTML.prototype, "TrustedHTML");
  tagInterface(TrustedScript.prototype, "TrustedScript");
  tagInterface(TrustedScriptURL.prototype, "TrustedScriptURL");
  tagInterface(TrustedTypePolicy.prototype, "TrustedTypePolicy");
  tagInterface(TrustedTypePolicyFactory.prototype, "TrustedTypePolicyFactory");
  tagInterface(SecurityPolicyViolationEvent.prototype, "SecurityPolicyViolationEvent");
  tagInterface(ReportBodyFallback.prototype, "ReportBody");
  tagInterface(ReportFallback.prototype, "Report");
  Object.defineProperty(TrustedTypePolicyFactory.prototype.createPolicy, "length", {
    value: 1,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(SecurityPolicyViolationEvent, "length", {
    value: 1,
    writable: false,
    enumerable: false,
    configurable: true,
  });

  const EMPTY_HTML = new TrustedHTML(INTERNAL_TOKEN, "");
  const EMPTY_SCRIPT = new TrustedScript(INTERNAL_TOKEN, "");
  const factory = new TrustedTypePolicyFactory(INTERNAL_TOKEN);

  function applyTrustedTypesDirectives(
    factoryState: FactoryState,
    name: string,
    alreadyCreated: boolean,
  ): void {
    const policies = factoryState.env.getCspPolicies?.() ?? { enforcing: [], reportOnly: [] };
    for (const policy of policies.reportOnly) {
      const tokens = policy.directives.get("trusted-types");
      if (tokens === undefined || !nameViolatesDirective(tokens, name, alreadyCreated)) continue;
      emitCspViolation({
        effectiveDirective: "trusted-types",
        originalPolicy: policy.text,
        sample: name,
        disposition: "report",
      });
    }
    let violated = false;
    for (const policy of policies.enforcing) {
      const tokens = policy.directives.get("trusted-types");
      if (tokens === undefined || !nameViolatesDirective(tokens, name, alreadyCreated)) continue;
      violated = true;
      emitCspViolation({
        effectiveDirective: "trusted-types",
        originalPolicy: policy.text,
        sample: name,
        disposition: "enforce",
      });
    }
    if (!violated) return;
    throw new TypeError(
      "Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': " +
        `Policy "${name}" disallowed.`,
    );
  }

  function queueSecurityReport(
    type: string,
    url: string,
    bodyFields: Record<string, unknown>,
  ): void {
    const body = new ReportBodyFallback(INTERNAL_TOKEN, bodyFields);
    const report = new ReportFallback(INTERNAL_TOKEN, type, url, body);
    state.reportBuffer.push(report);
    if (state.reportBuffer.length > MAX_REPORT_QUEUE_DEPTH) {
      state.reportBuffer.splice(0, state.reportBuffer.length - MAX_REPORT_QUEUE_DEPTH);
    }
  }

  function emitCspViolation(
    violation: CspViolationInit,
    target?: object | null,
  ): SecurityPolicyViolationEventLike {
    const documentURI = violation.documentURI ?? env.getDocumentUrl?.() ?? "";
    const referrer = violation.referrer ?? env.getReferrer?.() ?? "";
    const blockedURI = violation.blockedURI ?? "";
    const effectiveDirective = violation.effectiveDirective ?? "";
    const violatedDirective = violation.violatedDirective ?? violation.effectiveDirective ?? "";
    const originalPolicy = violation.originalPolicy ?? "";
    const sourceFile = violation.sourceFile ?? "";
    const sample = (violation.sample ?? "").slice(0, MAX_VIOLATION_SAMPLE_LENGTH);
    const disposition = violation.disposition ?? "enforce";
    const statusCode = violation.statusCode ?? env.getStatusCode?.() ?? 200;
    const lineNumber = violation.lineNumber ?? 0;
    const columnNumber = violation.columnNumber ?? 0;

    const event = new SecurityPolicyViolationEvent("securitypolicyviolation", {
      bubbles: true,
      cancelable: false,
      composed: true,
      documentURI,
      referrer,
      blockedURI,
      effectiveDirective,
      violatedDirective,
      originalPolicy,
      sourceFile,
      sample,
      disposition,
      statusCode,
      lineNumber,
      columnNumber,
    });

    const dispatchTarget = target ?? env.document ?? env.window ?? null;
    if (dispatchTarget !== null) {
      const dispatch = env.dispatchTrustedEvent ?? defaultDispatchEvent;
      dispatch(dispatchTarget, event);
    }

    queueSecurityReport("csp-violation", documentURI, {
      documentURL: documentURI,
      referrer: referrer === "" ? null : referrer,
      blockedURL: blockedURI === "" ? null : blockedURI,
      effectiveDirective,
      originalPolicy,
      sourceFile: sourceFile === "" ? null : sourceFile,
      sample: sample === "" ? null : sample,
      disposition,
      statusCode,
      lineNumber: lineNumber === 0 ? null : lineNumber,
      columnNumber: columnNumber === 0 ? null : columnNumber,
    });
    return event;
  }

  function takeQueuedReports(): readonly unknown[] {
    return state.reportBuffer.slice();
  }

  function reset(): void {
    state.createdNames.clear();
    state.defaultPolicy = null;
    state.reportBuffer.length = 0;
  }

  function publishGlobal(key: string, value: unknown, writable: boolean): void {
    const descriptor: PropertyDescriptor = {
      value,
      writable,
      enumerable: false,
      configurable: true,
    };
    Object.defineProperty(env.global, key, descriptor);
    const window = env.window;
    if (window === undefined || window === null || window === env.global) return;
    Object.defineProperty(window, key, descriptor);
  }

  const reportBodyConstructor = env.ReportBody ?? ReportBodyFallback;
  const reportConstructor = env.Report ?? ReportFallback;
  publishGlobal("SecurityPolicyViolationEvent", SecurityPolicyViolationEvent, true);
  if (env.exposeTrustedTypes !== false) {
    publishGlobal("trustedTypes", factory, false);
    publishGlobal("TrustedTypePolicyFactory", TrustedTypePolicyFactory, true);
    publishGlobal("TrustedTypePolicy", TrustedTypePolicy, true);
    publishGlobal("TrustedHTML", TrustedHTML, true);
    publishGlobal("TrustedScript", TrustedScript, true);
    publishGlobal("TrustedScriptURL", TrustedScriptURL, true);
  }
  // Report and ReportBody stay off the global objects: they are reached only through the handle.

  return {
    trustedTypes: factory,
    TrustedTypePolicyFactory,
    TrustedTypePolicy,
    TrustedHTML,
    TrustedScript,
    TrustedScriptURL,
    SecurityPolicyViolationEvent,
    Report: reportConstructor,
    ReportBody: reportBodyConstructor,
    emitCspViolation,
    queueSecurityReport,
    takeQueuedReports,
    reset,
  };
}
