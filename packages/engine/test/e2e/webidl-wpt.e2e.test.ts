// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("Window WebIDL bindings match spec shape", async ({ page }) => {
  await setContent(page, "<!doctype html><p>webidl</p>");

  const result = await page.evaluate(`(() => {
    const elUnscopables = Element.prototype[Symbol.unscopables];
    const docUnscopables = Document.prototype[Symbol.unscopables];

    const nfDesc = Object.getOwnPropertyDescriptor(window, "NodeFilter");
    const nfName = Object.getOwnPropertyDescriptor(NodeFilter, "name");
    const nfLen = Object.getOwnPropertyDescriptor(NodeFilter, "length");
    const nfConst = Object.getOwnPropertyDescriptor(NodeFilter, "FILTER_ACCEPT");
    const throwsTypeError = (fn) => {
      try {
        fn();
        return false;
      } catch (err) {
        return err instanceof TypeError;
      }
    };

    class CustomImage extends Image {}
    class CustomAudio extends Audio {}
    class CustomOption extends Option {}
    const customImg = new CustomImage(12, 34);
    const customAudio = new CustomAudio();
    const customOpt = new CustomOption("label", "val");

    const winProps = Object.getPrototypeOf(Window.prototype);
    const winPropsTag = Object.getOwnPropertyDescriptor(winProps, Symbol.toStringTag);

    const quotaErr = new QuotaExceededError("over", { quota: 10, requested: 20 });
    const domExGetterNames = ["name", "message", "code"].map(
      (k) => Object.getOwnPropertyDescriptor(DOMException.prototype, k)?.get?.name,
    );

    const blobBefore = typeof window.Blob;
    delete window.Blob;
    const blobAfterDelete = window.Blob;
    const blobDescAfterDelete = Object.getOwnPropertyDescriptor(window, "Blob");

    delete window.File;
    const fileAfterDelete = window.File;

    delete window.ImageData;
    const imageDataDesc1 = Object.getOwnPropertyDescriptor(window, "ImageData");
    delete window.ImageData;
    const imageDataDesc2 = Object.getOwnPropertyDescriptor(window, "ImageData");

    const loneSurrogate = window["abc\\udc88"];

    return {
      elUnscopablesNullProto: Object.getPrototypeOf(elUnscopables) === null,
      docUnscopablesNullProto: Object.getPrototypeOf(docUnscopables) === null,
      nodeFilter: {
        type: typeof NodeFilter,
        protoIsFunctionProto: Object.getPrototypeOf(NodeFilter) === Function.prototype,
        hasOwnPrototype: Object.prototype.hasOwnProperty.call(NodeFilter, "prototype"),
        winDesc: nfDesc
          ? { w: nfDesc.writable, e: nfDesc.enumerable, c: nfDesc.configurable }
          : null,
        nameDesc: nfName
          ? { v: nfName.value, w: nfName.writable, e: nfName.enumerable, c: nfName.configurable }
          : null,
        lenDesc: nfLen
          ? { v: nfLen.value, w: nfLen.writable, e: nfLen.enumerable, c: nfLen.configurable }
          : null,
        constDesc: nfConst
          ? { v: nfConst.value, w: nfConst.writable, e: nfConst.enumerable, c: nfConst.configurable }
          : null,
        callThrows: throwsTypeError(() => NodeFilter()),
        newThrows: throwsTypeError(() => new NodeFilter()),
        primInstanceof: 5 instanceof NodeFilter,
        objInstanceofThrows: throwsTypeError(() => ({}) instanceof NodeFilter),
        fnInstanceofThrows: throwsTypeError(() => (() => {}) instanceof NodeFilter),
      },
      factories: {
        imageOwnKeys: Reflect.ownKeys(Image).slice(0, 3),
        imgProto: Object.getPrototypeOf(customImg) === CustomImage.prototype,
        imgSub: customImg instanceof CustomImage,
        imgHtml: customImg instanceof HTMLImageElement,
        audioProto: Object.getPrototypeOf(customAudio) === CustomAudio.prototype,
        audioSub: customAudio instanceof CustomAudio,
        audioHtml: customAudio instanceof HTMLAudioElement,
        optProto: Object.getPrototypeOf(customOpt) === CustomOption.prototype,
        optSub: customOpt instanceof CustomOption,
        optHtml: customOpt instanceof HTMLOptionElement,
      },
      windowProperties: {
        hasOwnTag: Object.prototype.hasOwnProperty.call(winProps, Symbol.toStringTag),
        tagDesc: winPropsTag
          ? {
              v: winPropsTag.value,
              w: winPropsTag.writable,
              e: winPropsTag.enumerable,
              c: winPropsTag.configurable,
            }
          : null,
        winPropsString: Object.prototype.toString.call(winProps),
        winString: Object.prototype.toString.call(window),
      },
      quota: {
        ctorProto: Object.getPrototypeOf(QuotaExceededError) === DOMException,
        protoProto: Object.getPrototypeOf(QuotaExceededError.prototype) === DOMException.prototype,
        isDomEx: quotaErr instanceof DOMException,
        name: quotaErr.name,
        code: quotaErr.code,
        quota: quotaErr.quota,
        requested: quotaErr.requested,
        domExGetterNames,
      },
      deletes: {
        blobBefore,
        blobAfterDelete: blobAfterDelete === undefined,
        blobDescAfterDelete: blobDescAfterDelete === undefined,
        fileAfterDelete: fileAfterDelete === undefined,
        imageDataDesc1: imageDataDesc1 === undefined,
        imageDataDesc2: imageDataDesc2 === undefined,
        loneSurrogate: loneSurrogate === undefined,
      },
    };
  })()`);

  expect(result).toEqual({
    elUnscopablesNullProto: true,
    docUnscopablesNullProto: true,
    nodeFilter: {
      type: "function",
      protoIsFunctionProto: true,
      hasOwnPrototype: false,
      winDesc: { w: true, e: false, c: true },
      nameDesc: { v: "NodeFilter", w: false, e: false, c: true },
      lenDesc: { v: 0, w: false, e: false, c: true },
      constDesc: { v: 1, w: false, e: true, c: false },
      callThrows: true,
      newThrows: true,
      primInstanceof: false,
      objInstanceofThrows: true,
      fnInstanceofThrows: true,
    },
    factories: {
      imageOwnKeys: ["length", "name", "prototype"],
      imgProto: true,
      imgSub: true,
      imgHtml: true,
      audioProto: true,
      audioSub: true,
      audioHtml: true,
      optProto: true,
      optSub: true,
      optHtml: true,
    },
    windowProperties: {
      hasOwnTag: true,
      tagDesc: { v: "WindowProperties", w: false, e: false, c: true },
      winPropsString: "[object WindowProperties]",
      winString: "[object Window]",
    },
    quota: {
      ctorProto: true,
      protoProto: true,
      isDomEx: true,
      name: "QuotaExceededError",
      code: 22,
      quota: 10,
      requested: 20,
      domExGetterNames: ["get name", "get message", "get code"],
    },
    deletes: {
      blobBefore: "function",
      blobAfterDelete: true,
      blobDescAfterDelete: true,
      fileAfterDelete: true,
      imageDataDesc1: true,
      imageDataDesc2: true,
      loneSurrogate: true,
    },
  });
}, 120_000);

