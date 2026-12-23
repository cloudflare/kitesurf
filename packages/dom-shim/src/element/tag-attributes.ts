// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs per-tag reflected attributes and event-handler properties on HTML prototypes.

import { parseUrlForNode } from "../text-encoding.js";
import { WINDOW_EVENT_HANDLERS } from "../event-handler-names.js";
import { installAsOwn } from "../webidl.js";
import { NodeBase } from "../node-base.js";
import {
  asciiLowercaseFast,
  defineAttribute,
  defineReflectedEnum,
  defineReflectedCrossOrigin,
  defineReflectedString,
  defineReflectedUrl,
  defineReflectedBoolean,
  defineReflectedStringNullEmpty,
  defineReflectedEnumWithDefaults,
  defineReflectedLong,
  defineReflectedUnsignedLong,
  htmlParseInteger,
  REFERRER_POLICY_KEYWORDS,
} from "./reflect.js";
import { clearScriptForceAsync, scriptForceAsync } from "../mutations/observer.js";
import { attributeChangeSteps, Element, elementAttributes, reflectedTokenList } from "./element.js";
import { installIdlHandlersOn } from "./event-handlers.js";
import { HTMLInputElement } from "./forms/input.js";
import { HTMLImageElement } from "./image.js";
import { HTMLLegendElement } from "./forms/fieldset.js";
import {
  HTMLDetailsElement,
  HTMLAnchorElement,
  HTMLAreaElement,
  HTMLLinkElement,
  HTMLScriptElement,
  HTMLSourceElement,
  HTMLTrackElement,
  HTMLTableCaptionElement,
  HTMLTableColElement,
  HTMLDivElement,
  HTMLHeadingElement,
  HTMLHRElement,
  HTMLParagraphElement,
  HTMLQuoteElement,
  HTMLModElement,
  HTMLTimeElement,
  HTMLDListElement,
  HTMLDirectoryElement,
  HTMLMenuElement,
  HTMLOListElement,
  HTMLUListElement,
  HTMLDialogElement,
  HTMLMetaElement,
  HTMLStyleElement,
  HTMLBaseElement,
  HTMLHtmlElement,
  HTMLBodyElement,
  HTMLMapElement,
  HTMLLIElement,
  HTMLPreElement,
  HTMLMarqueeElement,
  HTMLFontElement,
  HTMLBRElement,
  HTMLFrameElement,
  HTMLFrameSetElement,
  HTMLDataElement,
  HTMLTitleElement,
} from "./html-classes.js";
import { HTMLSlotElement } from "./shadow.js";
import { HTMLOutputElement } from "./forms/output.js";
import { HTMLIFrameElement, HTMLEmbedElement, HTMLObjectElement } from "./embedded.js";
import { HTMLMediaElement, HTMLAudioElement, HTMLVideoElement } from "./media.js";
import {
  HTMLTableElement,
  HTMLTableSectionElement,
  HTMLTableRowElement,
  HTMLTableCellElement,
} from "./table.js";

defineReflectedString(HTMLDetailsElement.prototype, "name", "name");

// Image uses the same shared policy keyword set in image.ts.
for (const cls of [
  HTMLAnchorElement,
  HTMLAreaElement,
  HTMLIFrameElement,
  HTMLLinkElement,
  HTMLScriptElement,
]) {
  defineReflectedEnum(cls.prototype, "referrerPolicy", "referrerpolicy", REFERRER_POLICY_KEYWORDS);
}
for (const cls of [
  HTMLScriptElement,
  HTMLLinkElement,
  HTMLMediaElement,
  HTMLAudioElement,
  HTMLVideoElement,
]) {
  defineReflectedCrossOrigin(cls.prototype);
}

for (const cls of [
  HTMLTableCaptionElement,
  HTMLTableColElement,
  HTMLDivElement,
  HTMLEmbedElement,
  HTMLHeadingElement,
  HTMLHRElement,
  HTMLIFrameElement,
  HTMLInputElement,
  HTMLLegendElement,
  HTMLObjectElement,
  HTMLParagraphElement,
  HTMLTableElement,
  HTMLTableSectionElement,
  HTMLTableRowElement,
  HTMLTableCellElement,
]) {
  defineReflectedString(cls.prototype, "align", "align");
}

