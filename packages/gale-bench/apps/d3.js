// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A chart, a tree map and a force layout in SVG with D3.

import * as d3 from "d3";

import { checksum, randomFrom, words } from "./shared.js";

function chart(root, random) {
  const start = Date.UTC(2024, 0, 1);
  const points = d3.range(600).map((i) => ({
    date: new Date(start + i * 864e5),
    value: 50 + 30 * Math.sin(i / 20) + random() * 10,
  }));
  const x = d3.scaleUtc(
    d3.extent(points, (p) => p.date),
    [40, 900],
  );
  const y = d3.scaleLinear([0, d3.max(points, (p) => p.value)], [400, 20]).nice();
  const svg = root.append("svg").attr("viewBox", [0, 0, 940, 420]);
  svg.append("g").attr("transform", "translate(0,400)").call(d3.axisBottom(x).ticks(12));
  svg.append("g").attr("transform", "translate(40,0)").call(d3.axisLeft(y));
  const line = d3
    .line(
      (p) => x(p.date),
      (p) => y(p.value),
    )
    .curve(d3.curveMonotoneX);
  svg.append("path").attr("fill", "none").attr("stroke", "steelblue").attr("d", line(points));
  svg
    .selectAll("circle")
    .data(points.filter((_, i) => i % 3 === 0))
    .join("circle")
    .attr("cx", (p) => x(p.date))
    .attr("cy", (p) => y(p.value))
    .attr("r", 2)
    .append("title")
    .text((p) => d3.utcFormat("%d %b %Y")(p.date) + ": " + d3.format(".1f")(p.value));
}

function treemap(root, random) {
  const children = d3.range(24).map((g) => ({
    name: `group ${g}`,
    children: d3.range(12).map(() => ({ name: words(random, 2), size: 1 + random() * 99 })),
  }));
  const tree = d3.hierarchy({ name: "all", children }).sum((d) => d.size);
  d3.treemap().size([900, 500]).padding(1)(tree.sort((a, b) => b.value - a.value));
  const color = d3.scaleOrdinal(d3.schemeTableau10);
  const leaf = root
    .append("svg")
    .selectAll("g")
    .data(tree.leaves())
    .join("g")
    .attr("transform", (d) => `translate(${d.x0.toFixed(2)},${d.y0.toFixed(2)})`);
  leaf
    .append("rect")
    .attr("width", (d) => (d.x1 - d.x0).toFixed(2))
    .attr("height", (d) => (d.y1 - d.y0).toFixed(2))
    .attr("fill", (d) => color(d.parent.data.name));
  leaf.append("text").text((d) => d.data.name);
}

function forces(random) {
  const nodes = d3.range(160).map((index) => ({ index, x: random() * 500, y: random() * 500 }));
  const links = d3.range(220).map(() => ({
    source: Math.floor(random() * 160),
    target: Math.floor(random() * 160),
  }));
  const simulation = d3
    .forceSimulation(nodes)
    .force("charge", d3.forceManyBody().strength(-20))
    .force("link", d3.forceLink(links).distance(30))
    .force("center", d3.forceCenter(250, 250))
    .stop();
  simulation.tick(60);
  return nodes.map((node) => `${node.x.toFixed(3)},${node.y.toFixed(3)}`).join(" ");
}

globalThis.__bench = {
  run(seed) {
    const random = randomFrom(seed);
    const root = d3.select(document.body).append("div");
    chart(root, random);
    treemap(root, random);
    const layout = forces(random);
    // Engines may round the last digit of a sine differently.
    const html = root.node().innerHTML.replace(/\d+\.\d{5,}/g, (n) => Number(n).toFixed(3));
    root.remove();
    return checksum(html + layout);
  },
};