test("Dedicated worker WebIDL bindings match spec shape", async ({ page }) => {
  await setContent(page, "<!doctype html><p>worker-webidl</p>");

  const reply = await page.evaluate(`(async () => {
    const source = \`
      const selfDesc = Object.getOwnPropertyDescriptor(self, "DOMException");
      const protoDesc = Object.getOwnPropertyDescriptor(DOMException, "prototype");
      const ctorDesc = Object.getOwnPropertyDescriptor(DOMException.prototype, "constructor");
      const constDesc = Object.getOwnPropertyDescriptor(DOMException, "INDEX_SIZE_ERR");
      const protoConstDesc = Object.getOwnPropertyDescriptor(DOMException.prototype, "INDEX_SIZE_ERR");
      const e = new DOMException("msg", "InvalidCharacterError");
      const def = new DOMException();
      let noNewThrows = false;
      try { DOMException(); } catch (err) { noNewThrows = err instanceof TypeError; }
      let brandThrows = false;
      try {
        Object.getOwnPropertyDescriptor(DOMException.prototype, "message").get.call({});
      } catch (err) {
        brandThrows = err instanceof TypeError;
      }

      const q = new QuotaExceededError("full", { quota: 4, requested: 8 });

      const ch = new MessageChannel();
      const re = new RegExp();
      let iterLookups = 0;
      Object.defineProperty(re, Symbol.iterator, {
        get() {
          iterLookups += 1;
          return function* () {
            yield ch.port1;
          };
        },
      });
      const ev = new MessageEvent("type", { ports: re });
      let badPortsThrows = false;
      try {
        new MessageEvent("type", { ports: 42 });
      } catch (err) {
        badPortsThrows = err instanceof TypeError;
      }

      postMessage({
        selfDesc: selfDesc ? { w: selfDesc.writable, e: selfDesc.enumerable, c: selfDesc.configurable } : null,
        protoDesc: protoDesc ? { w: protoDesc.writable, e: protoDesc.enumerable, c: protoDesc.configurable } : null,
        ctorMatches: ctorDesc && ctorDesc.value === DOMException,
        constDesc: constDesc ? { v: constDesc.value, w: constDesc.writable, e: constDesc.enumerable, c: constDesc.configurable } : null,
        protoConstDesc: protoConstDesc ? { v: protoConstDesc.value, w: protoConstDesc.writable, e: protoConstDesc.enumerable, c: protoConstDesc.configurable } : null,
        classProto: Object.getPrototypeOf(DOMException) === Function.prototype,
        instanceProto: Object.getPrototypeOf(DOMException.prototype) === Error.prototype,
        noNewThrows,
        brandThrows,
        isError: Error.isError(e),
        ownName: Object.prototype.hasOwnProperty.call(e, "name"),
        ownMessage: Object.prototype.hasOwnProperty.call(e, "message"),
        code: e.code,
        defName: def.name,
        defMessage: def.message,
        toStringTag: Object.prototype.toString.call(e),
        getterNames: ["name", "message", "code"].map(
          (k) => Object.getOwnPropertyDescriptor(DOMException.prototype, k).get.name
        ),
        quotaCtorProto: Object.getPrototypeOf(QuotaExceededError) === DOMException,
        quotaProtoProto: Object.getPrototypeOf(QuotaExceededError.prototype) === DOMException.prototype,
        quotaIsDomEx: q instanceof DOMException,
        quotaName: q.name,
        quotaCode: q.code,
        quotaVal: q.quota,
        quotaReq: q.requested,
        portsLen: ev.ports.length,
        portsMatch: ev.ports[0] === ch.port1,
        portsFrozen: Object.isFrozen(ev.ports),
        iterLookups,
        badPortsThrows,
      });
    \`;
    const url = URL.createObjectURL(new Blob([source], { type: "text/javascript" }));
    const worker = new Worker(url);
    const data = await new Promise((resolve, reject) => {
      worker.onmessage = (event) => resolve(event.data);
      worker.onerror = (err) => reject(new Error(err.message || "worker error"));
    });
    worker.terminate();
    return data;
  })()`);

  expect(reply).toEqual({
    selfDesc: { w: true, e: false, c: true },
    protoDesc: { w: false, e: false, c: false },
    ctorMatches: true,
    constDesc: { v: 1, w: false, e: true, c: false },
    protoConstDesc: { v: 1, w: false, e: true, c: false },
    classProto: true,
    instanceProto: true,
    noNewThrows: true,
    brandThrows: true,
    isError: true,
    ownName: false,
    ownMessage: false,
    code: 5,
    defName: "Error",
    defMessage: "",
    toStringTag: "[object DOMException]",
    getterNames: ["get name", "get message", "get code"],
    quotaCtorProto: true,
    quotaProtoProto: true,
    quotaIsDomEx: true,
    quotaName: "QuotaExceededError",
    quotaCode: 22,
    quotaVal: 4,
    quotaReq: 8,
    portsLen: 1,
    portsMatch: true,
    portsFrozen: true,
    iterLookups: 1,
    badPortsThrows: true,
  });
}, 120_000);