defineReflectedUrl(HTMLQuoteElement.prototype, "cite", "cite");
defineReflectedUrl(HTMLModElement.prototype, "cite", "cite");
defineReflectedString(HTMLModElement.prototype, "dateTime", "datetime");
defineReflectedString(HTMLTimeElement.prototype, "dateTime", "datetime");

for (const cls of [
  HTMLDListElement,
  HTMLDirectoryElement,
  HTMLMenuElement,
  HTMLOListElement,
  HTMLUListElement,
]) {
  defineReflectedBoolean(cls.prototype, "compact", "compact");
}

defineReflectedBoolean(HTMLHRElement.prototype, "noShade", "noshade");

defineReflectedBoolean(HTMLDetailsElement.prototype, "open", "open");
defineReflectedBoolean(HTMLDialogElement.prototype, "open", "open");

// Type gaps in the pinned IDL model reflect through the same content-attribute rules as the
// typed helpers above, without the key check that needs an IDL declaration.
function reflectGap(
  proto: object,
  prop: string,
  attr: string,
  read: (raw: string | null) => unknown,
  write: (value: unknown) => string | null,
): void {
  Object.defineProperty(proto, prop, {
    enumerable: true,
    configurable: true,
    get(this: Element) {
      return read(elementAttributes.get.call(this, attr) ?? null);
    },
    set(this: Element, value: unknown) {
      const next = write(value);
      if (next === null) elementAttributes.remove.call(this, attr);
      else elementAttributes.set.call(this, attr, next);
    },
  });
}

const stringWrite = (value: unknown): string => String(value);

function enumRead(keywords: readonly string[]): (raw: string | null) => string {
  const lookup = new Set(keywords.map(asciiLowercaseFast));
  return (raw) => {
    if (raw === null) return "";
    const lc = asciiLowercaseFast(String(raw));
    return lookup.has(lc) ? lc : "";
  };
}

function unsignedLongRead(def: number): (raw: string | null) => number {
  return (raw) => {
    if (raw === null) return def;
    const n = htmlParseInteger(raw);
    return n == null || n < 0 ? def : n;
  };
}

function unsignedLongWrite(def: number): (value: unknown) => string {
  return (value) => {
    const u = Number(value) >>> 0;
    return String(u > 2147483647 ? def : u);
  };
}

reflectGap(
  HTMLDialogElement.prototype,
  "closedBy",
  "closedby",
  enumRead(["any", "closerequest", "none"]),
  stringWrite,
);
for (const proto of [HTMLEmbedElement.prototype, HTMLInputElement.prototype]) {
  reflectGap(proto, "hspace", "hspace", unsignedLongRead(0), unsignedLongWrite(0));
  reflectGap(proto, "vspace", "vspace", unsignedLongRead(0), unsignedLongWrite(0));
}
reflectGap(HTMLIFrameElement.prototype, "allow", "allow", (raw) => raw ?? "", stringWrite);
reflectGap(
  HTMLImageElement.prototype,
  "controls",
  "controls",
  (raw) => raw !== null,
  (value) => (value ? "" : null),
);

// These interfaces share Element's accessor behavior but declare the member as their own.
installAsOwn(HTMLLinkElement, Element.prototype, ["disabled", "href", "relList", "sheet", "sizes"]);
installAsOwn(HTMLScriptElement, Element.prototype, ["innerText"]);
installAsOwn(HTMLScriptElement, NodeBase.prototype, ["textContent"]);
installAsOwn(HTMLStyleElement, Element.prototype, ["disabled", "sheet"]);
installAsOwn(HTMLAnchorElement, Element.prototype, ["href", "relList"]);
installAsOwn(HTMLAreaElement, Element.prototype, ["href", "relList"]);
installAsOwn(HTMLOutputElement, Element.prototype, ["htmlFor"]);
installAsOwn(HTMLIFrameElement, Element.prototype, ["sandbox"]);

defineReflectedBoolean(HTMLScriptElement.prototype, "defer", "defer");
defineReflectedBoolean(HTMLScriptElement.prototype, "noModule", "nomodule");
defineReflectedString(HTMLScriptElement.prototype, "integrity", "integrity");
defineReflectedString(HTMLScriptElement.prototype, "charset", "charset");
defineReflectedString(HTMLScriptElement.prototype, "event", "event");
defineReflectedString(HTMLScriptElement.prototype, "htmlFor", "for");

