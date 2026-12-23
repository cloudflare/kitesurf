// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("IntersectionObserver reports changes from CSS keyframe animations", async ({ page }) => {
  await page.setViewport({ width: 200, height: 100 });
  await setContent(
    page,
    `<style>
      html, body { margin: 0; }
      @keyframes slideup {
        0%, 35% { transform: translateY(0); }
        36%, 100% { transform: translateY(-2000px); }
      }
      #target {
        width: 50px;
        height: 50px;
      }
    </style>
    <div id="target"></div>`,
  );
  const result = await page.evaluate(
    () =>
      new Promise<{ states: boolean[]; timedOut: boolean }>((resolve) => {
        const target = document.getElementById("target")!;
        const states: boolean[] = [];
        let started = false;
        let done = false;
        const finish = (timedOut: boolean) => {
          if (done) return;
          done = true;
          observer.disconnect();
          resolve({ states, timedOut });
        };
        const observer = new IntersectionObserver((entries) => {
          for (const entry of entries) {
            states.push(entry.isIntersecting);
          }
          if (!started && states.includes(true)) {
            started = true;
            target.style.animation = "0.8s linear forwards slideup";
          } else if (started && states.includes(false)) {
            finish(false);
          }
        });
        observer.observe(target);
        setTimeout(() => finish(true), 2500);
      }),
  );
  expect(result.timedOut, "animation leaving viewport should notify before timeout").toBe(false);
  expect(result.states[0]).toBe(true);
  expect(result.states[result.states.length - 1]).toBe(false);
});

test("IntersectionObserver delivers deferred notifications after delay expires", async ({
  page,
}) => {
  await page.setViewport({ width: 200, height: 100 });
  await setContent(
    page,
    `<style>html,body{margin:0}#target{width:40px;height:40px}</style><div id="target"></div>`,
  );
  const result = await page.evaluate(
    () =>
      new Promise<{
        clampedNegativeDelay: number;
        minVisibilityDelay: number;
        records: Array<{ isIntersecting: boolean; time: number }>;
        timedOut: boolean;
      }>((resolve) => {
        const ObserverCtor = IntersectionObserver as any;
        const clampedNegativeDelay = new ObserverCtor(() => {}, { delay: -50 }).delay;
        const minVisibilityDelay = new ObserverCtor(() => {}, {
          trackVisibility: true,
          delay: 10,
        }).delay;
        const target = document.getElementById("target")!;
        const records: Array<{ isIntersecting: boolean; time: number }> = [];
        let done = false;
        const finish = (timedOut: boolean) => {
          if (done) return;
          done = true;
          observer.disconnect();
          resolve({ clampedNegativeDelay, minVisibilityDelay, records, timedOut });
        };
        const observer = new ObserverCtor(
          (entries: IntersectionObserverEntry[]) => {
            for (const entry of entries) {
              records.push({ isIntersecting: entry.isIntersecting, time: entry.time });
            }
            if (records.length === 1) {
              target.style.marginTop = "400px";
            } else if (records.length >= 2) {
              finish(false);
            }
          },
          { delay: 120 },
        );
        observer.observe(target);
        setTimeout(() => finish(true), 1200);
      }),
  );
  expect(result.clampedNegativeDelay).toBe(0);
  expect(result.minVisibilityDelay).toBe(100);
  expect(result.timedOut, "deferred notification should fire after delay expires").toBe(false);
  expect(result.records.length).toBe(2);
  expect(result.records[0]!.isIntersecting).toBe(true);
  expect(result.records[1]!.isIntersecting).toBe(false);
  expect(result.records[1]!.time - result.records[0]!.time).toBeGreaterThanOrEqual(120);
});

test("IntersectionObserver isolates foreign-document roots and targets", async ({ page }) => {
  await page.setViewport({ width: 200, height: 100 });
  await setContent(
    page,
    `<style>html,body{margin:0}.box{width:40px;height:40px}</style>
    <div class="box"></div>
    <div class="box"></div>
    <div id="page-target" class="box"></div>`,
  );
  const result = await page.evaluate(async () => {
    const pageTarget = document.getElementById("page-target")!;
    const parsedDoc = new DOMParser().parseFromString(
      `<div id="parsed-target" style="width:40px;height:40px"></div>`,
      "text/html",
    );
    const parsedTarget = parsedDoc.getElementById("parsed-target")!;
    const detachedDoc = document.implementation.createHTMLDocument("");
    const observeOnce = (root: Element | Document | null, target: Element) =>
      new Promise<{
        isIntersecting: boolean;
        ratio: number;
        targetWidth: number;
        rootWidth: number;
      }>((resolve) => {
        const observer = new IntersectionObserver(
          (entries) => {
            const entry = entries[0]!;
            observer.disconnect();
            resolve({
              isIntersecting: entry.isIntersecting,
              ratio: entry.intersectionRatio,
              targetWidth: entry.boundingClientRect.width,
              rootWidth: entry.rootBounds ? entry.rootBounds.width : -1,
            });
          },
          { root },
        );
        observer.observe(target);
      });
    return {
      parsedTargetWithPageDocument: await observeOnce(document, parsedTarget),
      pageTargetWithParsedDocument: await observeOnce(parsedDoc, pageTarget),
      pageTargetWithParsedElement: await observeOnce(parsedTarget, pageTarget),
      pageTargetWithDetachedDocument: await observeOnce(detachedDoc, pageTarget),
    };
  });
  const zeroEntry = { isIntersecting: false, ratio: 0, targetWidth: 0, rootWidth: 0 };
  expect(result.parsedTargetWithPageDocument).toEqual(zeroEntry);
  expect(result.pageTargetWithParsedDocument).toEqual(zeroEntry);
  expect(result.pageTargetWithParsedElement).toEqual(zeroEntry);
  expect(result.pageTargetWithDetachedDocument).toEqual(zeroEntry);
});

