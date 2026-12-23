// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Window compatibility gaps from the WPT corpus: screen geometry, non-throwing prompts,
// reportError, find/print/stop, URL statics, and a NotSupportedError PaymentRequest. It is
// self-contained so the globals hub installs it without an import cycle.

export interface WindowCompatEventTarget {
  addEventListener(type: string, listener: unknown, options?: unknown): void;
  removeEventListener(type: string, listener: unknown, options?: unknown): void;
  dispatchEvent(event: unknown): boolean;
}

export interface WindowCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly window?: object | null;
  readonly EventTarget?: {
    new (): WindowCompatEventTarget;
    readonly prototype: WindowCompatEventTarget;
  };
  readonly Event?: new (type: string, init?: { bubbles?: boolean; cancelable?: boolean }) => object;
  readonly ErrorEvent?: new (
    type: string,
    init?: {
      bubbles?: boolean;
      cancelable?: boolean;
      message?: string;
      filename?: string;
      lineno?: number;
      colno?: number;
      error?: unknown;
    },
  ) => object;
  readonly DOMException?: new (message?: string, name?: string) => Error;
  readonly URL?: {
    new (url: string, base?: string): { href: string };
    readonly prototype: object;
  };
  readonly isSecureContext?: boolean;
  readonly getDocumentUrl?: () => string;
  readonly getInnerDims?: () => { width: number; height: number };
  readonly getOuterDims?: () => { width: number; height: number };
  readonly getScreenPosition?: () => { x: number; y: number };
  readonly dispatchTrustedEvent?: (target: object, event: object) => boolean;
  readonly onPrint?: () => void;
  readonly onStop?: () => void;
}

export interface WindowCompatHandle {
  readonly PaymentRequest: Function | null;
  readonly reset: () => void;
}

type EventCtorLike = NonNullable<WindowCompatEnv["Event"]>;
type ErrorEventCtorLike = NonNullable<WindowCompatEnv["ErrorEvent"]>;
type DOMExceptionCtorLike = NonNullable<WindowCompatEnv["DOMException"]>;
type UrlCtorLike = NonNullable<WindowCompatEnv["URL"]>;
type EventTargetCtorLike = NonNullable<WindowCompatEnv["EventTarget"]>;

type ScreenAxis = "x" | "y";
type DimensionAxis = "width" | "height";
type PaymentRequestStateName = "created" | "interactive" | "closed";
type PaymentShippingType = "shipping" | "delivery" | "pickup";

interface PaymentRequestState {
  id: string;
  state: PaymentRequestStateName;
  shippingAddress: null;
  shippingOption: string | null;
  shippingType: PaymentShippingType | null;
}

interface ReportedErrorLocation {
  readonly filename: string;
  readonly lineno: number;
  readonly colno: number;
}

interface ReportedErrorDetails extends ReportedErrorLocation {
  readonly message: string;
}

interface IteratorStep {
  readonly done: boolean;
  readonly value: unknown;
}

interface Dimensions {
  readonly width: number;
  readonly height: number;
}

const MAX_REPORT_ERROR_DEPTH = 16;
const MAX_STACK_CHARACTERS = 8192;
const MAX_STACK_LINES = 32;
const MAX_PAYMENT_METHODS = 64;
const ILLEGAL_INVOCATION = "Illegal invocation";
const STACK_FRAME = /([a-zA-Z][a-zA-Z0-9+.-]*:\S*?):(\d+):(\d+)\)?$/;
const CURRENCY_PATTERN = /^[A-Za-z]{3}$/;
const DECIMAL_PATTERN = /^-?[0-9]+(\.[0-9]+)?$/;
const PAYMENT_HANDLER_NAMES: readonly string[] = [
  "onshippingaddresschange",
  "onshippingoptionchange",
  "onpaymentmethodchange",
];

const NativeError = Error;
const paymentStates = new WeakMap<object, PaymentRequestState>();
const paymentHandlers = new WeakMap<object, Map<string, Function>>();
const installedStops = new WeakSet<Function>();

let reportErrorDepth = 0;
let isPrinting = false;
let paymentIdSeq = 0;