Object.defineProperty(HTMLScriptElement, "supports", {
  configurable: true,
  writable: true,
  enumerable: true,
  value: function supports(type: unknown) {
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'supports' on 'HTMLScriptElement': 1 argument required, but only 0 present.",
      );
    }
    const t = String(type);
    return t === "classic" || t === "module" || t === "importmap";
  },
});

// Pre-ES6 loaders build inline scripts with `el.text = code`. Without `text`
// the script inserted with no source and never ran. Unlike textContent, the
// setter takes a plain DOMString, so null sets the text "null".
defineAttribute(HTMLScriptElement.prototype, "text", {
  get() {
    return this.textContent ?? "";
  },
  set(v) {
    this.textContent = String(v);
  },
});

// Consent and lazy-load scripts wrap these through the interface's own descriptor, e.g.
// Object.getOwnPropertyDescriptor(HTMLScriptElement.prototype, "src"). Each interface needs
// distinct accessor functions (WebIDL), so wrap Element's behavior in fresh functions that
// finalizeInterface brands for this interface.
const ownElementAccessor = (cls: { prototype: object }, name: "src" | "type"): void => {
  const accessor = Object.getOwnPropertyDescriptor(Element.prototype, name);
  if (!accessor) return;
  const get = accessor.get;
  const set = accessor.set;
  Object.defineProperty(cls.prototype, name, {
    configurable: true,
    enumerable: true,
    get: get
      ? function (this: unknown) {
          return get.call(this);
        }
      : undefined,
    set: set
      ? function (this: unknown, value: unknown) {
          set.call(this, value);
        }
      : undefined,
  });
};
for (const cls of [
  HTMLEmbedElement,
  HTMLFrameElement,
  HTMLIFrameElement,
  HTMLImageElement,
  HTMLMediaElement,
  HTMLScriptElement,
  HTMLSourceElement,
  HTMLTrackElement,
]) {
  ownElementAccessor(cls, "src");
}
ownElementAccessor(HTMLScriptElement, "type");

// A script from createElement reads async as true until the page sets async or adds the
// attribute; a parser-created one reflects the attribute.
// https://html.spec.whatwg.org/#dom-script-async
defineAttribute(HTMLScriptElement.prototype, "async", {
  get() {
    return scriptForceAsync(this._id) || elementAttributes.has.call(this, "async");
  },
  set(v) {
    clearScriptForceAsync(this._id);
    if (v) elementAttributes.set.call(this, "async", "");
    else elementAttributes.remove.call(this, "async");
  },
});
const scriptInheritedChangeSteps = HTMLScriptElement.prototype[attributeChangeSteps];
HTMLScriptElement.prototype[attributeChangeSteps] = function (
  this: InstanceType<typeof HTMLScriptElement>,
  localName: string,
  value: string | null,
): void {
  scriptInheritedChangeSteps.call(this, localName, value);
  if (localName === "async" && value !== null) clearScriptForceAsync(this._id);
};

defineReflectedEnum(HTMLLinkElement.prototype, "as", "as", [
  "fetch",
  "audio",
  "audioworklet",
  "document",
  "embed",
  "font",
  "frame",
  "iframe",
  "image",
  "json",
  "manifest",
  "object",
  "paintworklet",
  "report",
  "script",
  "serviceworker",
  "sharedworker",
  "style",
  "track",
  "video",
  "webidentity",
  "worker",
  "xslt",
]);
defineReflectedString(HTMLLinkElement.prototype, "integrity", "integrity");
defineReflectedString(HTMLLinkElement.prototype, "type", "type");
defineReflectedString(HTMLLinkElement.prototype, "media", "media");
defineReflectedString(HTMLLinkElement.prototype, "hreflang", "hreflang");
defineReflectedString(HTMLLinkElement.prototype, "charset", "charset");
defineReflectedString(HTMLLinkElement.prototype, "rev", "rev");
defineReflectedString(HTMLLinkElement.prototype, "target", "target");
defineReflectedString(HTMLLinkElement.prototype, "rel", "rel");

defineReflectedString(HTMLMetaElement.prototype, "name", "name");
defineReflectedString(HTMLMetaElement.prototype, "content", "content");
defineReflectedString(HTMLMetaElement.prototype, "httpEquiv", "http-equiv");
defineReflectedString(HTMLMetaElement.prototype, "scheme", "scheme");
defineReflectedString(HTMLMetaElement.prototype, "media", "media");

