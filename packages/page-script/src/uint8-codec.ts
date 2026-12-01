// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Uint8Array base64 and hex codecs from the TC39 proposal Chrome ships. Boa lacks all six, so the
// same source installs on the V8 realm's constructor and, through `ks_eval_page`, on boa's.
// https://tc39.es/proposal-arraybuffer-base64/

// Plain ES5/ES2015 so it parses unchanged on boa: no TypeScript syntax, no template literals, no
// class, no spread, no optional chaining, and no captures outside the `ctor` parameter.
export const UINT8_CODEC_SOURCE = String.raw`(function (ctor) {
  "use strict";
  var proto = ctor.prototype;
  if (typeof proto.toBase64 === "function") return;

  var STANDARD = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  var URL_SAFE = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
  var HEX_DIGITS = "0123456789abcdef";
  var MAX_LENGTH = 9007199254740991;
  var standardValues = [];
  var urlValues = [];
  var index;
  for (index = 0; index < 256; index++) {
    standardValues[index] = -1;
    urlValues[index] = -1;
  }
  for (index = 0; index < 64; index++) {
    standardValues[STANDARD.charCodeAt(index)] = index;
    urlValues[URL_SAFE.charCodeAt(index)] = index;
  }

  function syntaxError(message) {
    return new SyntaxError(message);
  }

  function isUint8Array(value) {
    if (value instanceof ctor) return true;
    try {
      return Object.prototype.toString.call(value) === "[object Uint8Array]";
    } catch (e) {
      return false;
    }
  }

  function requireReceiver(value) {
    if (!isUint8Array(value)) {
      throw new TypeError("Receiver is not a Uint8Array");
    }
    return value;
  }

  function requireString(value) {
    if (typeof value !== "string") {
      throw new TypeError("input argument must be a string");
    }
    return value;
  }

  // GetOptionsObject: undefined reads as an empty dictionary; null, primitives and symbols throw.
  function optionsObject(options) {
    if (options === undefined) return {};
    if (options === null || (typeof options !== "object" && typeof options !== "function")) {
      throw new TypeError("Options must be an object");
    }
    return options;
  }

  function getOption(options, name, allowed, fallback) {
    var value = options[name];
    if (value === undefined) return fallback;
    var text = String(value);
    for (var candidate = 0; candidate < allowed.length; candidate++) {
      if (allowed[candidate] === text) return text;
    }
    throw new TypeError("Invalid value for " + name + ": " + text);
  }

  function alphabetOf(options) {
    return getOption(options, "alphabet", ["base64", "base64url"], "base64");
  }

  function lastChunkHandlingOf(options) {
    return getOption(
      options,
      "lastChunkHandling",
      ["loose", "strict", "stop-before-partial"],
      "loose",
    );
  }

  function isAsciiWhitespace(code) {
    return code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d || code === 0x20;
  }

  function hexValue(code) {
    if (code >= 0x30 && code <= 0x39) return code - 0x30;
    if (code >= 0x41 && code <= 0x46) return code - 0x41 + 10;
    if (code >= 0x61 && code <= 0x66) return code - 0x61 + 10;
    return -1;
  }

  // Collects the next chunk of up to four non-whitespace characters. read is the index just past
  // the last character of the chunk, which is what setFromBase64 reports when a later chunk does
  // not fit.
  function scanChunk(input, start) {
    var length = input.length;
    var chunk = "";
    var read = start;
    var position = start;
    while (position < length) {
      var code = input.charCodeAt(position);
      if (!isAsciiWhitespace(code)) {
        chunk += input.charAt(position);
        read = position + 1;
        if (chunk.length === 4) break;
      }
      position++;
    }
    return { chunk: chunk, read: read };
  }

  // Returns { read, bytes }. read counts code units of the original input and stops at the first
  // chunk whose bytes would not fit in maxLength. An empty receiver never reads or validates.
  function decodeBase64(input, alphabet, lastChunkHandling, maxLength) {
    var values = alphabet === "base64url" ? urlValues : standardValues;
    var length = input.length;
    var bytes = [];
    if (maxLength === 0) return { read: 0, bytes: bytes };
    var read = 0;
    while (read < length) {
      var scanned = scanChunk(input, read);
      var chunk = scanned.chunk;
      var chunkLength = chunk.length;
      if (chunkLength === 0) {
        read = length;
        break;
      }
      if (chunkLength === 4 && chunk.indexOf("=") === -1) {
        var v0 = values[chunk.charCodeAt(0)];
        var v1 = values[chunk.charCodeAt(1)];
        var v2 = values[chunk.charCodeAt(2)];
        var v3 = values[chunk.charCodeAt(3)];
        if (
          v0 === undefined ||
          v0 < 0 ||
          v1 === undefined ||
          v1 < 0 ||
          v2 === undefined ||
          v2 < 0 ||
          v3 === undefined ||
          v3 < 0
        ) {
          throw syntaxError("Found a character that cannot be part of a valid base64 string");
        }
        if (bytes.length + 3 > maxLength) break;
        bytes.push((v0 << 2) | (v1 >> 4));
        bytes.push(((v1 & 15) << 4) | (v2 >> 2));
        bytes.push(((v2 & 3) << 6) | v3);
        read = scanned.read;
        if (bytes.length === maxLength) break;
        continue;
      }
      var padIndex = chunk.indexOf("=");
      var padded = padIndex !== -1;
      var dataLength = padded ? padIndex : chunkLength;
      for (var data = 0; data < dataLength; data++) {
        var dataValue = values[chunk.charCodeAt(data)];
        if (dataValue === undefined || dataValue < 0) {
          throw syntaxError("Found a character that cannot be part of a valid base64 string");
        }
      }
      if (padded) {
        if (chunkLength - padIndex > 2 || padIndex < 2) {
          throw syntaxError("Found a character that cannot be part of a valid base64 string");
        }
        for (var pad = padIndex; pad < chunkLength; pad++) {
          if (chunk.charCodeAt(pad) !== 0x3d) {
            throw syntaxError("Found a character that cannot be part of a valid base64 string");
          }
        }
        // Padding ends the input: only ASCII whitespace may follow it.
        for (var tail = scanned.read; tail < length; tail++) {
          if (!isAsciiWhitespace(input.charCodeAt(tail))) {
            throw syntaxError("Found a character that cannot be part of a valid base64 string");
          }
        }
      }
      var b0 = values[chunk.charCodeAt(0)];
      var b1 = dataLength > 1 ? values[chunk.charCodeAt(1)] : 0;
      var b2 = dataLength > 2 ? values[chunk.charCodeAt(2)] : 0;
      var byteCount = dataLength - 1;
      if (chunkLength < 4) {
        // A short chunk is always the last one, so only its own termination rules apply.
        if (lastChunkHandling === "stop-before-partial") break;
        if (padded) {
          throw syntaxError("Found a character that cannot be part of a valid base64 string");
        }
        if (dataLength === 1) {
          throw syntaxError("The base64 input terminates with a single character");
        }
        if (lastChunkHandling === "strict") {
          throw syntaxError("The base64 input terminates with a non-padded partial chunk");
        }
      } else if (lastChunkHandling === "strict") {
        if ((byteCount === 1 && (b1 & 15) !== 0) || (byteCount === 2 && (b2 & 3) !== 0)) {
          throw syntaxError("The base64 input terminates with non-zero padding bits");
        }
      }
      if (bytes.length + byteCount > maxLength) break;
      if (byteCount === 1) {
        bytes.push((b0 << 2) | (b1 >> 4));
      } else {
        bytes.push((b0 << 2) | (b1 >> 4));
        bytes.push(((b1 & 15) << 4) | (b2 >> 2));
      }
      read = length;
      break;
    }
    return { read: read, bytes: bytes };
  }

  function decodeHex(input, maxLength) {
    var length = input.length;
    if (length % 2 !== 0) {
      throw syntaxError("Input string must contain hex characters in even length");
    }
    var bytes = [];
    var read = 0;
    while (read < length) {
      if (bytes.length >= maxLength) break;
      var high = hexValue(input.charCodeAt(read));
      var low = hexValue(input.charCodeAt(read + 1));
      if (high < 0 || low < 0) {
        throw syntaxError("Input string must contain hex characters in even length");
      }
      bytes.push((high << 4) | low);
      read += 2;
    }
    return { read: read, bytes: bytes };
  }

  // Joins char codes in bounded chunks: one fromCharCode.apply over a multi-MiB array exceeds
  // the argument limit, and per-character out += grows superlinearly with the output.
  function charsFromCodes(codes, count) {
    var out = "";
    var chunkSize = 8192;
    for (var start = 0; start < count; start += chunkSize) {
      var end = start + chunkSize < count ? start + chunkSize : count;
      var slice = [];
      for (var index = start; index < end; index++) slice.push(codes[index]);
      out += String.fromCharCode.apply(null, slice);
    }
    return out;
  }

  function toBase64Bytes(bytes, length, alphabet, omitPadding) {
    var chars = alphabet === "base64url" ? URL_SAFE : STANDARD;
    var outLength = Math.ceil(length / 3) * 4;
    if (omitPadding) {
      var remainder = length % 3;
      if (remainder === 1) outLength -= 2;
      else if (remainder === 2) outLength -= 1;
    }
    var codes = new Uint8Array(outLength);
    var out = 0;
    var position = 0;
    while (position + 2 < length) {
      var b0 = bytes[position];
      var b1 = bytes[position + 1];
      var b2 = bytes[position + 2];
      codes[out++] = chars.charCodeAt(b0 >> 2);
      codes[out++] = chars.charCodeAt(((b0 & 3) << 4) | (b1 >> 4));
      codes[out++] = chars.charCodeAt(((b1 & 15) << 2) | (b2 >> 6));
      codes[out++] = chars.charCodeAt(b2 & 63);
      position += 3;
    }
    var remaining = length - position;
    if (remaining === 1) {
      var last = bytes[position];
      codes[out++] = chars.charCodeAt(last >> 2);
      codes[out++] = chars.charCodeAt((last & 3) << 4);
      if (!omitPadding) {
        codes[out++] = 0x3d;
        codes[out++] = 0x3d;
      }
    } else if (remaining === 2) {
      var first = bytes[position];
      var second = bytes[position + 1];
      codes[out++] = chars.charCodeAt(first >> 2);
      codes[out++] = chars.charCodeAt(((first & 3) << 4) | (second >> 4));
      codes[out++] = chars.charCodeAt((second & 15) << 2);
      if (!omitPadding) codes[out++] = 0x3d;
    }
    return charsFromCodes(codes, out);
  }

  function toHexBytes(bytes, length) {
    var codes = new Uint8Array(length * 2);
    var out = 0;
    for (var position = 0; position < length; position++) {
      var byte = bytes[position];
      codes[out++] = HEX_DIGITS.charCodeAt(byte >> 4);
      codes[out++] = HEX_DIGITS.charCodeAt(byte & 15);
    }
    return charsFromCodes(codes, out);
  }

  function copyInto(receiver, bytes) {
    for (var position = 0; position < bytes.length; position++) {
      receiver[position] = bytes[position];
    }
    return bytes.length;
  }

  function toTypedArray(bytes) {
    var result = new ctor(bytes.length);
    for (var position = 0; position < bytes.length; position++) {
      result[position] = bytes[position];
    }
    return result;
  }

  function define(target, name, value) {
    Object.defineProperty(target, name, {
      value: value,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  }

  // Method names and declared arities are the public contract (name and length), so each method
  // is declared with exactly the parameters Chrome reports and reads options off arguments.
  function fromBase64(string) {
    var input = requireString(string);
    var options = optionsObject(arguments[1]);
    var decoded = decodeBase64(
      input,
      alphabetOf(options),
      lastChunkHandlingOf(options),
      MAX_LENGTH,
    );
    return toTypedArray(decoded.bytes);
  }

  function fromHex(string) {
    var decoded = decodeHex(requireString(string), MAX_LENGTH);
    return toTypedArray(decoded.bytes);
  }

  function toBase64() {
    var receiver = requireReceiver(this);
    var options = optionsObject(arguments[0]);
    var omitPadding = options.omitPadding === undefined ? false : Boolean(options.omitPadding);
    return toBase64Bytes(receiver, receiver.length, alphabetOf(options), omitPadding);
  }

  function toHex() {
    var receiver = requireReceiver(this);
    return toHexBytes(receiver, receiver.length);
  }

  function setFromBase64(string) {
    var receiver = requireReceiver(this);
    var input = requireString(string);
    var options = optionsObject(arguments[1]);
    var decoded = decodeBase64(
      input,
      alphabetOf(options),
      lastChunkHandlingOf(options),
      receiver.length,
    );
    return { read: decoded.read, written: copyInto(receiver, decoded.bytes) };
  }

  function setFromHex(string) {
    var receiver = requireReceiver(this);
    var decoded = decodeHex(requireString(string), receiver.length);
    return { read: decoded.read, written: copyInto(receiver, decoded.bytes) };
  }

  if (typeof proto.toBase64 !== "function") define(proto, "toBase64", toBase64);
  if (typeof proto.setFromBase64 !== "function") {
    define(proto, "setFromBase64", setFromBase64);
  }
  if (typeof proto.toHex !== "function") define(proto, "toHex", toHex);
  if (typeof proto.setFromHex !== "function") define(proto, "setFromHex", setFromHex);
  if (typeof ctor.fromBase64 !== "function") define(ctor, "fromBase64", fromBase64);
  if (typeof ctor.fromHex !== "function") define(ctor, "fromHex", fromHex);
})`;

/**
 * Install the codecs on a realm's Uint8Array constructor. The source returns immediately when the
 * constructor already has toBase64, so a native implementation is never overwritten.
 */
export function installUint8Base64Hex(ctor: typeof Uint8Array): void {
  const install = new Function(`return (${UINT8_CODEC_SOURCE});`)() as (
    ctor: typeof Uint8Array,
  ) => void;
  install(ctor);
}
