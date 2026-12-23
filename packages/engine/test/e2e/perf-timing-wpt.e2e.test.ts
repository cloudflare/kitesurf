// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const FIXTURE_HOST = "http://127.0.0.1:8787/__fixtures/worker-host.html";

test("Window Performance interfaces match WebIDL descriptors and brand checks", async ({
  page,
}) => {
  await setContent(
    page,
    [
      "<p>perf idl</p>",
      "<script>",
      "window.__supportedFrozen = Object.isFrozen(PerformanceObserver.supportedEntryTypes);",
      "window.__toStringTags = JSON.stringify([",
      "  Performance.prototype,",
      "  PerformanceEntry.prototype,",
      "  PerformanceMark.prototype,",
      "  PerformanceMeasure.prototype,",
      "  PerformanceNavigationTiming.prototype,",
      "  PerformanceResourceTiming.prototype,",
      "  PerformanceObserver.prototype,",
      "  PerformanceObserverEntryList.prototype,",
      "].map((proto) => {",
      "  const desc = Object.getOwnPropertyDescriptor(proto, Symbol.toStringTag);",
      "  return {",
      "    hasValue: typeof (desc && desc.value) === 'string',",
      "    writable: Boolean(desc && desc.writable),",
      "    enumerable: Boolean(desc && desc.enumerable),",
      "    configurable: Boolean(desc && desc.configurable),",
      "  };",
      "}));",
      "</script>",
    ].join("\n"),
  );
  const result = await page.evaluate(() => {
    const throwsTypeError = (fn: () => void): boolean => {
      try {
        fn();
        return false;
      } catch (error) {
        return error instanceof TypeError;
      }
    };

    const perfDesc = Object.getOwnPropertyDescriptor(self, "performance");
    const perfOnProto = "performance" in Window.prototype;
    const interfaceEnumerables = [
      "Performance",
      "PerformanceEntry",
      "PerformanceMark",
      "PerformanceMeasure",
      "PerformanceNavigationTiming",
      "PerformanceResourceTiming",
      "PerformanceObserver",
      "PerformanceObserverEntryList",
    ].map((name) => Object.getOwnPropertyDescriptor(self, name)?.enumerable);

    const mark = performance.mark("idl-mark", { detail: { ok: true } });
    const measure = performance.measure("idl-measure", "idl-mark");
    const entryProtoAttrs = [
      "id",
      "name",
      "entryType",
      "startTime",
      "duration",
      "navigationId",
    ].map((attr) => {
      const desc = Object.getOwnPropertyDescriptor(PerformanceEntry.prototype, attr);
      return {
        attr,
        enumerable: desc?.enumerable === true,
        getterName: desc?.get?.name,
        getterLen: desc?.get?.length,
        hasSetter: desc?.set !== undefined,
        throwsOnProto: throwsTypeError(() => Reflect.get(PerformanceEntry.prototype, attr)),
        throwsOnForeign: throwsTypeError(() => desc?.get?.call({})),
        ownOnInstance: Object.prototype.hasOwnProperty.call(mark, attr),
      };
    });

    const markDetailDesc = Object.getOwnPropertyDescriptor(PerformanceMark.prototype, "detail");
    const measureDetailDesc = Object.getOwnPropertyDescriptor(
      PerformanceMeasure.prototype,
      "detail",
    );
    const supportedDesc = Object.getOwnPropertyDescriptor(
      PerformanceObserver,
      "supportedEntryTypes",
    );
    const toJson = mark.toJSON();

    const perfToJsonDesc = Object.getOwnPropertyDescriptor(PerformanceEntry.prototype, "toJSON");
    const observeDesc = Object.getOwnPropertyDescriptor(PerformanceObserver.prototype, "observe");
    const getByTypeDesc = Object.getOwnPropertyDescriptor(
      Performance.prototype,
      "getEntriesByType",
    );
    const getByNameDesc = Object.getOwnPropertyDescriptor(
      Performance.prototype,
      "getEntriesByName",
    );
    const listByNameDesc = Object.getOwnPropertyDescriptor(
      PerformanceObserverEntryList.prototype,
      "getEntriesByName",
    );

    return {
      perfAccessor: {
        enumerable: perfDesc?.enumerable === true,
        configurable: perfDesc?.configurable === true,
        getName: perfDesc?.get?.name,
        getLen: perfDesc?.get?.length,
        setName: perfDesc?.set?.name,
        setLen: perfDesc?.set?.length,
        implicitGet: perfDesc?.get?.call(undefined) === performance,
        foreignGetThrows: throwsTypeError(() => perfDesc?.get?.call({})),
        foreignSetThrows: throwsTypeError(() => perfDesc?.set?.call({}, 1)),
        perfOnProto,
      },
      interfaceEnumerables,
      entryCtorThrows: throwsTypeError(() => new PerformanceEntry()),
      entryCtorLen: PerformanceEntry.length,
      measureCtorThrows: throwsTypeError(() => Reflect.construct(PerformanceMeasure, [])),
      measureCtorLen: PerformanceMeasure.length,
      entryListCtorThrows: throwsTypeError(() =>
        Reflect.construct(PerformanceObserverEntryList, []),
      ),
      entryListCtorLen: PerformanceObserverEntryList.length,
      entryProtoAttrs,
      markDetail: {
        enumerable: markDetailDesc?.enumerable === true,
        name: markDetailDesc?.get?.name,
        throwsOnProto: throwsTypeError(() => Reflect.get(PerformanceMark.prototype, "detail")),
      },
      measureDetail: {
        enumerable: measureDetailDesc?.enumerable === true,
        name: measureDetailDesc?.get?.name,
        value: measure.detail,
        throwsOnProto: throwsTypeError(() => Reflect.get(PerformanceMeasure.prototype, "detail")),
      },
      supportedEntryTypes: {
        enumerable: supportedDesc?.enumerable === true,
        name: supportedDesc?.get?.name,
        sameObject:
          PerformanceObserver.supportedEntryTypes === PerformanceObserver.supportedEntryTypes,
        frozen: Reflect.get(window, "__supportedFrozen") === true,
      },
      entryToJsonKeys: {
        enumerable: perfToJsonDesc?.enumerable === true,
        throwsOnForeign: throwsTypeError(() => PerformanceEntry.prototype.toJSON.call({})),
        hasId: typeof toJson.id === "number" && toJson.id >= 0,
        hasNavId: typeof toJson.navigationId === "number" && toJson.navigationId >= 0,
        name: toJson.name,
        entryType: toJson.entryType,
      },
      operations: {
        observeLen: observeDesc?.value?.length,
        observeEnum: observeDesc?.enumerable === true,
        observeForeignThrows: throwsTypeError(() =>
          PerformanceObserver.prototype.observe.call({}, { type: "mark" }),
        ),
        getByTypeLen: getByTypeDesc?.value?.length,
        getByTypeEnum: getByTypeDesc?.enumerable === true,
        getByTypeZeroArgs: throwsTypeError(() =>
          Reflect.apply(performance.getEntriesByType, performance, []),
        ),
        getByNameLen: getByNameDesc?.value?.length,
        getByNameEnum: getByNameDesc?.enumerable === true,
        getByNameZeroArgs: throwsTypeError(() =>
          Reflect.apply(performance.getEntriesByName, performance, []),
        ),
        listByNameLen: listByNameDesc?.value?.length,
        listByNameEnum: listByNameDesc?.enumerable === true,
      },
      toStringTagsJson: String(Reflect.get(window, "__toStringTags")),
    };
  });

  expect(result.perfAccessor).toEqual({
    enumerable: true,
    configurable: true,
    getName: "get performance",
    getLen: 0,
    setName: "set performance",
    setLen: 1,
    implicitGet: true,
    foreignGetThrows: true,
    foreignSetThrows: true,
    perfOnProto: false,
  });
  expect(result.interfaceEnumerables).toEqual(Array(8).fill(false));
  expect(result.entryCtorThrows).toBe(true);
  expect(result.entryCtorLen).toBe(0);
  expect(result.measureCtorThrows).toBe(true);
  expect(result.measureCtorLen).toBe(0);
  expect(result.entryListCtorThrows).toBe(true);
  expect(result.entryListCtorLen).toBe(0);
  for (const attr of result.entryProtoAttrs) {
    expect(attr).toEqual({
      attr: attr.attr,
      enumerable: true,
      getterName: `get ${attr.attr}`,
      getterLen: 0,
      hasSetter: false,
      throwsOnProto: true,
      throwsOnForeign: true,
      ownOnInstance: false,
    });
  }
  expect(result.markDetail).toEqual({
    enumerable: true,
    name: "get detail",
    throwsOnProto: true,
  });
  expect(result.measureDetail).toEqual({
    enumerable: true,
    name: "get detail",
    value: null,
    throwsOnProto: true,
  });
  expect(result.supportedEntryTypes).toEqual({
    enumerable: true,
    name: "get supportedEntryTypes",
    sameObject: true,
    frozen: true,
  });
  expect(result.entryToJsonKeys).toEqual({
    enumerable: true,
    throwsOnForeign: true,
    hasId: true,
    hasNavId: true,
    name: "idl-mark",
    entryType: "mark",
  });
  expect(result.operations).toEqual({
    observeLen: 0,
    observeEnum: true,
    observeForeignThrows: true,
    getByTypeLen: 1,
    getByTypeEnum: true,
    getByTypeZeroArgs: true,
    getByNameLen: 1,
    getByNameEnum: true,
    getByNameZeroArgs: true,
    listByNameLen: 1,
    listByNameEnum: true,
  });
  const toStringTags = JSON.parse(result.toStringTagsJson) as Array<{
    hasValue: boolean;
    writable: boolean;
    enumerable: boolean;
    configurable: boolean;
  }>;
  expect(toStringTags).toHaveLength(8);
  for (const tag of toStringTags) {
    expect(tag).toEqual({
      hasValue: true,
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }
});

test("Dedicated worker exposes Performance Timeline, User Timing, and WebIDL shape", async ({
  page,
}) => {
  await setContent(page, "<p>worker perf</p>");
  const reply = await page.evaluate(async () => {
    const helperUrl = URL.createObjectURL(
      new Blob(["self.importedHelperRan = true;"], { type: "text/javascript" }),
    );
    const workerSource = `
      importScripts(${JSON.stringify(helperUrl)});
      const throwsTypeError = (fn) => {
        try { fn(); return false; } catch (e) { return e instanceof TypeError; }
      };
      const protoDesc = Object.getOwnPropertyDescriptor(WorkerGlobalScope.prototype, "performance");
      let eventFired = false;
      self.performance.addEventListener("ping", () => { eventFired = true; }, { once: true });
      self.performance.dispatchEvent(new Event("ping"));

      const now1 = performance.now();
      const now2 = performance.now();
      // Worker scopes have no PerformanceTiming interface, so navigationStart is a valid mark name.
      const navMark = performance.mark("navigationStart", { detail: { worker: true } });
      const manualMark = new PerformanceMark("manual", { startTime: 1.5, detail: [1, 2] });
      const measure = performance.measure("span", "navigationStart");
      const jsonKeys = Object.keys(performance.toJSON());

      const observed = new Promise((resolve) => {
        const obs = new PerformanceObserver(function (list, secondArg, options) {
          resolve({
            thisIsObs: this === obs,
            secondIsObs: secondArg === obs,
            names: list.getEntries().map((e) => e.name),
            dropped: options.droppedEntriesCount,
          });
          obs.disconnect();
        });
        obs.observe({ type: "mark", buffered: true });
      });

      observed.then((obsResult) => {
        const resourceNames = performance.getEntriesByType("resource").map((e) => e.name);
        performance.clearMarks("navigationStart");
        performance.clearMeasures("span");
        postMessage({
          isDedicatedScope: self instanceof DedicatedWorkerGlobalScope,
          isWorkerScope: self instanceof WorkerGlobalScope,
          perfInherited:
            !Object.prototype.hasOwnProperty.call(self, "performance") && "performance" in self,
          protoGetterThrows: throwsTypeError(() => WorkerGlobalScope.prototype.performance),
          protoGetterName: protoDesc && protoDesc.get && protoDesc.get.name,
          protoSetterName: protoDesc && protoDesc.set && protoDesc.set.name,
          isEventTarget: performance instanceof Performance && performance instanceof EventTarget,
          eventFired,
          nowPositive: now1 > 0 && now2 >= now1,
          timeOriginPositive: performance.timeOrigin > 0,
          supportedTypes: Array.from(PerformanceObserver.supportedEntryTypes),
          noNavTimingCtor: typeof PerformanceNavigationTiming === "undefined",
          noLegacyTiming: !("timing" in performance) && !("navigation" in performance),
          jsonKeys,
          navMarkDetail: navMark.detail,
          manualMarkStart: manualMark.startTime,
          measureType: measure.entryType,
          importedInResources: resourceNames.includes(${JSON.stringify(helperUrl)}),
          marksAfterClear: performance.getEntriesByType("mark").length,
          measuresAfterClear: performance.getEntriesByType("measure").length,
          obsResult,
        });
      });
    `;
    const workerUrl = URL.createObjectURL(new Blob([workerSource], { type: "text/javascript" }));
    const worker = new Worker(workerUrl);
    try {
      return await new Promise((resolve, reject) => {
        worker.addEventListener("message", (e) => resolve(e.data), { once: true });
        worker.addEventListener("error", (e) => reject(new Error(e.message)), { once: true });
      });
    } finally {
      worker.terminate();
    }
  });

  expect(reply).toEqual({
    isDedicatedScope: true,
    isWorkerScope: true,
    perfInherited: true,
    protoGetterThrows: true,
    protoGetterName: "get performance",
    protoSetterName: "set performance",
    isEventTarget: true,
    eventFired: true,
    nowPositive: true,
    timeOriginPositive: true,
    supportedTypes: ["mark", "measure", "resource"],
    noNavTimingCtor: true,
    noLegacyTiming: true,
    jsonKeys: ["timeOrigin"],
    navMarkDetail: { worker: true },
    manualMarkStart: 1.5,
    measureType: "measure",
    importedInResources: true,
    marksAfterClear: 0,
    measuresAfterClear: 0,
    obsResult: {
      thisIsObs: true,
      secondIsObs: true,
      names: ["navigationStart"],
      dropped: 0,
    },
  });
});

test("Window fetch() emits resource timing and tracks droppedEntriesCount", async ({ page }) => {
  await page.goto(FIXTURE_HOST, { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(async () => {
    const resourceBase = "/__fixtures/response-shapes/page.html";
    // Seed one buffered resource entry before dropping the buffer limit to 0.
    const initialRes = await fetch(`${resourceBase}?id=0`);
    await initialRes.text();
    const seededEntries = performance
      .getEntriesByType("resource")
      .filter((e) => e.name.includes("?id=0"));

    // 1. Buffer size 0 causes subsequent fetch resource entries to be counted as dropped.
    await new Promise<void>((resolve) => {
      performance.setResourceTimingBufferSize(0);
      const obs = new PerformanceObserver(() => {
        obs.disconnect();
        resolve();
      });
      obs.observe({ type: "resource" });
      void fetch(`${resourceBase}?id=1`);
    });

    const markOnlyDropped = await new Promise<number | undefined>((resolve) => {
      const callback = (
        _list: PerformanceObserverEntryList,
        _o: PerformanceObserver,
        options?: { droppedEntriesCount?: number },
      ) => {
        obs.disconnect();
        resolve(options?.droppedEntriesCount);
      };
      const obs = new PerformanceObserver(callback);
      obs.observe({ type: "mark" });
      performance.mark("m1");
    });

    // 2. Multi-type observer sums dropped counts across its observed entry types.
    const multiTypeDropped = await new Promise<number | undefined>((resolve) => {
      const callback = (
        _list: PerformanceObserverEntryList,
        _o: PerformanceObserver,
        options?: { droppedEntriesCount?: number },
      ) => {
        obs.disconnect();
        resolve(options?.droppedEntriesCount);
      };
      const obs = new PerformanceObserver(callback);
      obs.observe({ entryTypes: ["mark", "resource"] });
      performance.mark("m2");
    });

    // 3. Buffered observer surfaces prior drops alongside buffered resource entries.
    const bufferedDropped = await new Promise<number | undefined>((resolve) => {
      const callback = (
        _list: PerformanceObserverEntryList,
        _o: PerformanceObserver,
        options?: { droppedEntriesCount?: number },
      ) => {
        obs.disconnect();
        resolve(options?.droppedEntriesCount);
      };
      const obs = new PerformanceObserver(callback);
      obs.observe({ type: "resource", buffered: true });
    });

    // 4. droppedEntriesCount is present on the first callback and omitted on the second.
    const repeatDrops = await new Promise<Array<number | string>>((resolve) => {
      const counts: Array<number | string> = [];
      const callback = (
        _list: PerformanceObserverEntryList,
        _o: PerformanceObserver,
        options?: { droppedEntriesCount?: number },
      ) => {
        counts.push(
          options?.droppedEntriesCount === undefined ? "unset" : options.droppedEntriesCount,
        );
        if (counts.length === 1) {
          void fetch(`${resourceBase}?id=3`);
        } else {
          obs.disconnect();
          resolve(counts);
        }
      };
      const obs = new PerformanceObserver(callback);
      obs.observe({ type: "resource" });
      void fetch(`${resourceBase}?id=2`);
    });

    // 5. A new observe() call re-enables droppedEntriesCount for the next delivery.
    const rearmedDrops = await new Promise<Array<number | undefined>>((resolve) => {
      const counts: Array<number | undefined> = [];
      const callback = (
        _list: PerformanceObserverEntryList,
        observer: PerformanceObserver,
        options?: { droppedEntriesCount?: number },
      ) => {
        counts.push(options?.droppedEntriesCount);
        if (counts.length === 1) {
          observer.observe({ type: "mark" });
          performance.mark("m3");
        } else {
          observer.disconnect();
          resolve(counts);
        }
      };
      const obs = new PerformanceObserver(callback);
      obs.observe({ type: "resource" });
      void fetch(`${resourceBase}?id=4`);
    });

    const firstSeed = seededEntries[0];
    return {
      seededCount: seededEntries.length,
      seededInitiator: firstSeed ? Reflect.get(firstSeed, "initiatorType") : null,
      seededStatus: firstSeed ? Reflect.get(firstSeed, "responseStatus") : null,
      markOnlyDropped,
      multiTypeDropped,
      bufferedDropped,
      repeatDrops,
      rearmedDrops,
    };
  });

  expect(result).toEqual({
    seededCount: 1,
    seededInitiator: "fetch",
    seededStatus: 200,
    markOnlyDropped: 0,
    multiTypeDropped: 1,
    bufferedDropped: 1,
    repeatDrops: [2, "unset"],
    rearmedDrops: [4, 4],
  });
});

test("Dedicated worker fetch() and importScripts() track droppedEntriesCount", async ({ page }) => {
  await page.goto(FIXTURE_HOST, { waitUntil: "domcontentloaded" });
  const reply = await page.evaluate(async () => {
    const helperUrl = URL.createObjectURL(
      new Blob(["self.workerSeedLoaded = true;"], { type: "text/javascript" }),
    );
    const workerSource = `
      importScripts(${JSON.stringify(helperUrl)});
      const resourceBase = "/__fixtures/response-shapes/page.html";
      (async () => {
        await new Promise((resolve) => {
          performance.setResourceTimingBufferSize(0);
          const obs = new PerformanceObserver(() => {
            obs.disconnect();
            resolve();
          });
          obs.observe({ type: "resource" });
          fetch(resourceBase + "?w=1");
        });
        const bufferedDropped = await new Promise((resolve) => {
          const obs = new PerformanceObserver((_list, _o, options) => {
            obs.disconnect();
            resolve(options && options.droppedEntriesCount);
          });
          obs.observe({ type: "resource", buffered: true });
        });
        const rearmed = await new Promise((resolve) => {
          const seen = [];
          const obs = new PerformanceObserver((_list, observer, options) => {
            seen.push(options ? options.droppedEntriesCount : null);
            if (seen.length === 1) {
              observer.observe({ type: "mark" });
              performance.mark("worker-mark");
            } else {
              observer.disconnect();
              resolve(seen);
            }
          });
          obs.observe({ type: "resource" });
          fetch(resourceBase + "?w=2");
        });
        postMessage({ bufferedDropped, rearmed });
      })();
    `;
    const workerUrl = URL.createObjectURL(new Blob([workerSource], { type: "text/javascript" }));
    const worker = new Worker(workerUrl);
    try {
      return await new Promise((resolve, reject) => {
        worker.addEventListener("message", (e) => resolve(e.data), { once: true });
        worker.addEventListener("error", (e) => reject(new Error(e.message)), { once: true });
      });
    } finally {
      worker.terminate();
    }
  });

  expect(reply).toEqual({
    bufferedDropped: 1,
    rearmed: [2, 2],
  });
});
