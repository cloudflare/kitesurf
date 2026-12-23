// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import {
  CDATA_SECTION_NODE,
  COMMENT_NODE,
  ELEMENT_NODE,
  PROCESSING_INSTRUCTION_NODE,
  TEXT_NODE,
} from "../src/constants.js";
import { planNormalizeRuns, type InvariantNode } from "../src/node-base.js";

class TestNode implements InvariantNode {
  readonly nodeType: number;
  parentNode: InvariantNode | null = null;
  readonly childNodes: TestNode[] = [];
  data?: string;

  constructor(nodeType: number, data?: string) {
    this.nodeType = nodeType;
    this.data = data;
  }

  append(child: TestNode): TestNode {
    child.parentNode = this;
    this.childNodes.push(child);
    return child;
  }
}

function element(): TestNode {
  return new TestNode(ELEMENT_NODE);
}

function text(data: string): TestNode {
  return new TestNode(TEXT_NODE, data);
}

function cdata(data: string): TestNode {
  return new TestNode(CDATA_SECTION_NODE, data);
}

function comment(): TestNode {
  return new TestNode(COMMENT_NODE);
}

describe("planNormalizeRuns", () => {
  it("removes empty Text nodes around non-empty ones", () => {
    const parent = element();
    const leading = parent.append(text(""));
    const kept = parent.append(text("a"));
    const trailing = parent.append(text(""));

    const plan = planNormalizeRuns(parent);
    expect(plan.emptyTextNodes).toEqual([leading, trailing]);
    expect(plan.runs).toEqual([]);
    expect(plan.elementChildren).toEqual([]);
    expect(kept.data).toBe("a");
  });

  it("merges a contiguous run with exact offset deltas", () => {
    const parent = element();
    const span = parent.append(element());
    const first = parent.append(text("A"));
    const second = parent.append(text("BB"));
    const third = parent.append(text("CCC"));
    const tail = parent.append(element());

    const plan = planNormalizeRuns(parent);
    expect(plan.runs).toHaveLength(1);
    expect(plan.runs[0].primary).toBe(first);
    expect(plan.runs[0].mergedSuffix).toBe("BBCCC");
    expect(plan.runs[0].absorbed.map((entry) => entry.node)).toEqual([second, third]);
    expect(plan.runs[0].absorbed.map((entry) => entry.offsetDelta)).toEqual([1, 3]);
    expect(plan.elementChildren).toEqual([span, tail]);
  });

  it("merges Text siblings separated by an empty Text node", () => {
    const parent = element();
    const first = parent.append(text("a"));
    parent.append(text(""));
    const third = parent.append(text("b"));

    const plan = planNormalizeRuns(parent);
    expect(plan.emptyTextNodes).toHaveLength(1);
    expect(plan.runs).toHaveLength(1);
    expect(plan.runs[0].primary).toBe(first);
    expect(plan.runs[0].absorbed).toEqual([{ node: third, offsetDelta: 1 }]);
  });

  it("splits runs around non-Text siblings", () => {
    const parent = element();
    parent.append(text("a"));
    parent.append(element());
    parent.append(text("b"));
    parent.append(comment());
    parent.append(text("c"));
    parent.append(new TestNode(PROCESSING_INSTRUCTION_NODE));
    parent.append(text("d"));
    parent.append(cdata("x"));
    parent.append(text("e"));

    const plan = planNormalizeRuns(parent);
    expect(plan.runs).toEqual([]);
    expect(plan.emptyTextNodes).toEqual([]);
    expect(plan.elementChildren).toHaveLength(1);
  });

  it("never merges or removes CDATASection nodes", () => {
    const parent = element();
    const emptyCdata = parent.append(cdata(""));
    const nonEmptyCdata = parent.append(cdata("x"));

    const plan = planNormalizeRuns(parent);
    expect(plan.emptyTextNodes).toEqual([]);
    expect(plan.runs).toEqual([]);
    expect(emptyCdata.data).toBe("");
    expect(nonEmptyCdata.data).toBe("x");
  });
});