class FallbackEventTarget implements WindowCompatEventTarget {
  addEventListener(_type: string, _listener: unknown, _options?: unknown): void {}

  removeEventListener(_type: string, _listener: unknown, _options?: unknown): void {}

  dispatchEvent(_event: unknown): boolean {
    return true;
  }
}

function isObjectValue(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

function toDomString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

function toFiniteInt(value: unknown, fallback: number): number {
  if (typeof value !== "number" || !Number.isFinite(value)) return fallback;
  return Math.trunc(value);
}

function clampNonNegative(value: unknown): number {
  return Math.max(0, toFiniteInt(value, 0));
}

function readConstructor<T>(
  target: Record<PropertyKey, unknown>,
  key: string,
  guard: (value: unknown) => value is T,
): T | null {
  const value: unknown = Reflect.get(target, key);
  return guard(value) ? value : null;
}

function isEventCtor(value: unknown): value is EventCtorLike {
  return typeof value === "function";
}

function isErrorEventCtor(value: unknown): value is ErrorEventCtorLike {
  return typeof value === "function";
}

function isDomExceptionCtor(value: unknown): value is DOMExceptionCtorLike {
  return typeof value === "function";
}

function isUrlCtor(value: unknown): value is UrlCtorLike {
  return typeof value === "function";
}

function isEventTargetCtor(value: unknown): value is EventTargetCtorLike {
  return typeof value === "function" && typeof Reflect.get(value, "prototype") === "object";
}

function defineMethod(
  target: object,
  name: string,
  method: Function,
  length: number,
  enumerable = true,
): void {
  Object.defineProperty(method, "name", { value: name, configurable: true });
  Object.defineProperty(method, "length", { value: length, configurable: true });
  Object.defineProperty(target, name, {
    value: method,
    writable: true,
    enumerable,
    configurable: true,
  });
}

function defineReplaceable(target: object, name: string, getter: () => number): void {
  const shadow = function (this: object, value: unknown): void {
    Object.defineProperty(this, name, {
      value,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  };
  Object.defineProperty(target, name, {
    get: getter,
    set: shadow,
    enumerable: true,
    configurable: true,
  });
}

function screenCoordinate(env: WindowCompatEnv, axis: ScreenAxis): number {
  try {
    return toFiniteInt(env.getScreenPosition?.()[axis], 0);
  } catch {
    return 0;
  }
}

function dimensionOf(target: object, key: string): number {
  try {
    const value: unknown = Reflect.get(target, key);
    return clampNonNegative(value);
  } catch {
    return 0;
  }
}

function existingDimension(env: WindowCompatEnv, key: string): number {
  const primary = dimensionOf(env.window ?? env.global, key);
  return primary > 0 ? primary : dimensionOf(env.global, key);
}

function existingInnerDims(env: WindowCompatEnv): Dimensions {
  return {
    width: existingDimension(env, "innerWidth"),
    height: existingDimension(env, "innerHeight"),
  };
}

function innerDims(env: WindowCompatEnv): Dimensions {
  try {
    const dims = env.getInnerDims?.();
    if (dims !== undefined) {
      return { width: clampNonNegative(dims.width), height: clampNonNegative(dims.height) };
    }
  } catch {
    // Fall through to the target's own inner dimensions.
  }
  return existingInnerDims(env);
}

function outerDimension(env: WindowCompatEnv, axis: DimensionAxis): number {
  const inner = innerDims(env)[axis];
  try {
    const outer = env.getOuterDims?.();
    if (outer === undefined) return inner;
    return Math.max(inner, clampNonNegative(outer[axis]));
  } catch {
    return inner;
  }
}

function installGeometry(target: object, env: WindowCompatEnv): void {
  defineReplaceable(target, "screenX", () => screenCoordinate(env, "x"));
  defineReplaceable(target, "screenLeft", () => screenCoordinate(env, "x"));
  defineReplaceable(target, "screenY", () => screenCoordinate(env, "y"));
  defineReplaceable(target, "screenTop", () => screenCoordinate(env, "y"));
  defineReplaceable(target, "outerWidth", () => outerDimension(env, "width"));
  defineReplaceable(target, "outerHeight", () => outerDimension(env, "height"));
}

function ensureWindowReceiver(receiver: unknown, env: WindowCompatEnv): void {
  if (
    receiver !== undefined &&
    receiver !== null &&
    receiver !== env.global &&
    receiver !== env.window
  ) {
    throw new TypeError(ILLEGAL_INVOCATION);
  }
}

function createConfirm(env: WindowCompatEnv): (this: unknown, message?: unknown) => boolean {
  return function confirm(this: unknown, message?: unknown): boolean {
    ensureWindowReceiver(this, env);
    if (arguments.length > 0 && message !== undefined) toDomString(message);
    return false;
  };
}

function createPrompt(
  env: WindowCompatEnv,
): (this: unknown, message?: unknown, defaultValue?: unknown) => null {
  return function prompt(this: unknown, message?: unknown, defaultValue?: unknown): null {
    ensureWindowReceiver(this, env);
    if (arguments.length > 0 && message !== undefined) toDomString(message);
    if (arguments.length > 1 && defaultValue !== undefined) toDomString(defaultValue);
    return null;
  };
}

function createFind(env: WindowCompatEnv): (this: unknown) => boolean {
  return function find(this: unknown): boolean {
    ensureWindowReceiver(this, env);
    return false;
  };
}

function dispatchEventToWindow(env: WindowCompatEnv, event: object): void {
  const target = env.window ?? env.global;
  if (env.dispatchTrustedEvent !== undefined) {
    env.dispatchTrustedEvent(target, event);
    return;
  }
  const dispatchEvent: unknown = Reflect.get(target, "dispatchEvent");
  if (typeof dispatchEvent !== "function") return;
  Reflect.apply(dispatchEvent, target, [event]);
}

function ownStringData(value: object, key: string): string | undefined {
  const descriptor = Object.getOwnPropertyDescriptor(value, key);
  if (descriptor === undefined || !("value" in descriptor)) return undefined;
  return typeof descriptor.value === "string" ? descriptor.value : undefined;
}

function primitiveErrorText(value: unknown): string {
  return typeof value === "symbol" ? Symbol.prototype.toString.call(value) : toDomString(value);
}

function errorInstanceText(error: Error): string {
  const name = ownStringData(error, "name");
  const message = ownStringData(error, "message");
  if (name === undefined && message === undefined) {
    return Object.prototype.toString.call(error);
  }
  if (message === undefined) return name ?? "Error";
  return `${name ?? "Error"}: ${message}`;
}

function reportErrorMessage(error: unknown): string {
  if (error === null || (typeof error !== "object" && typeof error !== "function")) {
    return `Uncaught ${primitiveErrorText(error)}`;
  }
  if (error instanceof NativeError) return `Uncaught ${errorInstanceText(error)}`;
  return "Uncaught Object";
}

function locationFromStack(stack: string): ReportedErrorLocation | null {
  const lines = stack.slice(0, MAX_STACK_CHARACTERS).split("\n");
  const limit = Math.min(lines.length, MAX_STACK_LINES);
  for (let index = 0; index < limit; index += 1) {
    const match = STACK_FRAME.exec(lines[index] ?? "");
    if (match === null) continue;
    const lineno = Number(match[2]);
    const colno = Number(match[3]);
    if (lineno > 0 && colno > 0) return { filename: match[1] ?? "", lineno, colno };
  }
  return null;
}

function documentUrl(env: WindowCompatEnv): string {
  try {
    return env.getDocumentUrl?.() ?? "";
  } catch {
    return "";
  }
}

function fallbackLocation(env: WindowCompatEnv): ReportedErrorLocation {
  const filename = documentUrl(env);
  return filename === ""
    ? { filename: "", lineno: 0, colno: 0 }
    : { filename, lineno: 1, colno: 1 };
}

function reportErrorLocation(env: WindowCompatEnv, error: unknown): ReportedErrorLocation {
  if (error instanceof NativeError) {
    const stack = ownStringData(error, "stack");
    if (stack !== undefined) {
      const parsed = locationFromStack(stack);
      if (parsed !== null) return parsed;
    }
  }
  return fallbackLocation(env);
}

function describeReportedError(env: WindowCompatEnv, error: unknown): ReportedErrorDetails {
  return {
    message: reportErrorMessage(error),
    ...reportErrorLocation(env, error),
  };
}

function withErrorFields(event: object, details: ReportedErrorDetails, error: unknown): object {
  Object.defineProperties(event, {
    message: { value: details.message, enumerable: true, configurable: true },
    filename: { value: details.filename, enumerable: true, configurable: true },
    lineno: { value: details.lineno, enumerable: true, configurable: true },
    colno: { value: details.colno, enumerable: true, configurable: true },
    error: { value: error, enumerable: true, configurable: true },
  });
  return event;
}

function createErrorEvent(
  env: WindowCompatEnv,
  details: ReportedErrorDetails,
  error: unknown,
): object {
  const ErrorEventCtor =
    env.ErrorEvent ?? readConstructor(env.global, "ErrorEvent", isErrorEventCtor);
  if (ErrorEventCtor !== null) {
    return new ErrorEventCtor("error", {
      bubbles: false,
      cancelable: true,
      message: details.message,
      filename: details.filename,
      lineno: details.lineno,
      colno: details.colno,
      error,
    });
  }
  const EventCtor = env.Event ?? readConstructor(env.global, "Event", isEventCtor);
  const event =
    EventCtor === null
      ? { type: "error", bubbles: false, cancelable: true }
      : new EventCtor("error", { bubbles: false, cancelable: true });
  return withErrorFields(event, details, error);
}

function dispatchReportedError(env: WindowCompatEnv, error: unknown): void {
  if (reportErrorDepth >= MAX_REPORT_ERROR_DEPTH) return;
  reportErrorDepth += 1;
  try {
    const details = describeReportedError(env, error);
    dispatchEventToWindow(env, createErrorEvent(env, details, error));
  } finally {
    reportErrorDepth = Math.max(0, reportErrorDepth - 1);
  }
}

function createReportError(env: WindowCompatEnv): (this: unknown, error?: unknown) => void {
  return function reportError(this: unknown, error?: unknown): void {
    ensureWindowReceiver(this, env);
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'reportError' on 'Window': 1 argument required, but only 0 present.",
      );
    }
    dispatchReportedError(env, error);
  };
}

function createPrintEvent(env: WindowCompatEnv, type: string): object {
  const EventCtor = env.Event ?? readConstructor(env.global, "Event", isEventCtor);
  if (EventCtor === null) return { type, bubbles: false, cancelable: false };
  return new EventCtor(type, { bubbles: false, cancelable: false });
}

function createPrint(env: WindowCompatEnv): (this: unknown) => void {
  return function print(this: unknown): void {
    ensureWindowReceiver(this, env);
    if (isPrinting) return;
    isPrinting = true;
    try {
      dispatchEventToWindow(env, createPrintEvent(env, "beforeprint"));
      env.onPrint?.();
    } finally {
      try {
        dispatchEventToWindow(env, createPrintEvent(env, "afterprint"));
      } finally {
        isPrinting = false;
      }
    }
  };
}

function previousStop(target: object): Function | null {
  const value: unknown = Reflect.get(target, "stop");
  if (typeof value !== "function" || installedStops.has(value)) return null;
  return value;
}

function createStop(env: WindowCompatEnv, target: object): (this: unknown) => void {
  const previous = previousStop(target);
  const stop = function stop(this: unknown): void {
    ensureWindowReceiver(this, env);
    if (previous !== null) Reflect.apply(previous, target, []);
    env.onStop?.();
  };
  installedStops.add(stop);
  return stop;
}

function tryParseUrl(
  UrlCtor: UrlCtorLike,
  urlArg: unknown,
  hasBase: boolean,
  baseArg: unknown,
): { href: string } | null {
  const url = toDomString(urlArg);
  const base = hasBase && baseArg !== undefined ? toDomString(baseArg) : undefined;
  try {
    return base === undefined ? new UrlCtor(url) : new UrlCtor(url, base);
  } catch {
    return null;
  }
}

function createUrlParse(
  UrlCtor: UrlCtorLike,
): (this: unknown, url?: unknown, base?: unknown) => { href: string } | null {
  return function parse(this: unknown, url?: unknown, base?: unknown): { href: string } | null {
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'parse' on 'URL': 1 argument required, but only 0 present.",
      );
    }
    return tryParseUrl(UrlCtor, url, arguments.length >= 2, base);
  };
}