defineReflectedString(HTMLStyleElement.prototype, "media", "media");
defineReflectedString(HTMLStyleElement.prototype, "type", "type");

defineReflectedString(HTMLBaseElement.prototype, "target", "target");

defineReflectedString(HTMLHtmlElement.prototype, "version", "version");

defineReflectedStringNullEmpty(HTMLBodyElement.prototype, "aLink", "alink");
defineReflectedStringNullEmpty(HTMLBodyElement.prototype, "bgColor", "bgcolor");
defineReflectedString(HTMLBodyElement.prototype, "background", "background");
defineReflectedStringNullEmpty(HTMLBodyElement.prototype, "link", "link");
defineReflectedStringNullEmpty(HTMLBodyElement.prototype, "text", "text");
defineReflectedStringNullEmpty(HTMLBodyElement.prototype, "vLink", "vlink");

for (const cls of [HTMLAnchorElement, HTMLAreaElement]) {
  defineReflectedString(cls.prototype, "target", "target");
  defineReflectedString(cls.prototype, "rel", "rel");
  defineReflectedString(cls.prototype, "ping", "ping");
  defineReflectedString(cls.prototype, "hreflang", "hreflang");
  defineReflectedString(cls.prototype, "type", "type");
  defineReflectedString(cls.prototype, "coords", "coords");
  defineReflectedString(cls.prototype, "shape", "shape");
  defineReflectedString(cls.prototype, "charset", "charset");
  defineReflectedString(cls.prototype, "rev", "rev");
}
defineReflectedString(HTMLAnchorElement.prototype, "name", "name");
defineReflectedString(HTMLAnchorElement.prototype, "download", "download");
defineReflectedString(HTMLAreaElement.prototype, "download", "download");
defineReflectedString(HTMLAreaElement.prototype, "alt", "alt");
defineReflectedBoolean(HTMLAreaElement.prototype, "noHref", "nohref");

for (const cls of [HTMLLinkElement, HTMLScriptElement, HTMLIFrameElement]) {
  defineReflectedEnumWithDefaults(
    cls.prototype,
    "fetchPriority",
    "fetchpriority",
    ["high", "low", "auto"],
    "auto",
    "auto",
  );
}

defineReflectedString(HTMLMapElement.prototype, "name", "name");

defineReflectedString(HTMLHRElement.prototype, "color", "color");
defineReflectedString(HTMLHRElement.prototype, "size", "size");
defineReflectedString(HTMLHRElement.prototype, "width", "width");

defineReflectedLong(HTMLLIElement.prototype, "value", "value", 0);
defineReflectedString(HTMLLIElement.prototype, "type", "type");

defineReflectedBoolean(HTMLOListElement.prototype, "reversed", "reversed");
defineReflectedLong(HTMLOListElement.prototype, "start", "start", 1);
defineReflectedString(HTMLOListElement.prototype, "type", "type");

defineReflectedString(HTMLUListElement.prototype, "type", "type");

defineReflectedLong(HTMLPreElement.prototype, "width", "width", 0);

defineReflectedUnsignedLong(HTMLMarqueeElement.prototype, "scrollDelay", "scrolldelay", 85);
defineReflectedUnsignedLong(HTMLMarqueeElement.prototype, "scrollAmount", "scrollamount", 6);
defineReflectedLong(HTMLMarqueeElement.prototype, "loop", "loop", -1);

defineReflectedStringNullEmpty(HTMLFontElement.prototype, "color", "color");
defineReflectedString(HTMLFontElement.prototype, "face", "face");
defineReflectedString(HTMLFontElement.prototype, "size", "size");

defineReflectedString(HTMLBRElement.prototype, "clear", "clear");

defineReflectedString(HTMLMarqueeElement.prototype, "behavior", "behavior");
defineReflectedString(HTMLMarqueeElement.prototype, "bgColor", "bgcolor");
defineReflectedString(HTMLMarqueeElement.prototype, "direction", "direction");
defineReflectedString(HTMLMarqueeElement.prototype, "height", "height");
defineReflectedUnsignedLong(HTMLMarqueeElement.prototype, "hspace", "hspace", 0);
defineReflectedUnsignedLong(HTMLMarqueeElement.prototype, "vspace", "vspace", 0);
defineReflectedString(HTMLMarqueeElement.prototype, "width", "width");
defineReflectedBoolean(HTMLMarqueeElement.prototype, "trueSpeed", "truespeed");

