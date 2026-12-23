// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs WebIDL-compliant DOMException and QuotaExceededError bindings in a realm global.

const NAME_TO_CODE: Record<string, number> = {
  IndexSizeError: 1,
  HierarchyRequestError: 3,
  WrongDocumentError: 4,
  InvalidCharacterError: 5,
  NoModificationAllowedError: 7,
  NotFoundError: 8,
  NotSupportedError: 9,
  InUseAttributeError: 10,
  InvalidStateError: 11,
  SyntaxError: 12,
  InvalidModificationError: 13,
  NamespaceError: 14,
  InvalidAccessError: 15,
  TypeMismatchError: 17,
  SecurityError: 18,
  NetworkError: 19,
  AbortError: 20,
  URLMismatchError: 21,
  QuotaExceededError: 22,
  TimeoutError: 23,
  InvalidNodeTypeError: 24,
  DataCloneError: 25,
};

const CONSTANTS: ReadonlyArray<readonly [string, number]> = [
  ["INDEX_SIZE_ERR", 1],
  ["DOMSTRING_SIZE_ERR", 2],
  ["HIERARCHY_REQUEST_ERR", 3],
  ["WRONG_DOCUMENT_ERR", 4],
  ["INVALID_CHARACTER_ERR", 5],
  ["NO_DATA_ALLOWED_ERR", 6],
  ["NO_MODIFICATION_ALLOWED_ERR", 7],
  ["NOT_FOUND_ERR", 8],
  ["NOT_SUPPORTED_ERR", 9],
  ["INUSE_ATTRIBUTE_ERR", 10],
  ["INVALID_STATE_ERR", 11],
  ["SYNTAX_ERR", 12],
  ["INVALID_MODIFICATION_ERR", 13],
  ["NAMESPACE_ERR", 14],
  ["INVALID_ACCESS_ERR", 15],
  ["VALIDATION_ERR", 16],
  ["TYPE_MISMATCH_ERR", 17],
  ["SECURITY_ERR", 18],
  ["NETWORK_ERR", 19],
  ["ABORT_ERR", 20],
  ["URL_MISMATCH_ERR", 21],
  ["QUOTA_EXCEEDED_ERR", 22],
  ["TIMEOUT_ERR", 23],
  ["INVALID_NODE_TYPE_ERR", 24],
  ["DATA_CLONE_ERR", 25],
];

type DomExceptionState = { message: string; name: string };
type QuotaState = { quota: number | null; requested: number | null };

const shimmedCtors = new WeakSet<Function>();
let capturedNativeDomException: Function | null = null;
let capturedNativeQuotaExceededError: Function | null = null;

function ownGetter(proto: object | null, key: string): (() => unknown) | undefined {
  if (!proto) return undefined;
  const desc = Object.getOwnPropertyDescriptor(proto, key);
  return typeof desc?.get === "function" ? desc.get : undefined;
}

function parseOptionalQuotaNumber(value: unknown, field: string): number | null {
  if (value === undefined) return null;
  const num = Number(value);
  if (!Number.isFinite(num)) {
    throw new TypeError(
      `Failed to construct 'QuotaExceededError': The provided '${field}' value is non-finite.`,
    );
  }
  if (num < 0) {
    throw new RangeError(
      `Failed to construct 'QuotaExceededError': '${field}' must not be negative.`,
    );
  }
  return num;
}