function createUrlCanParse(
  UrlCtor: UrlCtorLike,
): (this: unknown, url?: unknown, base?: unknown) => boolean {
  return function canParse(this: unknown, url?: unknown, base?: unknown): boolean {
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'canParse' on 'URL': 1 argument required, but only 0 present.",
      );
    }
    return tryParseUrl(UrlCtor, url, arguments.length >= 2, base) !== null;
  };
}

function installUrlStatics(env: WindowCompatEnv): void {
  const UrlCtor = env.URL ?? readConstructor(env.global, "URL", isUrlCtor);
  if (UrlCtor === null) return;
  defineMethod(UrlCtor, "parse", createUrlParse(UrlCtor), 1, false);
  defineMethod(UrlCtor, "canParse", createUrlCanParse(UrlCtor), 1, false);
}

function eventTargetBase(env: WindowCompatEnv): EventTargetCtorLike {
  return (
    env.EventTarget ??
    readConstructor(env.global, "EventTarget", isEventTargetCtor) ??
    FallbackEventTarget
  );
}

function paymentStateOf(receiver: unknown): PaymentRequestState {
  const state = isObjectValue(receiver) ? paymentStates.get(receiver) : undefined;
  if (state === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return state;
}

function paymentHandlerOf(receiver: unknown, name: string): Function | null {
  if (!isObjectValue(receiver)) throw new TypeError(ILLEGAL_INVOCATION);
  return paymentHandlers.get(receiver)?.get(name) ?? null;
}

function setPaymentHandler(receiver: unknown, name: string, value: unknown): void {
  if (!isObjectValue(receiver)) throw new TypeError(ILLEGAL_INVOCATION);
  const handler = typeof value === "function" ? value : null;
  if (handler === null) {
    paymentHandlers.get(receiver)?.delete(name);
    return;
  }
  let handlers = paymentHandlers.get(receiver);
  if (handlers === undefined) {
    handlers = new Map<string, Function>();
    paymentHandlers.set(receiver, handlers);
  }
  handlers.set(name, handler);
}

function createPaymentHandlerGetter(name: string): (this: unknown) => Function | null {
  return function (this: unknown): Function | null {
    return paymentHandlerOf(this, name);
  };
}

function createPaymentHandlerSetter(name: string): (this: unknown, value: unknown) => void {
  return function (this: unknown, value: unknown): void {
    setPaymentHandler(this, name, value);
  };
}

function installPaymentHandlers(proto: object): void {
  for (const name of PAYMENT_HANDLER_NAMES) {
    Object.defineProperty(proto, name, {
      get: createPaymentHandlerGetter(name),
      set: createPaymentHandlerSetter(name),
      enumerable: true,
      configurable: true,
    });
  }
}

function nextPaymentMethod(record: object): IteratorStep {
  const next: unknown = Reflect.get(record, "next");
  if (typeof next !== "function") {
    throw new TypeError("PaymentRequest methodData iterator is malformed.");
  }
  const result: unknown = Reflect.apply(next, record, []);
  if (!isObjectValue(result)) {
    throw new TypeError("PaymentRequest methodData iterator result must be an object.");
  }
  return {
    done: Reflect.get(result, "done") === true,
    value: Reflect.get(result, "value"),
  };
}

function supportedMethodsOf(value: unknown): string {
  if (!isObjectValue(value)) throw new TypeError("Payment method data must be an object.");
  const supportedMethods: unknown = Reflect.get(value, "supportedMethods");
  if (supportedMethods === undefined) {
    throw new TypeError("Payment method supportedMethods is required.");
  }
  const identifier = toDomString(supportedMethods);
  if (identifier === "") throw new TypeError("Payment method supportedMethods must not be empty.");
  return identifier;
}

function readPaymentMethodsFromRecord(record: object): string[] {
  const methods: string[] = [];
  const seen = new Set<string>();
  for (let index = 0; index <= MAX_PAYMENT_METHODS; index += 1) {
    const step = nextPaymentMethod(record);
    if (step.done) return methods;
    if (index === MAX_PAYMENT_METHODS) {
      throw new TypeError("PaymentRequest methodData has too many entries.");
    }
    const identifier = supportedMethodsOf(step.value);
    if (seen.has(identifier)) throw new RangeError(`Duplicate payment method "${identifier}".`);
    seen.add(identifier);
    methods.push(identifier);
  }
  return methods;
}

function validatePaymentMethods(methodData: unknown): void {
  if (!isObjectValue(methodData)) {
    throw new TypeError("PaymentRequest methodData must be a sequence.");
  }
  const iterator: unknown = Reflect.get(methodData, Symbol.iterator);
  if (typeof iterator !== "function") {
    throw new TypeError("PaymentRequest methodData must be iterable.");
  }
  const record: unknown = Reflect.apply(iterator, methodData, []);
  if (!isObjectValue(record)) {
    throw new TypeError("PaymentRequest methodData iterator must return an object.");
  }
  if (readPaymentMethodsFromRecord(record).length === 0) {
    throw new TypeError("At least one payment method is required.");
  }
}

function validateCurrency(value: unknown): void {
  if (typeof value !== "string" || !CURRENCY_PATTERN.test(value)) {
    throw new RangeError("PaymentRequest currency must be a 3-letter ISO 4217 code.");
  }
}

function validateTotalValue(value: unknown): void {
  const text = toDomString(value);
  if (!DECIMAL_PATTERN.test(text)) {
    throw new TypeError("PaymentRequest total value must be a decimal monetary value.");
  }
  if (text.startsWith("-")) {
    throw new RangeError("PaymentRequest total value must not be negative.");
  }
}

function validatePaymentTotal(details: object): void {
  const total: unknown = Reflect.get(details, "total");
  if (!isObjectValue(total)) {
    throw new TypeError("PaymentRequest details.total must be an object.");
  }
  const label: unknown = Reflect.get(total, "label");
  if (typeof label !== "string") {
    throw new TypeError("PaymentRequest details.total.label must be a string.");
  }
  const amount: unknown = Reflect.get(total, "amount");
  if (!isObjectValue(amount)) {
    throw new TypeError("PaymentRequest details.total.amount must be an object.");
  }
  validateCurrency(Reflect.get(amount, "currency"));
  validateTotalValue(Reflect.get(amount, "value"));
}

function paymentDetailsObject(details: unknown): object {
  if (!isObjectValue(details)) throw new TypeError("PaymentRequest details must be an object.");
  return details;
}

function paymentRequestId(details: object): string {
  const id: unknown = Reflect.get(details, "id");
  if (id !== undefined) return toDomString(id);
  paymentIdSeq += 1;
  return `ks-pay-${paymentIdSeq}-${Math.random().toString(36).slice(2, 10)}`;
}

function shippingTypeOf(options: unknown): PaymentShippingType | null {
  if (!isObjectValue(options)) return null;
  if (!Reflect.get(options, "requestShipping")) return null;
  const shippingType: unknown = Reflect.get(options, "shippingType");
  if (shippingType === undefined) return "shipping";
  if (shippingType === "shipping" || shippingType === "delivery" || shippingType === "pickup") {
    return shippingType;
  }
  throw new TypeError("PaymentRequest shippingType must be 'shipping', 'delivery' or 'pickup'.");
}

function createPaymentRequestState(
  methodData: unknown,
  details: unknown,
  options: unknown,
): PaymentRequestState {
  validatePaymentMethods(methodData);
  const detailObject = paymentDetailsObject(details);
  validatePaymentTotal(detailObject);
  return {
    id: paymentRequestId(detailObject),
    state: "created",
    shippingAddress: null,
    shippingOption: null,
    shippingType: shippingTypeOf(options),
  };
}

function createPaymentRequestClass(env: WindowCompatEnv): Function {
  const EventTargetBase = eventTargetBase(env);
  const DomExceptionCtor =
    env.DOMException ?? readConstructor(env.global, "DOMException", isDomExceptionCtor);

  const domException = (name: string, message: string): Error => {
    if (DomExceptionCtor !== null) return new DomExceptionCtor(message, name);
    const error = new NativeError(message);
    error.name = name;
    return error;
  };
  const invalidState = (): Error =>
    domException("InvalidStateError", "The payment request is not in the required state.");

  class PaymentRequest {
    constructor(methodData?: unknown, details?: unknown, options?: unknown) {
      if (arguments.length < 2) {
        throw new TypeError(
          "Failed to construct 'PaymentRequest': 2 arguments required, but only " +
            arguments.length +
            " present.",
        );
      }
      paymentStates.set(this, createPaymentRequestState(methodData, details, options));
    }

    get id(): string {
      return paymentStateOf(this).id;
    }

    get shippingAddress(): null {
      paymentStateOf(this);
      return null;
    }

    get shippingOption(): string | null {
      return paymentStateOf(this).shippingOption;
    }

    get shippingType(): PaymentShippingType | null {
      return paymentStateOf(this).shippingType;
    }

    canMakePayment(): Promise<boolean> {
      return new Promise<boolean>((resolve, reject) => {
        const state = paymentStateOf(this);
        if (state.state !== "created") {
          reject(invalidState());
          return;
        }
        resolve(false);
      });
    }

    show(): Promise<never> {
      return new Promise<never>((_resolve, reject) => {
        const state = paymentStateOf(this);
        if (state.state !== "created") {
          reject(invalidState());
          return;
        }
        state.state = "closed";
        reject(domException("NotSupportedError", "The payment method is not supported."));
      });
    }

    abort(): Promise<undefined> {
      return new Promise<undefined>((resolve, reject) => {
        const state = paymentStateOf(this);
        if (state.state !== "interactive") {
          reject(invalidState());
          return;
        }
        state.state = "closed";
        resolve(undefined);
      });
    }
  }

  Object.defineProperty(PaymentRequest, "length", {
    value: 2,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(PaymentRequest.prototype, Symbol.toStringTag, {
    value: "PaymentRequest",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.setPrototypeOf(PaymentRequest.prototype, EventTargetBase.prototype);
  Object.setPrototypeOf(PaymentRequest, EventTargetBase);
  installPaymentHandlers(PaymentRequest.prototype);
  return PaymentRequest;
}

function installPaymentRequest(env: WindowCompatEnv, targets: readonly object[]): Function | null {
  if (env.isSecureContext === false) return null;
  const PaymentRequest = createPaymentRequestClass(env);
  for (const target of targets) {
    Object.defineProperty(target, "PaymentRequest", {
      value: PaymentRequest,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  }
  return PaymentRequest;
}

function compatTargets(env: WindowCompatEnv): object[] {
  const global = env.global;
  if (env.window === undefined || env.window === null || env.window === global) return [global];
  return [env.window, global];
}

export function installWindowCompat(env: WindowCompatEnv): WindowCompatHandle {
  const targets = compatTargets(env);
  const confirm = createConfirm(env);
  const prompt = createPrompt(env);
  const reportError = createReportError(env);
  const find = createFind(env);
  const print = createPrint(env);
  for (const target of targets) {
    installGeometry(target, env);
    defineMethod(target, "confirm", confirm, 0);
    defineMethod(target, "prompt", prompt, 0);
    defineMethod(target, "reportError", reportError, 1);
    defineMethod(target, "find", find, 0);
    defineMethod(target, "print", print, 0);
    defineMethod(target, "stop", createStop(env, target), 0);
  }
  installUrlStatics(env);
  const PaymentRequest = installPaymentRequest(env, targets);
  return { PaymentRequest, reset: resetWindowCompatState };
}

export function resetWindowCompatState(): void {
  reportErrorDepth = 0;
  isPrinting = false;
  paymentIdSeq = 0;
}