defineReflectedString(HTMLFrameElement.prototype, "frameBorder", "frameborder");
defineReflectedUrl(HTMLFrameElement.prototype, "longDesc", "longdesc");
defineReflectedStringNullEmpty(HTMLFrameElement.prototype, "marginHeight", "marginheight");
defineReflectedStringNullEmpty(HTMLFrameElement.prototype, "marginWidth", "marginwidth");
defineReflectedString(HTMLFrameElement.prototype, "name", "name");
defineReflectedString(HTMLFrameElement.prototype, "scrolling", "scrolling");
defineReflectedBoolean(HTMLFrameElement.prototype, "noResize", "noresize");
defineReflectedString(HTMLFrameSetElement.prototype, "cols", "cols");
defineReflectedString(HTMLFrameSetElement.prototype, "rows", "rows");

defineReflectedString(HTMLDataElement.prototype, "value", "value");

defineReflectedString(HTMLSlotElement.prototype, "name", "name");

defineAttribute(HTMLTitleElement.prototype, "text", {
  get() {
    return this.textContent || "";
  },
  set(v) {
    this.textContent = String(v);
  },
});

defineReflectedString(HTMLLinkElement.prototype, "imageSrcset", "imagesrcset");
defineReflectedString(HTMLLinkElement.prototype, "imageSizes", "imagesizes");
// `blocking` is [SameObject] and [PutForwards=value]: one cached DOMTokenList per element,
// and an assignment forwards to its value.
// https://html.spec.whatwg.org/#dom-blocking
const BLOCKING_SUPPORTED: ReadonlySet<string> = new Set(["render"]);
const blockingCache = new WeakMap<object, ReturnType<typeof reflectedTokenList>>();
for (const proto of [
  HTMLLinkElement.prototype,
  HTMLStyleElement.prototype,
  HTMLScriptElement.prototype,
]) {
  Object.defineProperty(proto, "blocking", {
    enumerable: true,
    configurable: true,
    get(this: Element) {
      return reflectedTokenList(this, blockingCache, "blocking", BLOCKING_SUPPORTED);
    },
    set(this: Element, value: unknown) {
      this.setAttribute("blocking", String(value));
    },
  });
}

installIdlHandlersOn(HTMLBodyElement.prototype, WINDOW_EVENT_HANDLERS);
installIdlHandlersOn(HTMLFrameSetElement.prototype, WINDOW_EVENT_HANDLERS);

// URL components on anchors and areas resolve href against baseURI.
// Setters update the resolved URL and write it back to the href attribute.
// https://html.spec.whatwg.org/#htmlhyperlinkelementutils
type UrlPart =
  | "protocol"
  | "username"
  | "password"
  | "host"
  | "hostname"
  | "port"
  | "pathname"
  | "search"
  | "hash";
const URL_PARTS: readonly UrlPart[] = [
  "protocol",
  "username",
  "password",
  "host",
  "hostname",
  "port",
  "pathname",
  "search",
  "hash",
];
function installUrlDecomposition(
  proto: InstanceType<typeof HTMLAnchorElement> | InstanceType<typeof HTMLAreaElement>,
): void {
  for (const propName of URL_PARTS) {
    defineAttribute(proto, propName, {
      get() {
        const raw = this.getAttribute("href");
        if (raw == null) return "";
        try {
          return parseUrlForNode(this, raw, this.baseURI || undefined)[propName];
        } catch {
          return propName === "protocol" ? ":" : "";
        }
      },
      set(value) {
        const raw = this.getAttribute("href");
        if (raw == null) return; // spec: no-op when href absent
        try {
          const u = parseUrlForNode(this, raw, this.baseURI || undefined);
          u[propName] = String(value);
          this.setAttribute("href", u.toString());
        } catch {
          // Invalid initial URL — silently no-op. Pages that rely
          // on these setters for canonicalisation expect lenient
          // behaviour here.
        }
      },
    });
  }
  // origin is readonly per spec.
  defineAttribute(proto, "origin", {
    get() {
      const raw = this.getAttribute("href");
      if (raw == null) return "";
      try {
        return parseUrlForNode(this, raw, this.baseURI || undefined).origin;
      } catch {
        return "";
      }
    },
  });
}
installUrlDecomposition(HTMLAnchorElement.prototype);
installUrlDecomposition(HTMLAreaElement.prototype);