function defineGlobalInterface(targetGlobal: object, name: string, value: Function): void {
  try {
    Object.defineProperty(targetGlobal, name, {
      value,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  } catch {
    try {
      Reflect.set(targetGlobal, name, value);
    } catch {}
  }
}

export function installDomException(targetGlobal: object): void {
  const currentDomEx: unknown = Reflect.get(targetGlobal, "DOMException");
  if (typeof currentDomEx === "function" && !shimmedCtors.has(currentDomEx)) {
    capturedNativeDomException = currentDomEx;
  }
  const currentQuota: unknown = Reflect.get(targetGlobal, "QuotaExceededError");
  if (typeof currentQuota === "function" && !shimmedCtors.has(currentQuota)) {
    capturedNativeQuotaExceededError = currentQuota;
  }

  const NativeDOMException = capturedNativeDomException;
  const nativeProto: object | null =
    NativeDOMException && typeof NativeDOMException.prototype === "object"
      ? (NativeDOMException.prototype as object | null)
      : null;
  const nativeMessageGet = ownGetter(nativeProto, "message");
  const nativeNameGet = ownGetter(nativeProto, "name");
  const nativeCodeGet = ownGetter(nativeProto, "code");

  const brand = new WeakMap<object, DomExceptionState>();

  const DOMException = function DOMException(
    this: unknown,
    message: unknown = "",
    name: unknown = "Error",
  ): Error {
    if (!new.target) {
      throw new TypeError("Failed to construct 'DOMException': Please use the 'new' operator.");
    }
    const msg = String(message);
    const nm = String(name);
    const instance = Reflect.construct(Error, [msg], new.target) as Error;
    Reflect.deleteProperty(instance, "message");
    brand.set(instance, { message: msg, name: nm });
    return instance;
  };
  shimmedCtors.add(DOMException);

  Object.setPrototypeOf(DOMException.prototype, Error.prototype);
  Object.defineProperty(DOMException, "prototype", { writable: false });

  const defineGetter = function (
    key: string,
    read: (exception: DomExceptionState) => unknown,
    nativeGet: (() => unknown) | undefined,
  ): void {
    const holder = {
      get [key](this: object): unknown {
        const domExceptionState = brand.get(this);
        if (domExceptionState) return read(domExceptionState);
        if (nativeGet) return Reflect.apply(nativeGet, this, []);
        throw new TypeError(
          `Illegal invocation: '${key}' getter called on an object that is not a DOMException`,
        );
      },
    };
    const desc = Object.getOwnPropertyDescriptor(holder, key);
    if (!desc?.get) return;
    Object.defineProperty(DOMException.prototype, key, {
      get: desc.get,
      enumerable: true,
      configurable: true,
    });
  };

  defineGetter("message", (exception) => exception.message, nativeMessageGet);
  defineGetter("name", (exception) => exception.name, nativeNameGet);
  defineGetter(
    "code",
    (exception) =>
      Object.prototype.hasOwnProperty.call(NAME_TO_CODE, exception.name)
        ? (NAME_TO_CODE[exception.name] ?? 0)
        : 0,
    nativeCodeGet,
  );

  Object.defineProperty(DOMException.prototype, Symbol.toStringTag, {
    value: "DOMException",
    writable: false,
    enumerable: false,
    configurable: true,
  });

  for (const [key, value] of CONSTANTS) {
    for (const target of [DOMException, DOMException.prototype]) {
      Object.defineProperty(target, key, {
        value,
        writable: false,
        enumerable: true,
        configurable: false,
      });
    }
  }

  // Keep runtime-thrown native DOMExceptions passing instanceof and getter checks.
  if (NativeDOMException && nativeProto) {
    try {
      Object.setPrototypeOf(nativeProto, DOMException.prototype);
      Object.defineProperty(nativeProto, "constructor", {
        value: DOMException,
        writable: true,
        enumerable: false,
        configurable: true,
      });
    } catch {}
  }

  defineGlobalInterface(targetGlobal, "DOMException", DOMException);

  // Keep QuotaExceededError linked to the shimmed DOMException, or install it if absent.
  const NativeQuotaExceededError = capturedNativeQuotaExceededError;
  if (NativeQuotaExceededError && typeof NativeQuotaExceededError.prototype === "object") {
    try {
      Object.setPrototypeOf(NativeQuotaExceededError, DOMException);
      if (NativeQuotaExceededError.prototype !== null) {
        Object.setPrototypeOf(NativeQuotaExceededError.prototype, DOMException.prototype);
      }
      defineGlobalInterface(targetGlobal, "QuotaExceededError", NativeQuotaExceededError);
      return;
    } catch {}
  }

  const quotaBrand = new WeakMap<object, QuotaState>();
  const QuotaExceededError = function QuotaExceededError(
    this: unknown,
    message: unknown = "",
    options: unknown = {},
  ): Error {
    if (!new.target) {
      throw new TypeError(
        "Failed to construct 'QuotaExceededError': Please use the 'new' operator.",
      );
    }
    let quota: number | null = null;
    let requested: number | null = null;
    if (options !== undefined && options !== null) {
      if (typeof options !== "object" && typeof options !== "function") {
        throw new TypeError(
          "Failed to construct 'QuotaExceededError': The provided value is not of type 'QuotaExceededErrorOptions'.",
        );
      }
      quota = parseOptionalQuotaNumber(Reflect.get(options, "quota"), "quota");
      requested = parseOptionalQuotaNumber(Reflect.get(options, "requested"), "requested");
      if (quota !== null && requested !== null && requested < quota) {
        throw new RangeError(
          "Failed to construct 'QuotaExceededError': 'requested' must not be less than 'quota'.",
        );
      }
    }
    const instance = Reflect.construct(
      DOMException,
      [message, "QuotaExceededError"],
      new.target,
    ) as Error;
    quotaBrand.set(instance, { quota, requested });
    return instance;
  };
  shimmedCtors.add(QuotaExceededError);

  Object.setPrototypeOf(QuotaExceededError, DOMException);
  Object.setPrototypeOf(QuotaExceededError.prototype, DOMException.prototype);
  Object.defineProperty(QuotaExceededError, "prototype", { writable: false });

  const defineQuotaGetter = function (key: "quota" | "requested"): void {
    const holder = {
      get [key](this: object): number | null {
        const quotaState = quotaBrand.get(this);
        if (!quotaState) {
          throw new TypeError(
            `Illegal invocation: '${key}' getter called on an object that is not a QuotaExceededError`,
          );
        }
        return quotaState[key];
      },
    };
    const desc = Object.getOwnPropertyDescriptor(holder, key);
    if (!desc?.get) return;
    Object.defineProperty(QuotaExceededError.prototype, key, {
      get: desc.get,
      enumerable: true,
      configurable: true,
    });
  };

  defineQuotaGetter("quota");
  defineQuotaGetter("requested");
  Object.defineProperty(QuotaExceededError.prototype, Symbol.toStringTag, {
    value: "QuotaExceededError",
    writable: false,
    enumerable: false,
    configurable: true,
  });

  defineGlobalInterface(targetGlobal, "QuotaExceededError", QuotaExceededError);
}
