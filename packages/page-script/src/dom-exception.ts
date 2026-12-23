// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs a WebIDL-compliant DOMException constructor with legacy constants and brand checks.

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

export function installDomExceptionShim(target: object): void {
  const nativeDomException: unknown = Reflect.get(target, "DOMException");
  const brand = new WeakMap<object, { message: string; name: string }>();
  const DOMException = function (
    this: unknown,
    message: unknown = "",
    name: unknown = "Error",
  ): Error {
    if (!new.target) {
      throw new TypeError("Failed to construct 'DOMException': Please use the 'new' operator.");
    }
    const self: Error = Reflect.construct(Error, [String(message)], new.target);
    Reflect.deleteProperty(self, "message");
    brand.set(self, { message: String(message), name: String(name) });
    return self;
  };
  const proto: object = DOMException.prototype;
  Object.setPrototypeOf(proto, Error.prototype);
  Object.defineProperty(DOMException, "prototype", { writable: false });
  const defineGetter = (
    key: string,
    read: (exception: { message: string; name: string }) => unknown,
  ): void => {
    Object.defineProperty(proto, key, {
      get(this: object): unknown {
        const state = brand.get(this);
        if (!state) {
          throw new TypeError(
            `Illegal invocation: '${key}' getter called on an object that is not a DOMException`,
          );
        }
        return read(state);
      },
      enumerable: true,
      configurable: true,
    });
  };
  defineGetter("message", (exception) => exception.message);
  defineGetter("name", (exception) => exception.name);
  defineGetter("code", (exception) => NAME_TO_CODE[exception.name] ?? 0);
  Object.defineProperty(proto, Symbol.toStringTag, {
    value: "DOMException",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  for (const [key, value] of CONSTANTS) {
    for (const holder of [DOMException, proto]) {
      Object.defineProperty(holder, key, {
        value,
        writable: false,
        enumerable: true,
        configurable: false,
      });
    }
  }
  if (typeof nativeDomException === "function") {
    const nativeProto: unknown = Reflect.get(nativeDomException, "prototype");
    if (typeof nativeProto === "object" && nativeProto !== null) {
      try {
        Object.setPrototypeOf(nativeProto, proto);
        Object.defineProperty(nativeProto, "constructor", {
          value: DOMException,
          writable: true,
          enumerable: false,
          configurable: true,
        });
      } catch {}
    }
  }
  try {
    Object.defineProperty(target, "DOMException", {
      value: DOMException,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  } catch {}
}