test("IntersectionObserver validates WebIDL options, thresholds, margins, and unobserve", async ({
  page,
}) => {
  await page.setViewport({ width: 200, height: 100 });
  await setContent(page, `<div id="target"></div>`);
  const result = await page.evaluate(() => {
    const ObserverCtor = IntersectionObserver as any;
    const EntryCtor = IntersectionObserverEntry as any;
    const target = document.getElementById("target")!;
    const errorName = (fn: () => void): string | null => {
      try {
        fn();
        return null;
      } catch (error: any) {
        return error?.name ?? String(error);
      }
    };
    const setObserver = new ObserverCtor(() => {}, {
      threshold: new Set([0.75, 0.25, 0.75]),
    });
    const typedObserver = new ObserverCtor(() => {}, {
      threshold: new Float32Array([0, 0.5, 1]),
    });
    const nullOptionsObserver = new ObserverCtor(() => {}, null);
    const entryWithoutVisible = new EntryCtor({
      time: 12,
      rootBounds: null,
      boundingClientRect: {},
      intersectionRect: {},
      isIntersecting: true,
      intersectionRatio: 0.5,
      target,
    });
    return {
      primitiveStringOptions: errorName(() => new ObserverCtor(() => {}, "bad")),
      primitiveNumberOptions: errorName(() => new ObserverCtor(() => {}, 42)),
      primitiveBoolOptions: errorName(() => new ObserverCtor(() => {}, true)),
      nullOptionsThresholds: [...nullOptionsObserver.thresholds],
      nullRootMargin: errorName(() => new ObserverCtor(() => {}, { rootMargin: null })),
      nullScrollMargin: errorName(() => new ObserverCtor(() => {}, { scrollMargin: null })),
      setThresholds: [...setObserver.thresholds],
      typedThresholds: [...typedObserver.thresholds],
      infinityThreshold: errorName(() => new ObserverCtor(() => {}, { threshold: Infinity })),
      negInfinityThreshold: errorName(() => new ObserverCtor(() => {}, { threshold: [-Infinity] })),
      nanThreshold: errorName(() => new ObserverCtor(() => {}, { threshold: NaN })),
      outOfRangeThreshold: errorName(() => new ObserverCtor(() => {}, { threshold: 1.1 })),
      unobserveString: errorName(() => setObserver.unobserve("foo")),
      unobserveNull: errorName(() => setObserver.unobserve(null)),
      unobserveDocument: errorName(() => setObserver.unobserve(document)),
      entryInstance: entryWithoutVisible instanceof IntersectionObserverEntry,
      entryTime: entryWithoutVisible.time,
      entryIsIntersecting: entryWithoutVisible.isIntersecting,
      entryIsVisible: entryWithoutVisible.isVisible,
      entryRatio: entryWithoutVisible.intersectionRatio,
      entryTargetMatches: entryWithoutVisible.target === target,
    };
  });
  expect(result).toEqual({
    primitiveStringOptions: "TypeError",
    primitiveNumberOptions: "TypeError",
    primitiveBoolOptions: "TypeError",
    nullOptionsThresholds: [0],
    nullRootMargin: "SyntaxError",
    nullScrollMargin: "SyntaxError",
    setThresholds: [0.25, 0.75],
    typedThresholds: [0, 0.5, 1],
    infinityThreshold: "TypeError",
    negInfinityThreshold: "TypeError",
    nanThreshold: "TypeError",
    outOfRangeThreshold: "RangeError",
    unobserveString: "TypeError",
    unobserveNull: "TypeError",
    unobserveDocument: "TypeError",
    entryInstance: true,
    entryTime: 12,
    entryIsIntersecting: true,
    entryIsVisible: false,
    entryRatio: 0.5,
    entryTargetMatches: true,
  });
});
