// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import {
  GL,
  IDENTITY3,
  OBJ,
  attribLocation,
  check,
  checkerTexels,
  cmdBuf,
  cubeFaceTexels,
  cubeGeometry,
  execChecked,
  floatBytes,
  glBuffer,
  glCreateObj,
  glDocument,
  glProgram,
  multiplyMat4,
  normalMapTexels,
  normalMat3,
  perspective,
  planeGridGeometry,
  rotationX,
  rotationY,
  sphereGeometry,
  torusGeometry,
  translation,
  uniformLocation,
} from "./webgl-helpers.mjs";

function scaling(sx, sy, sz) {
  return new Float32Array([sx, 0, 0, 0, 0, sy, 0, 0, 0, 0, sz, 0, 0, 0, 0, 1]);
}

function pixel(doc, node, x, y) {
  return doc.webglReadPixels(node, x, y, 1, 1, GL.RGBA, GL.UNSIGNED_BYTE);
}

function samePixel(a, b) {
  return a[0] === b[0] && a[1] === b[1] && a[2] === b[2] && a[3] === b[3];
}

function sumRgb(p) {
  return p[0] + p[1] + p[2];
}

function project(mvp, x, y, z, width, height) {
  const cx = mvp[0] * x + mvp[4] * y + mvp[8] * z + mvp[12];
  const cy = mvp[1] * x + mvp[5] * y + mvp[9] * z + mvp[13];
  const cw = mvp[3] * x + mvp[7] * y + mvp[11] * z + mvp[15];
  const nx = cx / cw;
  const ny = cy / cw;
  return [
    Math.max(0, Math.min(width - 1, Math.round((nx * 0.5 + 0.5) * width))),
    Math.max(0, Math.min(height - 1, Math.round((ny * 0.5 + 0.5) * height))),
  ];
}

function glState(name, doc, node, cmds, verify) {
  const state = {
    doc,
    node,
    cmds,
    rc: -1,
    verify() {
      check(state.rc === 0, `${name} webglExec failed (${state.rc})`);
      verify(doc, node);
    },
  };
  return state;
}

function waveMeshBytes(cols, rows, phase) {
  const verts = new Float32Array((cols + 1) * (rows + 1) * 5);
  let v = 0;
  for (let iy = 0; iy <= rows; iy++) {
    const y = (iy / rows) * 2 - 1;
    for (let ix = 0; ix <= cols; ix++) {
      const x = (ix / cols) * 2 - 1;
      const z = 0.28 * Math.sin(x * 3 + phase) * Math.cos(y * 3 + phase);
      verts[v++] = x;
      verts[v++] = y;
      verts[v++] = z;
      verts[v++] = ix / cols;
      verts[v++] = iy / rows;
    }
  }
  return floatBytes(verts);
}

function matcapTexels(size) {
  const texels = new Uint8Array(size * size * 4);
  const lx = -0.42;
  const ly = 0.5;
  const lz = 0.756;
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      const u = ((x + 0.5) / size) * 2 - 1;
      const v = ((y + 0.5) / size) * 2 - 1;
      const r2 = u * u + v * v;
      let r = 15;
      let g = 18;
      let b = 28;
      if (r2 < 1) {
        const z = Math.sqrt(1 - r2);
        const diff = Math.max(0, u * lx + v * ly + z * lz);
        const rim = Math.pow(1 - z, 2);
        r = 70 + 185 * diff;
        g = 80 + 170 * diff;
        b = 110 + 140 * diff - 30 * rim;
      }
      const o = (y * size + x) * 4;
      texels[o] = Math.max(0, Math.min(255, Math.round(r)));
      texels[o + 1] = Math.max(0, Math.min(255, Math.round(g)));
      texels[o + 2] = Math.max(0, Math.min(255, Math.round(b)));
      texels[o + 3] = 255;
    }
  }
  return texels;
}

const FLAT2_VS = `attribute vec2 aPos;
void main() { gl_Position = vec4(aPos, 0.0, 1.0); }`;
const FLAT2_FS = `precision mediump float;
void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }`;

function alphaBlendState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, ALPHA_VS, ALPHA_FS);
  const quad = planeGridGeometry(1, 1);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const texture = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aUv = attribLocation(doc, node, program, "aUv");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uNormalMat = uniformLocation(doc, node, program, "uNormalMat");
  const uTex = uniformLocation(doc, node, program, "uTex");
  const uColor = uniformLocation(doc, node, program, "uColor");
  const uLightDir = uniformLocation(doc, node, program, "uLightDir");
  const texels = checkerTexels(64, 64, 8, [235, 235, 235, 255], [160, 200, 235, 255]);
  const proj = perspective(Math.PI / 4, 800 / 600, 0.1, 100);
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(false)
      .clearColor(0.05, 0.05, 0.1, 1)
      .clearDepth(1)
      .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, quad.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, quad.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 20, 0)
      .enableVertexAttribArray(aUv)
      .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 20, 12)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, texture)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, 64, 64, texels)
      .uniform1iv(uTex, [0])
      .uniform3fv(uLightDir, [0, 0, 1])
      .finish(),
  );
  const commands = cmdBuf()
    .enable(GL.BLEND)
    .blendFunc(GL.SRC_ALPHA, GL.ONE_MINUS_SRC_ALPHA)
    .blendEquation(GL.FUNC_ADD);
  for (let i = 0; i < 6; i++) {
    const angle = (i - 2.5) * 0.2;
    const model = multiplyMat4(
      translation(0, 0, -3 - i * 0.02),
      multiplyMat4(rotationY(angle), multiplyMat4(rotationX(angle * 0.5), scaling(0.75, 0.6, 1))),
    );
    const mvp = multiplyMat4(proj, model);
    commands
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix3fv(uNormalMat, false, normalMat3(model))
      .uniform4fv(uColor, [0.95, 0.35, 0.15, 0.5])
      .drawElements(GL.TRIANGLES, quad.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  return glState("alpha-blend", doc, node, commands.finish(), (d, n) => {
    const center = pixel(d, n, 400, 300);
    const edge = pixel(d, n, 5, 5);
    check(center.length === 4 && edge.length === 4, "alpha-blend readPixels");
    check(center[3] > 100 && edge[3] === 255, "alpha-blend alpha");
    check(!samePixel(center, edge), "alpha-blend did not draw");
    check(center[0] > 160 && center[0] > edge[0] + 120, `alpha-blend center ${center.join(",")}`);
  });
}

function aquariumState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const fishProgram = glProgram(doc, node, AQUARIUM_FISH_VS, AQUARIUM_FISH_FS);
  const waterProgram = glProgram(doc, node, AQUARIUM_WATER_VS, AQUARIUM_WATER_FS);
  const fishBlock = doc.webglGetUniformBlockIndex(node, fishProgram, "Block");
  check(fishBlock !== 0xffffffff, "aquarium block");
  const fish = sphereGeometry(8, 12, { uv: true });
  const water = planeGridGeometry(1, 1);
  const fishVbo = glBuffer(doc, node);
  const fishIbo = glBuffer(doc, node);
  const waterVbo = glBuffer(doc, node);
  const waterIbo = glBuffer(doc, node);
  const ubo = glBuffer(doc, node);
  const fishVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const waterVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const fishTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const waterTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const fPos = attribLocation(doc, node, fishProgram, "aPos");
  const fNormal = attribLocation(doc, node, fishProgram, "aNormal");
  const fUv = attribLocation(doc, node, fishProgram, "aUv");
  const fTex = uniformLocation(doc, node, fishProgram, "uTex");
  const wPos = attribLocation(doc, node, waterProgram, "aPos");
  const wUv = attribLocation(doc, node, waterProgram, "aUv");
  const wTex = uniformLocation(doc, node, waterProgram, "uWaterTex");
  const wTint = uniformLocation(doc, node, waterProgram, "uTint");
  const fishTexels = checkerTexels(64, 64, 8, [235, 235, 235, 255], [190, 220, 255, 255]);
  const waterTexels = checkerTexels(64, 64, 16, [120, 180, 230, 255], [40, 90, 160, 255]);
  const proj = perspective(Math.PI / 4, 800 / 600, 0.1, 100);
  const blocks = new Float32Array(48 * 64);
  const fishCount = 47;
  for (let i = 0; i < fishCount; i++) {
    const angle = i * 0.7;
    const radius = i === 0 ? 0 : 0.6 + (i % 4) * 0.18;
    const x = i === 0 ? 0 : Math.cos(angle) * radius;
    const y = i === 0 ? 0 : Math.sin(angle) * radius * 0.6;
    const z = i === 0 ? -3 : -3.3 - (i % 4) * 0.15;
    const model = multiplyMat4(
      translation(x, y, z),
      multiplyMat4(
        rotationY(angle * 0.5),
        scaling(i === 0 ? 0.36 : 0.22, i === 0 ? 0.24 : 0.15, i === 0 ? 0.18 : 0.12),
      ),
    );
    const mvp = multiplyMat4(proj, model);
    const base = i * 64;
    blocks.set(mvp, base);
    blocks[base + 16] = i === 0 ? 1.0 : 0.75 + 0.25 * ((i % 3) / 2);
    blocks[base + 17] = i === 0 ? 0.45 : 0.3 + 0.5 * ((i % 5) / 4);
    blocks[base + 18] = i === 0 ? 0.15 : 0.2;
    blocks[base + 19] = 1;
    blocks[base + 20] = i * 0.7;
    blocks[base + 21] = 0.06;
  }
  const setup = cmdBuf()
    .viewport(0, 0, 800, 600)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .disable(GL.BLEND)
    .clearColor(0.02, 0.05, 0.12, 1)
    .clearDepth(1)
    .bindBuffer(GL.UNIFORM_BUFFER, ubo)
    .bufferData(GL.UNIFORM_BUFFER, floatBytes(blocks))
    .uniformBlockBinding(fishProgram, fishBlock, 0)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, fishTex)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
    .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, 64, 64, fishTexels)
    .activeTexture(GL.TEXTURE1)
    .bindTexture(GL.TEXTURE_2D, waterTex)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
    .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
    .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, 64, 64, waterTexels)
    .bindVertexArray(fishVao)
    .bindBuffer(GL.ARRAY_BUFFER, fishVbo)
    .bufferData(GL.ARRAY_BUFFER, fish.vertexBytes)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, fishIbo)
    .bufferData(GL.ELEMENT_ARRAY_BUFFER, fish.indexBytes)
    .bindBuffer(GL.ARRAY_BUFFER, fishVbo)
    .enableVertexAttribArray(fPos)
    .vertexAttribPointer(fPos, 3, GL.FLOAT, false, 32, 0)
    .enableVertexAttribArray(fNormal)
    .vertexAttribPointer(fNormal, 3, GL.FLOAT, false, 32, 12)
    .enableVertexAttribArray(fUv)
    .vertexAttribPointer(fUv, 2, GL.FLOAT, false, 32, 24)
    .bindVertexArray(waterVao)
    .bindBuffer(GL.ARRAY_BUFFER, waterVbo)
    .bufferData(GL.ARRAY_BUFFER, water.vertexBytes)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, waterIbo)
    .bufferData(GL.ELEMENT_ARRAY_BUFFER, water.indexBytes)
    .bindBuffer(GL.ARRAY_BUFFER, waterVbo)
    .enableVertexAttribArray(wPos)
    .vertexAttribPointer(wPos, 3, GL.FLOAT, false, 20, 0)
    .enableVertexAttribArray(wUv)
    .vertexAttribPointer(wUv, 2, GL.FLOAT, false, 20, 12)
    .useProgram(fishProgram)
    .uniform1iv(fTex, [0])
    .useProgram(waterProgram)
    .uniform1iv(wTex, [1])
    .uniform4fv(wTint, [0.25, 0.45, 0.85, 0.35]);
  execChecked(doc, node, setup.finish());
  // Reset the previous frame's water pass state so the depth clear works.
  const commands = cmdBuf()
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .disable(GL.BLEND)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .bindVertexArray(fishVao)
    .useProgram(fishProgram);
  for (let i = 0; i < fishCount; i++) {
    commands
      .bindBufferRange(GL.UNIFORM_BUFFER, 0, ubo, i * 256, 256)
      .drawElements(GL.TRIANGLES, fish.indexCount, GL.UNSIGNED_SHORT, 0);
  }
  commands
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .enable(GL.BLEND)
    .blendFunc(GL.SRC_ALPHA, GL.ONE_MINUS_SRC_ALPHA)
    .bindVertexArray(waterVao)
    .useProgram(waterProgram)
    .drawElements(GL.TRIANGLES, water.indexCount, GL.UNSIGNED_SHORT, 0);
  return glState("aquarium-multidraw", doc, node, commands.finish(), (d, n) => {
    const center = pixel(d, n, 400, 300);
    const corner = pixel(d, n, 5, 5);
    check(center.length === 4 && corner.length === 4, "aquarium readPixels");
    check(center[3] > 100 && corner[3] > 100, "aquarium alpha");
    check(!samePixel(center, corner), "aquarium did not draw");
    check(center[0] > corner[0] + 40 && center[0] > 70, `aquarium center ${center.join(",")}`);
  });
}

function bumpPbrState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const program = glProgram(doc, node, BUMP_VS, BUMP_FS);
  const torus = torusGeometry(24, 24, 0.75, 0.35);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const albedoTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const normalTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const aTangent = attribLocation(doc, node, program, "aTangent");
  const aUv = attribLocation(doc, node, program, "aUv");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uModel = uniformLocation(doc, node, program, "uModel");
  const uNormalMat = uniformLocation(doc, node, program, "uNormalMat");
  const uAlbedo = uniformLocation(doc, node, program, "uAlbedo");
  const uNormalMap = uniformLocation(doc, node, program, "uNormalMap");
  const uLightPos = uniformLocation(doc, node, program, "uLightPos");
  const uEye = uniformLocation(doc, node, program, "uEye");
  const albedoTexels = checkerTexels(64, 64, 8, [220, 90, 50, 255], [240, 180, 70, 255]);
  const normalTexels = normalMapTexels(64);
  const proj = perspective(Math.PI / 4, 800 / 600, 0.1, 100);
  const model = multiplyMat4(
    translation(0.45, 0.3, -3.4),
    multiplyMat4(rotationY(0.4), rotationX(0.3)),
  );
  const mvp = multiplyMat4(proj, model);
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .enable(GL.CULL_FACE)
      .cullFace(GL.BACK)
      .frontFace(GL.CCW)
      .clearColor(0.03, 0.04, 0.08, 1)
      .clearDepth(1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, torus.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, torus.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 44, 0)
      .enableVertexAttribArray(aNormal)
      .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 44, 12)
      .enableVertexAttribArray(aTangent)
      .vertexAttribPointer(aTangent, 3, GL.FLOAT, false, 44, 24)
      .enableVertexAttribArray(aUv)
      .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 44, 36)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix4fv(uModel, false, model)
      .uniformMatrix3fv(uNormalMat, false, normalMat3(model))
      .uniform3fv(uLightPos, [1.5, 2.5, 2.5])
      .uniform3fv(uEye, [0, 0, 3])
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, albedoTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, 64, 64, albedoTexels)
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, normalTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, 64, 64, normalTexels)
      .uniform1iv(uAlbedo, [0])
      .uniform1iv(uNormalMap, [1])
      .finish(),
  );
  const cmds = cmdBuf()
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .drawElements(GL.TRIANGLES, torus.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return glState("bump-pbr", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "bump-pbr readPixels");
    check(center[3] === 255 && bg[3] === 255, "bump-pbr alpha");
    check(!samePixel(center, bg), "bump-pbr did not draw");
    check(sumRgb(center) > 60, `bump-pbr center ${center.join(",")}`);
    const points = [
      [350, 300],
      [380, 280],
      [400, 300],
      [420, 320],
      [450, 300],
      [400, 350],
      [400, 250],
    ];
    const lums = [];
    for (const [x, y] of points) {
      const p = pixel(d, n, x, y);
      if (!samePixel(p, bg)) lums.push(sumRgb(p));
    }
    check(lums.length >= 2, "bump-pbr too few lit samples");
    check(Math.max(...lums) - Math.min(...lums) > 20, `bump-pbr highlight flat ${lums.join(",")}`);
  });
}

function clipFrustumState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, CLIP_FRUSTUM_VS, CLIP_FRUSTUM_FS);
  const sphere = sphereGeometry(28, 28, { uv: true });
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const aUv = attribLocation(doc, node, program, "aUv");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uNormalMat = uniformLocation(doc, node, program, "uNormalMat");
  const uLightPos = uniformLocation(doc, node, program, "uLightPos");
  const uBaseColor = uniformLocation(doc, node, program, "uBaseColor");
  const model = multiplyMat4(translation(0.8, 0.4, -2.2), scaling(2.2, 2.2, 2.2));
  const mvp = multiplyMat4(perspective(Math.PI / 4, 800 / 600, 0.1, 100), model);
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .clearColor(0.04, 0.05, 0.09, 1)
      .clearDepth(1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 32, 0)
      .enableVertexAttribArray(aNormal)
      .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 32, 12)
      .enableVertexAttribArray(aUv)
      .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 32, 24)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix3fv(uNormalMat, false, normalMat3(model))
      .uniform3fv(uLightPos, [1.5, 2.5, 2.5])
      .uniform3fv(uBaseColor, [0.3, 0.65, 0.9])
      .finish(),
  );
  const cmds = cmdBuf()
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return glState("clip-frustum", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "clip-frustum readPixels");
    check(center[3] === 255 && bg[3] === 255, "clip-frustum alpha");
    check(!samePixel(center, bg), "clip-frustum did not draw");
    check(sumRgb(center) > 60, `clip-frustum center ${center.join(",")}`);
  });
}

const ALPHA_VS = `precision highp float;
attribute vec3 aPos;
attribute vec2 aUv;
uniform mat4 uMvp;
uniform mat3 uNormalMat;
varying vec2 vUv;
varying vec3 vNormal;
void main() {
  vUv = aUv * 2.0;
  vNormal = uNormalMat * vec3(0.0, 0.0, 1.0);
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const ALPHA_FS = `precision mediump float;
varying vec2 vUv;
varying vec3 vNormal;
uniform sampler2D uTex;
uniform vec4 uColor;
uniform vec3 uLightDir;
void main() {
  vec3 tex = texture2D(uTex, vUv).rgb;
  float diff = max(dot(normalize(vNormal), normalize(uLightDir)), 0.0);
  vec3 col = tex * uColor.rgb * (0.35 + 0.65 * diff);
  gl_FragColor = vec4(col, uColor.a);
}`;

const AQUARIUM_FISH_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec2 aUv;
uniform Block { mat4 uMvp; vec4 uColor; vec4 uParams; };
out vec3 vNormal;
out vec2 vUv;
void main() {
  vec3 p = aPos;
  p.x += sin(uParams.x + aPos.y * 4.0) * uParams.y;
  vNormal = aNormal;
  vUv = aUv;
  gl_Position = uMvp * vec4(p, 1.0);
}`;
const AQUARIUM_FISH_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec2 vUv;
uniform sampler2D uTex;
uniform Block { mat4 uMvp; vec4 uColor; vec4 uParams; };
out vec4 fragColor;
void main() {
  vec3 n = normalize(vNormal);
  float diff = max(dot(n, normalize(vec3(0.3, 0.7, 0.6))), 0.0);
  vec3 tex = texture(uTex, vUv).rgb;
  fragColor = vec4(tex * uColor.rgb * (0.35 + 0.65 * diff), 1.0);
}`;
const AQUARIUM_WATER_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec2 aUv;
out vec2 vUv;
void main() {
  vUv = aUv;
  gl_Position = vec4(aPos.xy, 0.0, 1.0);
}`;
const AQUARIUM_WATER_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uWaterTex;
uniform vec4 uTint;
out vec4 fragColor;
void main() {
  vec4 t = texture(uWaterTex, vUv * vec2(4.0, 3.0));
  fragColor = vec4(t.rgb * uTint.rgb, uTint.a);
}`;

const BUMP_VS = `precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
attribute vec3 aTangent;
attribute vec2 aUv;
uniform mat4 uMvp;
uniform mat4 uModel;
uniform mat3 uNormalMat;
varying vec3 vNormal;
varying vec3 vTangent;
varying vec3 vWorld;
varying vec2 vUv;
void main() {
  vNormal = normalize(uNormalMat * aNormal);
  vTangent = normalize(uNormalMat * aTangent);
  vWorld = (uModel * vec4(aPos, 1.0)).xyz;
  vUv = aUv * 2.0;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const BUMP_FS = `precision highp float;
varying vec3 vNormal;
varying vec3 vTangent;
varying vec3 vWorld;
varying vec2 vUv;
uniform sampler2D uAlbedo;
uniform sampler2D uNormalMap;
uniform vec3 uLightPos;
uniform vec3 uEye;
void main() {
  vec3 N = normalize(vNormal);
  vec3 T = normalize(vTangent - N * dot(N, vTangent));
  vec3 B = cross(N, T);
  vec3 nt = texture2D(uNormalMap, vUv).xyz * 2.0 - 1.0;
  vec3 Np = normalize(T * nt.x + B * nt.y + N * nt.z);
  vec3 albedo = texture2D(uAlbedo, vUv).rgb;
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(Np, L), 0.0);
  float spec = pow(max(dot(Np, H), 0.0), 64.0);
  vec3 col = albedo * (0.15 + 0.85 * diff) + vec3(1.0, 0.95, 0.85) * spec * 0.9;
  gl_FragColor = vec4(col, 1.0);
}`;

const CLIP_FRUSTUM_VS = `precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
attribute vec2 aUv;
uniform mat4 uMvp;
uniform mat3 uNormalMat;
varying vec3 vWorld;
varying vec3 vNormal;
varying vec2 vUv;
void main() {
  vWorld = aPos;
  vNormal = uNormalMat * aNormal;
  vUv = aUv;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const CLIP_FRUSTUM_FS = `precision mediump float;
varying vec3 vWorld;
varying vec3 vNormal;
varying vec2 vUv;
uniform vec3 uLightPos;
uniform vec3 uBaseColor;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  float diff = max(dot(N, L), 0.0);
  float stripe = 0.75 + 0.25 * sin(vUv.x * 20.0) * cos(vUv.y * 20.0);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff) * stripe;
  gl_FragColor = vec4(col + vec3(0.05 * abs(vWorld.x), 0.0, 0.0), 1.0);
}`;

const CUBE_SKY_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
out vec3 vDir;
void main() {
  vDir = aPos;
  gl_Position = uViewProj * vec4(aPos * 20.0, 1.0);
}`;
const CUBE_SKY_FS = `#version 300 es
precision highp float;
in vec3 vDir;
uniform samplerCube uEnv;
out vec4 fragColor;
void main() {
  fragColor = texture(uEnv, normalize(vDir));
}`;
const CUBE_SPHERE_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
uniform mat4 uModel;
out vec3 vWorld;
out vec3 vNormal;
void main() {
  vWorld = (uModel * vec4(aPos, 1.0)).xyz;
  vNormal = aNormal;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const CUBE_SPHERE_FS = `#version 300 es
precision highp float;
in vec3 vWorld;
in vec3 vNormal;
uniform samplerCube uEnv;
uniform vec3 uEye;
out vec4 fragColor;
void main() {
  vec3 I = normalize(vWorld - uEye);
  vec3 N = normalize(vNormal);
  vec3 R = reflect(I, N);
  fragColor = vec4(texture(uEnv, R).rgb, 1.0);
}`;

function cubemapReflectState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const skyProgram = glProgram(doc, node, CUBE_SKY_VS, CUBE_SKY_FS);
  const sphereProgram = glProgram(doc, node, CUBE_SPHERE_VS, CUBE_SPHERE_FS);
  const cube = cubeGeometry();
  const sphere = sphereGeometry(24, 24);
  const cubeVbo = glBuffer(doc, node);
  const cubeIbo = glBuffer(doc, node);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const envTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const skyPos = attribLocation(doc, node, skyProgram, "aPos");
  const skyMvp = uniformLocation(doc, node, skyProgram, "uViewProj");
  const skyEnv = uniformLocation(doc, node, skyProgram, "uEnv");
  const spPos = attribLocation(doc, node, sphereProgram, "aPos");
  const spNormal = attribLocation(doc, node, sphereProgram, "aNormal");
  const spMvp = uniformLocation(doc, node, sphereProgram, "uMvp");
  const spModel = uniformLocation(doc, node, sphereProgram, "uModel");
  const spEnv = uniformLocation(doc, node, sphereProgram, "uEnv");
  const spEye = uniformLocation(doc, node, sphereProgram, "uEye");
  const proj = perspective(Math.PI / 4, 800 / 600, 0.1, 100);
  const model = translation(0, 0, -3);
  const sphereMvp = multiplyMat4(proj, model);
  const faceColors = [
    [40, 200, 70, 255],
    [230, 210, 50, 255],
    [50, 210, 220, 255],
    [210, 60, 220, 255],
    [230, 50, 40, 255],
    [40, 70, 220, 255],
  ];
  const faces = [
    GL.TEXTURE_CUBE_MAP_POSITIVE_X,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_X,
    GL.TEXTURE_CUBE_MAP_POSITIVE_Y,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_Y,
    GL.TEXTURE_CUBE_MAP_POSITIVE_Z,
    GL.TEXTURE_CUBE_MAP_NEGATIVE_Z,
  ];
  const setup = cmdBuf()
    .viewport(0, 0, 800, 600)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LEQUAL)
    .depthMask(false)
    .clearColor(0.02, 0.02, 0.04, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_CUBE_MAP, envTex)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
    .texParameteri(GL.TEXTURE_CUBE_MAP, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE);
  for (let i = 0; i < faces.length; i++) {
    setup.texImage2D(faces[i], 0, GL.RGBA8, 64, 64, cubeFaceTexels(64, faceColors[i]), {
      format: GL.RGBA,
      type: GL.UNSIGNED_BYTE,
    });
  }
  setup
    .generateMipmap(GL.TEXTURE_CUBE_MAP)
    .useProgram(skyProgram)
    .bindBuffer(GL.ARRAY_BUFFER, cubeVbo)
    .bufferData(GL.ARRAY_BUFFER, cube.vertexBytes)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, cubeIbo)
    .bufferData(GL.ELEMENT_ARRAY_BUFFER, cube.indexBytes)
    .bindBuffer(GL.ARRAY_BUFFER, cubeVbo)
    .enableVertexAttribArray(skyPos)
    .vertexAttribPointer(skyPos, 3, GL.FLOAT, false, 24, 0)
    .uniformMatrix4fv(skyMvp, false, proj)
    .uniform1iv(skyEnv, [0])
    .useProgram(sphereProgram)
    .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
    .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
    .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
    .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
    .enableVertexAttribArray(spPos)
    .vertexAttribPointer(spPos, 3, GL.FLOAT, false, 24, 0)
    .enableVertexAttribArray(spNormal)
    .vertexAttribPointer(spNormal, 3, GL.FLOAT, false, 24, 12)
    .uniformMatrix4fv(spMvp, false, sphereMvp)
    .uniformMatrix4fv(spModel, false, model)
    .uniform1iv(spEnv, [0])
    .uniform3fv(spEye, [0, 0, 0]);
  execChecked(doc, node, setup.finish());
  const cmds = cmdBuf()
    .depthMask(false)
    .depthFunc(GL.LEQUAL)
    .useProgram(skyProgram)
    .bindBuffer(GL.ARRAY_BUFFER, cubeVbo)
    .vertexAttribPointer(skyPos, 3, GL.FLOAT, false, 24, 0)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, cubeIbo)
    .drawElements(GL.TRIANGLES, cube.indexCount, GL.UNSIGNED_SHORT, 0)
    .disable(GL.CULL_FACE)
    .depthMask(true)
    .depthFunc(GL.LESS)
    .useProgram(sphereProgram)
    .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
    .vertexAttribPointer(spPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(spNormal, 3, GL.FLOAT, false, 24, 12)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return glState("cubemap-reflect", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const corner = pixel(d, n, 5, 5);
    check(center.length === 4 && corner.length === 4, "cubemap readPixels");
    check(center[3] === 255 && corner[3] === 255, "cubemap alpha");
    check(center[0] > 150 && center[0] > center[2] + 80, `cubemap center ${center.join(",")}`);
    check(corner[2] > 150 && corner[2] > corner[0] + 80, `cubemap corner ${corner.join(",")}`);
    check(!samePixel(center, corner), "cubemap did not draw");
  });
}

const STREAM_VS = `precision highp float;
attribute vec3 aPos;
attribute vec2 aUv;
uniform mat4 uMvp;
varying vec2 vUv;
void main() {
  vUv = aUv;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const STREAM_FS = `precision highp float;
uniform sampler2D uTex;
uniform vec4 uTint;
varying vec2 vUv;
void main() {
  gl_FragColor = texture2D(uTex, vUv) * uTint;
}`;

function dynamicStreamState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const program = glProgram(doc, node, STREAM_VS, STREAM_FS);
  const grid = planeGridGeometry(24, 24);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aUv = attribLocation(doc, node, program, "aUv");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uTex = uniformLocation(doc, node, program, "uTex");
  const uTint = uniformLocation(doc, node, program, "uTint");
  const baseTexels = checkerTexels(128, 128, 16, [30, 40, 120, 255], [80, 30, 60, 255]);
  const patchTexels = cubeFaceTexels(64, [250, 210, 50, 255]);
  const wave = waveMeshBytes(24, 24, 0.4);
  const model = multiplyMat4(translation(0, 0, -2.6), rotationX(0.2));
  const mvp = multiplyMat4(perspective(Math.PI / 4, 800 / 600, 0.1, 100), model);
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .clearColor(0.02, 0.03, 0.06, 1)
      .clearDepth(1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, wave)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, grid.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 20, 0)
      .enableVertexAttribArray(aUv)
      .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 20, 12)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniform1iv(uTex, [0])
      .uniform4fv(uTint, [1, 1, 1, 1])
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, 128, 128, baseTexels)
      .generateMipmap(GL.TEXTURE_2D)
      .finish(),
  );
  const cmds = cmdBuf()
    .bindBuffer(GL.ARRAY_BUFFER, vbo)
    .bufferSubData(GL.ARRAY_BUFFER, 0, wave)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, tex)
    .texSubImage2D(GL.TEXTURE_2D, 0, [32, 32, 64, 64], patchTexels, {
      format: GL.RGBA,
      type: GL.UNSIGNED_BYTE,
    })
    .generateMipmap(GL.TEXTURE_2D)
    .useProgram(program)
    .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .drawElements(GL.TRIANGLES, grid.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return glState("dynamic-stream", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "dynamic-stream readPixels");
    check(center[3] === 255 && bg[3] === 255, "dynamic-stream alpha");
    check(!samePixel(center, bg), "dynamic-stream did not draw");
    check(
      center[0] > 180 && center[1] > 140 && center[2] < 120,
      `dynamic-stream center ${center.join(",")}`,
    );
  });
}

const LINES_VS = `precision highp float;
attribute vec3 aPos;
attribute vec3 aColor;
uniform mat4 uMvp;
varying vec3 vColor;
void main() {
  vColor = aColor;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const LINES_FS = `precision mediump float;
varying vec3 vColor;
void main() { gl_FragColor = vec4(vColor, 1.0); }`;
const POINTS_VS = `precision highp float;
attribute vec3 aPos;
attribute vec3 aColor;
uniform mat4 uMvp;
varying vec3 vColor;
void main() {
  gl_PointSize = 14.0;
  vColor = aColor;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const POINTS_FS = `precision mediump float;
varying vec3 vColor;
void main() {
  vec2 d = gl_PointCoord - vec2(0.5, 0.5);
  float r = length(d);
  float alpha = clamp(1.0 - r * 2.0, 0.0, 1.0);
  gl_FragColor = vec4(vColor, alpha * 0.85);
}`;

function linesPointsState() {
  const { doc, node } = glDocument(800, 600);
  const lineProgram = glProgram(doc, node, LINES_VS, LINES_FS);
  const pointProgram = glProgram(doc, node, POINTS_VS, POINTS_FS);
  const lineVbo = glBuffer(doc, node);
  const pointVbo = glBuffer(doc, node);
  const linePos = attribLocation(doc, node, lineProgram, "aPos");
  const lineColor = attribLocation(doc, node, lineProgram, "aColor");
  const lineMvp = uniformLocation(doc, node, lineProgram, "uMvp");
  const pointPos = attribLocation(doc, node, pointProgram, "aPos");
  const pointColor = attribLocation(doc, node, pointProgram, "aColor");
  const pointMvp = uniformLocation(doc, node, pointProgram, "uMvp");
  const lineVerts = [];
  for (let i = -4; i <= 4; i++) {
    const t = i * 0.5;
    const color = [0.15, 0.55, 1.0];
    lineVerts.push(-2, t, 0, ...color, 2, t, 0, ...color);
    lineVerts.push(t, -2, 0, ...color, t, 2, 0, ...color);
  }
  const pointVerts = [];
  for (let i = 0; i < 256; i++) {
    let x = 0;
    let y = 0;
    let z = 0;
    if (i > 0) {
      const angle = i * 2.39996;
      const radius = 0.12 * Math.sqrt(i);
      x = Math.cos(angle) * radius;
      y = Math.sin(angle) * radius * 0.75;
      z = 0.2 * Math.sin(i * 0.4);
    }
    pointVerts.push(x, y, z, 1.0, 0.55, 0.15);
  }
  const proj = perspective(Math.PI / 4, 800 / 600, 0.1, 100);
  const lineModel = multiplyMat4(translation(0, 0, -2.5), rotationX(-0.5));
  const pointModel = multiplyMat4(translation(0, 0, -2.5), rotationX(-0.35));
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .enable(GL.BLEND)
      .blendFunc(GL.SRC_ALPHA, GL.ONE)
      .blendEquation(GL.FUNC_ADD)
      .clearColor(0.01, 0.01, 0.02, 1)
      .clearDepth(1)
      .useProgram(lineProgram)
      .bindBuffer(GL.ARRAY_BUFFER, lineVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(lineVerts))
      .enableVertexAttribArray(linePos)
      .enableVertexAttribArray(lineColor)
      .uniformMatrix4fv(lineMvp, false, multiplyMat4(proj, lineModel))
      .useProgram(pointProgram)
      .bindBuffer(GL.ARRAY_BUFFER, pointVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(pointVerts))
      .enableVertexAttribArray(pointPos)
      .enableVertexAttribArray(pointColor)
      .uniformMatrix4fv(pointMvp, false, multiplyMat4(proj, pointModel))
      .finish(),
  );
  const cmds = cmdBuf()
    .clear(GL.COLOR_BUFFER_BIT)
    .useProgram(lineProgram)
    .bindBuffer(GL.ARRAY_BUFFER, lineVbo)
    .vertexAttribPointer(linePos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(lineColor, 3, GL.FLOAT, false, 24, 12)
    .drawArrays(GL.LINES, 0, lineVerts.length / 6)
    .useProgram(pointProgram)
    .bindBuffer(GL.ARRAY_BUFFER, pointVbo)
    .vertexAttribPointer(pointPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(pointColor, 3, GL.FLOAT, false, 24, 12)
    .drawArrays(GL.POINTS, 0, 256)
    .finish();
  return glState("lines-points", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "lines-points readPixels");
    check(center[3] === 255 && bg[3] === 255, "lines-points alpha");
    check(!samePixel(center, bg), "lines-points did not draw");
    check(sumRgb(center) > 60, `lines-points center ${center.join(",")}`);
  });
}

const MANDEL_VS = `attribute vec2 aPos;
varying vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;
const MANDEL_FS = `precision highp float;
varying vec2 vUv;
void main() {
  vec2 c = (vUv - 0.5) * vec2(2.8, 2.1) + vec2(-0.25, 0.0);
  vec2 z = vec2(0.0, 0.0);
  float iter = 0.0;
  for (int i = 0; i < 32; i++) {
    if (dot(z, z) > 4.0) break;
    z = vec2(z.x * z.x - z.y * z.y, 2.0 * z.x * z.y) + c;
    iter += 1.0;
  }
  vec3 col;
  if (iter < 32.0) {
    float t = iter / 32.0;
    col = vec3(0.1 + 0.9 * t, 0.2 + 0.5 * sin(t * 12.0), 0.9 - 0.8 * t);
  } else {
    col = vec3(0.02, 0.02, 0.04);
  }
  gl_FragColor = vec4(col, 1.0);
}`;

function mandelbrotState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, MANDEL_VS, MANDEL_FS);
  const vbo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const quad = [-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1];
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .clearColor(0.01, 0.01, 0.02, 1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(quad))
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
      .finish(),
  );
  const cmds = cmdBuf().clear(GL.COLOR_BUFFER_BIT).drawArrays(GL.TRIANGLES, 0, 6).finish();
  return glState("mandelbrot-loop", doc, node, cmds, (d, n) => {
    const inside = pixel(d, n, 400, 300);
    const outside = pixel(d, n, 600, 450);
    check(inside.length === 4 && outside.length === 4, "mandelbrot readPixels");
    check(inside[3] === 255 && outside[3] === 255, "mandelbrot alpha");
    check(sumRgb(inside) < 60 && inside[0] < 25, `mandelbrot inside ${inside.join(",")}`);
    check(sumRgb(outside) > 120, `mandelbrot outside ${outside.join(",")}`);
    check(!samePixel(inside, outside), "mandelbrot did not vary");
  });
}

const MATCAP_VS = `precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
uniform mat4 uMvp;
uniform mat3 uNormalMat;
varying vec3 vNormal;
void main() {
  vNormal = uNormalMat * aNormal;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const MATCAP_FS = `precision mediump float;
varying vec3 vNormal;
uniform sampler2D uMatcap;
void main() {
  vec2 uv = normalize(vNormal).xy * 0.5 + 0.5;
  gl_FragColor = texture2D(uMatcap, uv);
}`;

function matcapState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, MATCAP_VS, MATCAP_FS);
  const sphere = sphereGeometry(32, 32);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uNormalMat = uniformLocation(doc, node, program, "uNormalMat");
  const uMatcap = uniformLocation(doc, node, program, "uMatcap");
  const texels = matcapTexels(128);
  const mvp = multiplyMat4(perspective(Math.PI / 4, 800 / 600, 0.1, 100), translation(0, 0, -3));
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .clearColor(0.03, 0.03, 0.05, 1)
      .clearDepth(1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 24, 0)
      .enableVertexAttribArray(aNormal)
      .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 24, 12)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix3fv(uNormalMat, false, IDENTITY3)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA, 128, 128, texels)
      .uniform1iv(uMatcap, [0])
      .finish(),
  );
  const cmds = cmdBuf()
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return glState("matcap", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "matcap readPixels");
    check(center[3] === 255 && bg[3] === 255, "matcap alpha");
    check(!samePixel(center, bg), "matcap did not draw");
    check(sumRgb(center) > 300, `matcap center ${center.join(",")}`);
  });
}

const MIPMAP_VS = `precision highp float;
attribute vec3 aPos;
attribute vec2 aUv;
uniform mat4 uMvp;
varying vec2 vUv;
void main() {
  vUv = aUv;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const MIPMAP_FS = `precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uUvScale;
uniform vec4 uTint;
void main() {
  gl_FragColor = texture2D(uTex, vUv * uUvScale) * uTint;
}`;

function mipmapTrilinearState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const program = glProgram(doc, node, MIPMAP_VS, MIPMAP_FS);
  const ground = planeGridGeometry(8, 8);
  const cube = cubeGeometry({ uv: true });
  const groundVbo = glBuffer(doc, node);
  const groundIbo = glBuffer(doc, node);
  const cubeVbo = glBuffer(doc, node);
  const cubeIbo = glBuffer(doc, node);
  const groundVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const cubeVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aUv = attribLocation(doc, node, program, "aUv");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uTex = uniformLocation(doc, node, program, "uTex");
  const uUvScale = uniformLocation(doc, node, program, "uUvScale");
  const uTint = uniformLocation(doc, node, program, "uTint");
  const texels = checkerTexels(256, 256, 4, [235, 235, 235, 255], [25, 25, 25, 255]);
  const proj = perspective(Math.PI / 4, 800 / 600, 0.1, 100);
  const groundModel = multiplyMat4(
    translation(0, -0.8, -11.5),
    multiplyMat4(rotationX(-Math.PI / 2), scaling(10, 10, 1)),
  );
  const groundMvp = multiplyMat4(proj, groundModel);
  const cubeModel1 = multiplyMat4(
    translation(-1.4, -0.2, -5.5),
    multiplyMat4(rotationY(0.4), scaling(1.4, 1.4, 1.4)),
  );
  const cubeModel2 = multiplyMat4(
    translation(1.5, -0.2, -6.0),
    multiplyMat4(rotationY(-0.5), scaling(1.4, 1.4, 1.4)),
  );
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .clearColor(0.25, 0.45, 0.8, 1)
      .clearDepth(1)
      .useProgram(program)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR_MIPMAP_LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 256, 256, texels, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .generateMipmap(GL.TEXTURE_2D)
      .uniform1iv(uTex, [0])
      .bindVertexArray(groundVao)
      .bindBuffer(GL.ARRAY_BUFFER, groundVbo)
      .bufferData(GL.ARRAY_BUFFER, ground.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, groundIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, ground.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, groundVbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 20, 0)
      .enableVertexAttribArray(aUv)
      .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 20, 12)
      .bindVertexArray(cubeVao)
      .bindBuffer(GL.ARRAY_BUFFER, cubeVbo)
      .bufferData(GL.ARRAY_BUFFER, cube.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, cubeIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, cube.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, cubeVbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 32, 0)
      .enableVertexAttribArray(aUv)
      .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 32, 24)
      .finish(),
  );
  const cmds = cmdBuf()
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(program)
    .bindVertexArray(groundVao)
    .uniformMatrix4fv(uMvp, false, groundMvp)
    .uniform2fv(uUvScale, [16, 16])
    .uniform4fv(uTint, [1, 1, 1, 1])
    .drawElements(GL.TRIANGLES, ground.indexCount, GL.UNSIGNED_SHORT, 0)
    .bindVertexArray(cubeVao)
    .uniformMatrix4fv(uMvp, false, multiplyMat4(proj, cubeModel1))
    .uniform2fv(uUvScale, [2, 2])
    .uniform4fv(uTint, [1.0, 0.9, 0.75, 1])
    .drawElements(GL.TRIANGLES, cube.indexCount, GL.UNSIGNED_SHORT, 0)
    .uniformMatrix4fv(uMvp, false, multiplyMat4(proj, cubeModel2))
    .uniform4fv(uTint, [0.75, 0.9, 1.0, 1])
    .drawElements(GL.TRIANGLES, cube.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return glState("mipmap-trilinear", doc, node, cmds, (d, n) => {
    const sky = pixel(d, n, 5, 590);
    const nearLums = [];
    const farLums = [];
    let farR = 0;
    let farB = 0;
    for (let i = 0; i < 6; i++) {
      nearLums.push(sumRgb(pixel(d, n, 380 + i * 8, 60)));
      const fp = pixel(d, n, 380 + i * 8, 270);
      farLums.push(sumRgb(fp));
      farR += fp[0];
      farB += fp[2];
    }
    check(sky.length === 4 && sky[3] === 255, "mipmap sky");
    const nearSpread = Math.max(...nearLums) - Math.min(...nearLums);
    const farSpread = Math.max(...farLums) - Math.min(...farLums);
    const farAvg = farLums.reduce((a, b) => a + b, 0) / farLums.length;
    check(nearSpread > 30, `mipmap near flat ${nearLums.join(",")}`);
    check(farSpread < 30, `mipmap far noisy ${farLums.join(",")}`);
    check(farAvg > 150, `mipmap far dark ${farAvg}`);
    check(Math.abs(farR - farB) / 6 < 40, `mipmap far not gray ${farR / 6},${farB / 6}`);
    check(sky[2] > sky[0] + 60, `mipmap sky ${sky.join(",")}`);
  });
}

const MRT_G_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
uniform mat4 uMvp;
out vec3 vNormal;
out vec3 vWorld;
void main() {
  vNormal = aNormal;
  vWorld = aPos;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const MRT_G_FS = `#version 300 es
precision highp float;
in vec3 vNormal;
in vec3 vWorld;
layout(location = 0) out vec4 outAlbedo;
layout(location = 1) out vec4 outNormal;
layout(location = 2) out vec4 outWorld;
void main() {
  outAlbedo = vec4(0.85, 0.48, 0.22, 1.0);
  outNormal = vec4(normalize(vNormal) * 0.5 + 0.5, 1.0);
  outWorld = vec4(vWorld, 1.0);
}`;
const MRT_R_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;
const MRT_R_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uAlbedo;
uniform sampler2D uNormal;
uniform sampler2D uWorld;
out vec4 fragColor;
void main() {
  vec4 albedo = texture(uAlbedo, vUv);
  vec4 nrm = texture(uNormal, vUv);
  vec4 world = texture(uWorld, vUv);
  if (albedo.a < 0.5) {
    fragColor = vec4(0.03, 0.04, 0.08, 1.0);
    return;
  }
  vec3 N = normalize(nrm.xyz * 2.0 - 1.0);
  vec3 L = normalize(vec3(1.5, 2.5, 2.5) - world.xyz);
  vec3 V = normalize(vec3(0.0, 0.0, 3.0) - world.xyz);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float spec = pow(max(dot(N, H), 0.0), 48.0);
  vec3 col = albedo.rgb * (0.15 + 0.85 * diff) + vec3(1.0, 0.96, 0.9) * spec * 0.8;
  fragColor = vec4(col, 1.0);
}`;

function mrtDeferredState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const gProgram = glProgram(doc, node, MRT_G_VS, MRT_G_FS);
  const rProgram = glProgram(doc, node, MRT_R_VS, MRT_R_FS);
  const sphere = sphereGeometry(32, 32);
  const albedoTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const normalTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const posTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const resolveTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const gFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  const rFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  const depthRb = glCreateObj(doc, node, OBJ.RENDERBUFFER, 0);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const quadVbo = glBuffer(doc, node);
  const sphereVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const quadVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const gPos = attribLocation(doc, node, gProgram, "aPos");
  const gNormal = attribLocation(doc, node, gProgram, "aNormal");
  const gMvp = uniformLocation(doc, node, gProgram, "uMvp");
  const rPos = attribLocation(doc, node, rProgram, "aPos");
  const rAlbedo = uniformLocation(doc, node, rProgram, "uAlbedo");
  const rNormal = uniformLocation(doc, node, rProgram, "uNormal");
  const rWorld = uniformLocation(doc, node, rProgram, "uWorld");
  const mvp = multiplyMat4(perspective(Math.PI / 4, 400 / 300, 0.1, 100), translation(0, 0, -3));
  const quadBytes = floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]);
  execChecked(
    doc,
    node,
    cmdBuf()
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, albedoTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 400, 300, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindTexture(GL.TEXTURE_2D, normalTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 400, 300, null, {
        format: GL.RGBA,
        type: GL.HALF_FLOAT,
      })
      .bindTexture(GL.TEXTURE_2D, posTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA16F, 400, 300, null, {
        format: GL.RGBA,
        type: GL.HALF_FLOAT,
      })
      .bindTexture(GL.TEXTURE_2D, resolveTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 400, 300, null, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .bindRenderbuffer(GL.RENDERBUFFER, depthRb)
      .renderbufferStorage(GL.RENDERBUFFER, GL.DEPTH_COMPONENT24, 400, 300)
      .bindFramebuffer(GL.FRAMEBUFFER, gFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, albedoTex, 0)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT1, GL.TEXTURE_2D, normalTex, 0)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT2, GL.TEXTURE_2D, posTex, 0)
      .framebufferRenderbuffer(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.RENDERBUFFER, depthRb)
      .drawBuffers([GL.COLOR_ATTACHMENT0, GL.COLOR_ATTACHMENT1, GL.COLOR_ATTACHMENT2])
      .finish(),
  );
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    "mrt g-buffer incomplete",
  );
  execChecked(
    doc,
    node,
    cmdBuf()
      .bindFramebuffer(GL.FRAMEBUFFER, rFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.COLOR_ATTACHMENT0, GL.TEXTURE_2D, resolveTex, 0)
      .finish(),
  );
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    "mrt resolve incomplete",
  );
  execChecked(
    doc,
    node,
    cmdBuf()
      .useProgram(gProgram)
      .bindVertexArray(sphereVao)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, sphereIbo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, sphereVbo)
      .enableVertexAttribArray(gPos)
      .vertexAttribPointer(gPos, 3, GL.FLOAT, false, 24, 0)
      .enableVertexAttribArray(gNormal)
      .vertexAttribPointer(gNormal, 3, GL.FLOAT, false, 24, 12)
      .uniformMatrix4fv(gMvp, false, mvp)
      .useProgram(rProgram)
      .bindVertexArray(quadVao)
      .bindBuffer(GL.ARRAY_BUFFER, quadVbo)
      .bufferData(GL.ARRAY_BUFFER, quadBytes)
      .enableVertexAttribArray(rPos)
      .vertexAttribPointer(rPos, 2, GL.FLOAT, false, 8, 0)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, albedoTex)
      .uniform1iv(rAlbedo, [0])
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_2D, normalTex)
      .uniform1iv(rNormal, [1])
      .activeTexture(GL.TEXTURE2)
      .bindTexture(GL.TEXTURE_2D, posTex)
      .uniform1iv(rWorld, [2])
      .finish(),
  );
  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, gFbo)
    .viewport(0, 0, 400, 300)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .colorMask(true, true, true, true)
    .clearColor(0, 0, 0, 0)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .useProgram(gProgram)
    .bindVertexArray(sphereVao)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .bindFramebuffer(GL.FRAMEBUFFER, rFbo)
    .viewport(0, 0, 400, 300)
    .disable(GL.DEPTH_TEST)
    .depthMask(false)
    .useProgram(rProgram)
    .bindVertexArray(quadVao)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .bindFramebuffer(GL.READ_FRAMEBUFFER, rFbo)
    .bindFramebuffer(GL.DRAW_FRAMEBUFFER, 0)
    .blitFramebuffer([0, 0, 400, 300], [0, 0, 800, 600], GL.COLOR_BUFFER_BIT, GL.LINEAR)
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .finish();
  return glState("mrt-deferred", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "mrt readPixels");
    check(center[3] === 255 && bg[3] === 255, "mrt alpha");
    check(!samePixel(center, bg), "mrt did not draw");
    check(sumRgb(center) > 120, `mrt center ${center.join(",")}`);
    check(sumRgb(bg) < 100, `mrt background ${bg.join(",")}`);
  });
}

const NPOT_VS = `precision highp float;
attribute vec3 aPos;
attribute vec2 aUv;
uniform mat4 uMvp;
varying vec2 vUv;
void main() {
  vUv = aUv;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const NPOT_FS = `precision highp float;
uniform sampler2D uTex;
uniform vec4 uTint;
varying vec2 vUv;
void main() {
  gl_FragColor = texture2D(uTex, vUv) * uTint;
}`;

function npotTexturedState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const program = glProgram(doc, node, NPOT_VS, NPOT_FS);
  const cube = cubeGeometry({ uv: true });
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const tex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aUv = attribLocation(doc, node, program, "aUv");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uTex = uniformLocation(doc, node, program, "uTex");
  const uTint = uniformLocation(doc, node, program, "uTint");
  const texels = checkerTexels(193, 137, 16, [235, 120, 40, 255], [40, 150, 220, 255]);
  const model = multiplyMat4(
    translation(0, 0, -2.6),
    multiplyMat4(rotationY(0.55), rotationX(0.35)),
  );
  const mvp = multiplyMat4(perspective(Math.PI / 4, 800 / 600, 0.1, 100), model);
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .clearColor(0.04, 0.04, 0.07, 1)
      .clearDepth(1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, cube.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, cube.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 32, 0)
      .enableVertexAttribArray(aUv)
      .vertexAttribPointer(aUv, 2, GL.FLOAT, false, 32, 24)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniform1iv(uTex, [0])
      .uniform4fv(uTint, [1, 1, 1, 1])
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, tex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.MIRRORED_REPEAT)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.MIRRORED_REPEAT)
      .texImage2D(GL.TEXTURE_2D, 0, GL.RGBA8, 193, 137, texels, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .finish(),
  );
  const cmds = cmdBuf()
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .drawElements(GL.TRIANGLES, cube.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return glState("npot-textured", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const bg = pixel(d, n, 5, 5);
    check(center.length === 4 && bg.length === 4, "npot readPixels");
    check(center[3] === 255 && bg[3] === 255, "npot alpha");
    check(!samePixel(center, bg), "npot did not draw");
    check(sumRgb(center) > 120, `npot center ${center.join(",")}`);
    check(sumRgb(bg) < 80, `npot background ${bg.join(",")}`);
  });
}

const NOISE_VS = `attribute vec2 aPos;
varying vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;
const NOISE_FS = `precision highp float;
varying vec2 vUv;
float hash(vec2 p) {
  return fract(sin(dot(p, vec2(127.1, 311.7))) * 43758.5453);
}
float valueNoise(vec2 p) {
  vec2 i = floor(p);
  vec2 f = fract(p);
  vec2 u = f * f * (3.0 - 2.0 * f);
  float a = hash(i);
  float b = hash(i + vec2(1.0, 0.0));
  float c = hash(i + vec2(0.0, 1.0));
  float d = hash(i + vec2(1.0, 1.0));
  return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}
void main() {
  vec2 p = vUv * 4.0;
  float sum = 0.0;
  float norm = 0.0;
  float amp = 0.5;
  for (int i = 0; i < 4; i++) {
    sum += amp * valueNoise(p);
    norm += amp;
    p = p * 2.0 + vec2(1.7, 9.2);
    amp *= 0.5;
  }
  float n = sum / norm;
  vec3 col = mix(vec3(0.05, 0.15, 0.35), vec3(0.95, 0.85, 0.55), n);
  gl_FragColor = vec4(col, 1.0);
}`;

function proceduralNoiseState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, NOISE_VS, NOISE_FS);
  const vbo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const quad = [-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1];
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .clearColor(0.01, 0.01, 0.02, 1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(quad))
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
      .finish(),
  );
  const cmds = cmdBuf().clear(GL.COLOR_BUFFER_BIT).drawArrays(GL.TRIANGLES, 0, 6).finish();
  return glState("procedural-noise", doc, node, cmds, (d, n) => {
    const samples = [
      pixel(d, n, 100, 100),
      pixel(d, n, 400, 300),
      pixel(d, n, 700, 500),
      pixel(d, n, 200, 450),
      pixel(d, n, 650, 120),
    ];
    for (const p of samples) check(p.length === 4 && p[3] === 255, "noise readPixels");
    const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
    check(unique.size >= 3, `noise flat ${Array.from(unique).join(" ")}`);
  });
}

const READPIXEL_VS = `precision highp float;
attribute vec3 aPos;
attribute vec3 aNormal;
uniform mat4 uMvp;
uniform mat3 uNormalMat;
varying vec3 vNormal;
varying vec3 vWorld;
void main() {
  vNormal = uNormalMat * aNormal;
  vWorld = aPos;
  gl_Position = uMvp * vec4(aPos, 1.0);
}`;
const READPIXEL_FS = `precision mediump float;
varying vec3 vNormal;
varying vec3 vWorld;
uniform vec3 uEye;
uniform vec3 uLightPos;
uniform vec3 uBaseColor;
uniform float uShininess;
void main() {
  vec3 N = normalize(vNormal);
  vec3 L = normalize(uLightPos - vWorld);
  vec3 V = normalize(uEye - vWorld);
  vec3 H = normalize(L + V);
  float diff = max(dot(N, L), 0.0);
  float spec = pow(max(dot(N, H), 0.0), uShininess);
  vec3 col = uBaseColor * (0.15 + 0.85 * diff) + vec3(1.0, 0.98, 0.92) * spec;
  gl_FragColor = vec4(col, 1.0);
}`;

function readpixelsState() {
  const { doc, node } = glDocument(800, 600);
  const program = glProgram(doc, node, READPIXEL_VS, READPIXEL_FS);
  const sphere = sphereGeometry(32, 32);
  const vbo = glBuffer(doc, node);
  const ibo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const aNormal = attribLocation(doc, node, program, "aNormal");
  const uMvp = uniformLocation(doc, node, program, "uMvp");
  const uNormalMat = uniformLocation(doc, node, program, "uNormalMat");
  const uEye = uniformLocation(doc, node, program, "uEye");
  const uLightPos = uniformLocation(doc, node, program, "uLightPos");
  const uBaseColor = uniformLocation(doc, node, program, "uBaseColor");
  const uShininess = uniformLocation(doc, node, program, "uShininess");
  const mvp = multiplyMat4(perspective(Math.PI / 4, 800 / 600, 0.1, 100), translation(0, 0, -3));
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .enable(GL.DEPTH_TEST)
      .depthFunc(GL.LESS)
      .depthMask(true)
      .clearColor(0.05, 0.05, 0.1, 1)
      .clearDepth(1)
      .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, sphere.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, sphere.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 3, GL.FLOAT, false, 24, 0)
      .enableVertexAttribArray(aNormal)
      .vertexAttribPointer(aNormal, 3, GL.FLOAT, false, 24, 12)
      .uniformMatrix4fv(uMvp, false, mvp)
      .uniformMatrix3fv(uNormalMat, false, IDENTITY3)
      .uniform3fv(uEye, [0, 0, 3])
      .uniform3fv(uLightPos, [1.5, 2.5, 2.5])
      .uniform3fv(uBaseColor, [0.25, 0.55, 0.85])
      .uniform1fv(uShininess, [32])
      .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
      .finish(),
  );
  const state = {
    doc,
    node,
    length: 0,
    verify() {
      check(state.length === 800 * 600 * 4, `readpixels length ${state.length}`);
      const center = pixel(doc, node, 400, 300);
      const edge = pixel(doc, node, 5, 5);
      check(center.length === 4 && edge.length === 4, "readpixels probe");
      check(center[3] === 255 && sumRgb(center) > 30, `readpixels center ${center.join(",")}`);
      check(!samePixel(center, edge), "readpixels did not draw");
    },
  };
  return state;
}

const SHADOW_DEPTH_VS = `precision highp float;
attribute vec3 aPos;
uniform mat4 uLightViewProj;
uniform mat4 uModel;
void main() {
  gl_Position = uLightViewProj * uModel * vec4(aPos, 1.0);
}`;
const SHADOW_DEPTH_FS = `precision mediump float;
void main() { gl_FragColor = vec4(1.0); }`;
const SHADOW_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
uniform mat4 uViewProj;
uniform mat4 uLightViewProj;
uniform mat4 uModel;
out vec4 vShadowCoord;
out vec3 vWorld;
void main() {
  vec4 world = uModel * vec4(aPos, 1.0);
  vWorld = world.xyz;
  vShadowCoord = uLightViewProj * world;
  gl_Position = uViewProj * world;
}`;
const SHADOW_FS = `#version 300 es
precision highp float;
in vec4 vShadowCoord;
in vec3 vWorld;
uniform highp sampler2DShadow uShadow;
uniform vec3 uBaseColor;
out vec4 fragColor;
void main() {
  vec3 proj = vShadowCoord.xyz / vShadowCoord.w;
  proj = proj * 0.5 + 0.5;
  proj.z -= 0.003;
  float lit = texture(uShadow, vec3(proj.xy, proj.z));
  float shade = 0.3 + 0.7 * lit;
  vec3 col = uBaseColor * shade + vec3(0.02, 0.02, 0.03);
  fragColor = vec4(col, 1.0);
}`;

function shadowPcfState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const depthProgram = glProgram(doc, node, SHADOW_DEPTH_VS, SHADOW_DEPTH_FS);
  const mainProgram = glProgram(doc, node, SHADOW_VS, SHADOW_FS);
  const floor = planeGridGeometry(8, 8);
  const sphere = sphereGeometry(24, 24);
  const depthTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const depthFbo = glCreateObj(doc, node, OBJ.FRAMEBUFFER, 0);
  const floorVbo = glBuffer(doc, node);
  const floorIbo = glBuffer(doc, node);
  const sphereVbo = glBuffer(doc, node);
  const sphereIbo = glBuffer(doc, node);
  const floorVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const sphereVao = glCreateObj(doc, node, OBJ.VERTEX_ARRAY, 0);
  const dPos = attribLocation(doc, node, depthProgram, "aPos");
  const dLight = uniformLocation(doc, node, depthProgram, "uLightViewProj");
  const dModel = uniformLocation(doc, node, depthProgram, "uModel");
  const mPos = attribLocation(doc, node, mainProgram, "aPos");
  const mView = uniformLocation(doc, node, mainProgram, "uViewProj");
  const mLight = uniformLocation(doc, node, mainProgram, "uLightViewProj");
  const mModel = uniformLocation(doc, node, mainProgram, "uModel");
  const mShadow = uniformLocation(doc, node, mainProgram, "uShadow");
  const mBase = uniformLocation(doc, node, mainProgram, "uBaseColor");
  const viewProj = multiplyMat4(
    perspective(Math.PI / 4, 800 / 600, 0.1, 100),
    multiplyMat4(rotationX(Math.atan(0.4)), translation(0, -1.2, -3)),
  );
  const lightViewProj = multiplyMat4(
    perspective(Math.PI / 3, 1, 0.5, 20),
    multiplyMat4(rotationX(Math.PI / 2), translation(0, -4, 0)),
  );
  const floorModel = multiplyMat4(
    translation(0, -0.8, 0),
    multiplyMat4(rotationX(-Math.PI / 2), scaling(2.5, 2.5, 1)),
  );
  const sphereModel = multiplyMat4(translation(0, 0.1, 0), scaling(0.6, 0.6, 0.6));
  execChecked(
    doc,
    node,
    cmdBuf()
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D, depthTex)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_COMPARE_MODE, GL.COMPARE_REF_TO_TEXTURE)
      .texParameteri(GL.TEXTURE_2D, GL.TEXTURE_COMPARE_FUNC, GL.LEQUAL)
      .texImage2D(GL.TEXTURE_2D, 0, GL.DEPTH_COMPONENT24, 256, 256, null, {
        format: GL.DEPTH_COMPONENT,
        type: GL.UNSIGNED_INT,
      })
      .bindFramebuffer(GL.FRAMEBUFFER, depthFbo)
      .framebufferTexture2D(GL.FRAMEBUFFER, GL.DEPTH_ATTACHMENT, GL.TEXTURE_2D, depthTex, 0)
      .finish(),
  );
  check(
    doc.webglCheckFramebufferStatus(node, GL.FRAMEBUFFER) === GL.FRAMEBUFFER_COMPLETE,
    "shadow framebuffer incomplete",
  );
  const setup = cmdBuf();
  for (const [vao, vbo, ibo, geom] of [
    [floorVao, floorVbo, floorIbo, floor],
    [sphereVao, sphereVbo, sphereIbo, sphere],
  ]) {
    setup
      .bindVertexArray(vao)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, geom.vertexBytes)
      .bindBuffer(GL.ELEMENT_ARRAY_BUFFER, ibo)
      .bufferData(GL.ELEMENT_ARRAY_BUFFER, geom.indexBytes)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .enableVertexAttribArray(dPos)
      .vertexAttribPointer(dPos, 3, GL.FLOAT, false, geom.stride, 0);
    if (mPos !== dPos) {
      setup
        .enableVertexAttribArray(mPos)
        .vertexAttribPointer(mPos, 3, GL.FLOAT, false, geom.stride, 0);
    }
  }
  setup
    .useProgram(mainProgram)
    .uniformMatrix4fv(mView, false, viewProj)
    .uniformMatrix4fv(mLight, false, lightViewProj)
    .uniform1iv(mShadow, [0])
    .useProgram(depthProgram)
    .uniformMatrix4fv(dLight, false, lightViewProj);
  execChecked(doc, node, setup.finish());
  const cmds = cmdBuf()
    .bindFramebuffer(GL.FRAMEBUFFER, depthFbo)
    .viewport(0, 0, 256, 256)
    .colorMask(false, false, false, false)
    .depthMask(true)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .enable(GL.POLYGON_OFFSET_FILL)
    .polygonOffset(2, 4)
    .clearDepth(1)
    .clear(GL.DEPTH_BUFFER_BIT)
    .useProgram(depthProgram)
    .bindVertexArray(sphereVao)
    .uniformMatrix4fv(dLight, false, lightViewProj)
    .uniformMatrix4fv(dModel, false, sphereModel)
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .bindFramebuffer(GL.FRAMEBUFFER, 0)
    .viewport(0, 0, 800, 600)
    .colorMask(true, true, true, true)
    .disable(GL.POLYGON_OFFSET_FILL)
    .clearColor(0.03, 0.04, 0.07, 1)
    .clearDepth(1)
    .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT)
    .enable(GL.DEPTH_TEST)
    .depthFunc(GL.LESS)
    .depthMask(true)
    .activeTexture(GL.TEXTURE0)
    .bindTexture(GL.TEXTURE_2D, depthTex)
    .useProgram(mainProgram)
    .bindVertexArray(floorVao)
    .uniformMatrix4fv(mView, false, viewProj)
    .uniformMatrix4fv(mLight, false, lightViewProj)
    .uniformMatrix4fv(mModel, false, floorModel)
    .uniform3fv(mBase, [0.55, 0.6, 0.7])
    .drawElements(GL.TRIANGLES, floor.indexCount, GL.UNSIGNED_SHORT, 0)
    .bindVertexArray(sphereVao)
    .uniformMatrix4fv(mModel, false, sphereModel)
    .uniform3fv(mBase, [0.9, 0.5, 0.2])
    .drawElements(GL.TRIANGLES, sphere.indexCount, GL.UNSIGNED_SHORT, 0)
    .finish();
  return glState("shadow-pcf", doc, node, cmds, (d, n) => {
    const [sx, sy] = project(viewProj, 0, -0.8, 0, 800, 600);
    const [lx, ly] = project(viewProj, 1.4, -0.8, 0, 800, 600);
    const shadow = pixel(d, n, sx, sy);
    const lit = pixel(d, n, lx, ly);
    check(shadow.length === 4 && lit.length === 4, "shadow readPixels");
    check(shadow[3] === 255 && lit[3] === 255, "shadow alpha");
    check(
      sumRgb(lit) > sumRgb(shadow) + 100,
      `shadow lit ${lit.join(",")} dark ${shadow.join(",")}`,
    );
  });
}

const STENCIL_FILL_VS = `precision highp float;
attribute vec3 aPos;
attribute vec3 aColor;
varying vec3 vColor;
void main() {
  vColor = aColor;
  gl_Position = vec4(aPos, 1.0);
}`;
const STENCIL_FILL_FS = `precision mediump float;
varying vec3 vColor;
void main() { gl_FragColor = vec4(vColor, 1.0); }`;

function stencilTileState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true, stencil: true });
  const maskProgram = glProgram(doc, node, FLAT2_VS, FLAT2_FS);
  const fillProgram = glProgram(doc, node, STENCIL_FILL_VS, STENCIL_FILL_FS);
  const maskVbo = glBuffer(doc, node);
  const fillVbo = glBuffer(doc, node);
  const maskPos = attribLocation(doc, node, maskProgram, "aPos");
  const fillPos = attribLocation(doc, node, fillProgram, "aPos");
  const fillColor = attribLocation(doc, node, fillProgram, "aColor");
  const maskBytes = floatBytes([
    -0.75, -0.75, 0.75, -0.75, -0.75, 0.75, 0.75, -0.75, 0.75, 0.75, -0.75, 0.75,
  ]);
  const cols = 25;
  const rows = 20;
  const fill = new Float32Array(cols * rows * 6 * 6);
  let w = 0;
  const put = (x, y, r, g, b) => {
    fill[w++] = x;
    fill[w++] = y;
    fill[w++] = 0;
    fill[w++] = r;
    fill[w++] = g;
    fill[w++] = b;
  };
  for (let row = 0; row < rows; row++) {
    const y0 = -1 + (row * 2) / rows;
    const y1 = -1 + ((row + 1) * 2) / rows;
    for (let col = 0; col < cols; col++) {
      const x0 = -1 + (col * 2) / cols;
      const x1 = -1 + ((col + 1) * 2) / cols;
      const r = 0.85;
      const g = 0.35 + 0.55 * (col / (cols - 1));
      const b = 0.15 + 0.3 * (row / (rows - 1));
      put(x0, y0, r, g, b);
      put(x1, y0, r, g, b);
      put(x1, y1, r, g, b);
      put(x0, y0, r, g, b);
      put(x1, y1, r, g, b);
      put(x0, y1, r, g, b);
    }
  }
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .disable(GL.STENCIL_TEST)
      .disable(GL.SCISSOR_TEST)
      .colorMask(true, true, true, true)
      .stencilMask(0xff)
      .clearColor(0.06, 0.08, 0.12, 1)
      .clearStencil(0)
      .clearDepth(1)
      .clear(GL.COLOR_BUFFER_BIT | GL.DEPTH_BUFFER_BIT | GL.STENCIL_BUFFER_BIT)
      .useProgram(maskProgram)
      .bindBuffer(GL.ARRAY_BUFFER, maskVbo)
      .bufferData(GL.ARRAY_BUFFER, maskBytes)
      .enableVertexAttribArray(maskPos)
      .vertexAttribPointer(maskPos, 2, GL.FLOAT, false, 8, 0)
      .useProgram(fillProgram)
      .bindBuffer(GL.ARRAY_BUFFER, fillVbo)
      .bufferData(GL.ARRAY_BUFFER, floatBytes(fill))
      // Every enabled attribute needs a buffer before any draw, even one the mask never reads.
      .enableVertexAttribArray(fillPos)
      .vertexAttribPointer(fillPos, 3, GL.FLOAT, false, 24, 0)
      .enableVertexAttribArray(fillColor)
      .vertexAttribPointer(fillColor, 3, GL.FLOAT, false, 24, 12)
      .finish(),
  );
  const cmds = cmdBuf()
    .disable(GL.SCISSOR_TEST)
    .enable(GL.STENCIL_TEST)
    .colorMask(false, false, false, false)
    .stencilFunc(GL.ALWAYS, 1, 0xff)
    .stencilOp(GL.KEEP, GL.KEEP, GL.REPLACE)
    .stencilMask(0xff)
    .useProgram(maskProgram)
    .bindBuffer(GL.ARRAY_BUFFER, maskVbo)
    .vertexAttribPointer(maskPos, 2, GL.FLOAT, false, 8, 0)
    .drawArrays(GL.TRIANGLES, 0, 6)
    .colorMask(true, true, true, true)
    .stencilFunc(GL.EQUAL, 1, 0xff)
    .stencilOp(GL.KEEP, GL.KEEP, GL.KEEP)
    .stencilMask(0)
    .enable(GL.SCISSOR_TEST)
    .scissor(150, 100, 500, 400)
    .useProgram(fillProgram)
    .bindBuffer(GL.ARRAY_BUFFER, fillVbo)
    .vertexAttribPointer(fillPos, 3, GL.FLOAT, false, 24, 0)
    .vertexAttribPointer(fillColor, 3, GL.FLOAT, false, 24, 12)
    .drawArrays(GL.TRIANGLES, 0, cols * rows * 6)
    .finish();
  return glState("stencil-tile", doc, node, cmds, (d, n) => {
    const center = pixel(d, n, 400, 300);
    const corner = pixel(d, n, 5, 5);
    const scissored = pixel(d, n, 120, 300);
    check(
      center.length === 4 && corner.length === 4 && scissored.length === 4,
      "stencil readPixels",
    );
    check(center[3] === 255 && corner[3] === 255, "stencil alpha");
    check(!samePixel(center, corner), "stencil did not fill");
    check(sumRgb(center) > 150, `stencil center ${center.join(",")}`);
    check(samePixel(corner, scissored), "stencil scissor leaked");
    check(sumRgb(corner) < 90, `stencil background ${corner.join(",")}`);
  });
}

const TEX3D_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}`;
const TEX3D_FS = `#version 300 es
precision highp float;
in vec2 vUv;
uniform mediump sampler2DArray uArray;
uniform mediump sampler3D uVolume;
out vec4 fragColor;
void main() {
  vec4 a = texture(uArray, vec3(vUv, vUv.x * 7.0));
  vec4 b = texture(uVolume, vec3(vUv.x, vUv.y, 0.5 + 0.5 * vUv.x));
  fragColor = vec4(mix(a.rgb, b.rgb, 0.5), 1.0);
}`;

function tex3dArrayState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const program = glProgram(doc, node, TEX3D_VS, TEX3D_FS);
  const arrTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const volTex = glCreateObj(doc, node, OBJ.TEXTURE, 0);
  const vbo = glBuffer(doc, node);
  const aPos = attribLocation(doc, node, program, "aPos");
  const uArray = uniformLocation(doc, node, program, "uArray");
  const uVolume = uniformLocation(doc, node, program, "uVolume");
  const layerColors = [
    [240, 50, 40],
    [50, 220, 70],
    [50, 90, 240],
    [240, 220, 50],
    [220, 60, 220],
    [50, 220, 220],
    [240, 140, 40],
    [180, 180, 240],
  ];
  const arrData = new Uint8Array(32 * 32 * 8 * 4);
  for (let z = 0; z < 8; z++) {
    const c = layerColors[z];
    for (let y = 0; y < 32; y++) {
      for (let x = 0; x < 32; x++) {
        const o = ((z * 32 + y) * 32 + x) * 4;
        const m = ((x >> 2) + (y >> 2)) % 2 === 0 ? 1 : 0.7;
        arrData[o] = Math.round(c[0] * m);
        arrData[o + 1] = Math.round(c[1] * m);
        arrData[o + 2] = Math.round(c[2] * m);
        arrData[o + 3] = 255;
      }
    }
  }
  const volData = new Uint8Array(16 * 16 * 16 * 4);
  for (let z = 0; z < 16; z++) {
    for (let y = 0; y < 16; y++) {
      for (let x = 0; x < 16; x++) {
        const o = ((z * 16 + y) * 16 + x) * 4;
        volData[o] = Math.round((x / 15) * 255);
        volData[o + 1] = Math.round((y / 15) * 255);
        volData[o + 2] = Math.round((z / 15) * 255);
        volData[o + 3] = 255;
      }
    }
  }
  const quad = floatBytes([-1, -1, 1, -1, -1, 1, 1, -1, 1, 1, -1, 1]);
  execChecked(
    doc,
    node,
    cmdBuf()
      .viewport(0, 0, 800, 600)
      .disable(GL.DEPTH_TEST)
      .depthMask(false)
      .clearColor(0.02, 0.02, 0.04, 1)
      .useProgram(program)
      .bindBuffer(GL.ARRAY_BUFFER, vbo)
      .bufferData(GL.ARRAY_BUFFER, quad)
      .enableVertexAttribArray(aPos)
      .vertexAttribPointer(aPos, 2, GL.FLOAT, false, 8, 0)
      .activeTexture(GL.TEXTURE0)
      .bindTexture(GL.TEXTURE_2D_ARRAY, arrTex)
      .texParameteri(GL.TEXTURE_2D_ARRAY, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D_ARRAY, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_2D_ARRAY, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D_ARRAY, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_2D_ARRAY, GL.TEXTURE_WRAP_R, GL.CLAMP_TO_EDGE)
      .texImage3D(GL.TEXTURE_2D_ARRAY, 0, GL.RGBA8, [32, 32, 8], arrData, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .activeTexture(GL.TEXTURE1)
      .bindTexture(GL.TEXTURE_3D, volTex)
      .texParameteri(GL.TEXTURE_3D, GL.TEXTURE_MIN_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_3D, GL.TEXTURE_MAG_FILTER, GL.LINEAR)
      .texParameteri(GL.TEXTURE_3D, GL.TEXTURE_WRAP_S, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_3D, GL.TEXTURE_WRAP_T, GL.CLAMP_TO_EDGE)
      .texParameteri(GL.TEXTURE_3D, GL.TEXTURE_WRAP_R, GL.CLAMP_TO_EDGE)
      .texImage3D(GL.TEXTURE_3D, 0, GL.RGBA8, [16, 16, 16], volData, {
        format: GL.RGBA,
        type: GL.UNSIGNED_BYTE,
      })
      .uniform1iv(uArray, [0])
      .uniform1iv(uVolume, [1])
      .finish(),
  );
  const cmds = cmdBuf().clear(GL.COLOR_BUFFER_BIT).drawArrays(GL.TRIANGLES, 0, 6).finish();
  return glState("tex3d-array", doc, node, cmds, (d, n) => {
    const bg = pixel(d, n, 5, 5);
    const samples = [
      pixel(d, n, 100, 100),
      pixel(d, n, 400, 300),
      pixel(d, n, 700, 500),
      pixel(d, n, 650, 150),
    ];
    for (const p of samples) {
      check(p.length === 4 && p[3] === 255, "tex3d readPixels");
      check(!samePixel(p, bg), `tex3d matches background ${p.join(",")}`);
    }
    const unique = new Set(samples.map((p) => `${p[0]},${p[1]},${p[2]}`));
    check(unique.size >= 3, `tex3d flat ${Array.from(unique).join(" ")}`);
  });
}

const PBR_VS = `#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec2 aUv;
struct Light { vec3 pos; vec3 color; };
uniform Light uKeyLight;
uniform vec3 uLightPos[3];
uniform vec3 uLightColor[3];
uniform mat4 uModel;
uniform mat4 uViewProj;
uniform mat3 uNormalMatrix;
out vec3 vWorldPos;
out vec3 vNormal;
out vec2 vUv;
void main() {
  mat4 world = uModel;
  mat3 invModel = inverse(mat3(world));
  float det = determinant(mat3(world));
  vec3 n = normalize(uNormalMatrix * aNormal);
  if (det < 0.0) { n = -n; }
  vec3 p = (world * vec4(aPos, 1.0)).xyz + uKeyLight.pos * 0.0 + uKeyLight.color * 0.0;
  for (int i = 0; i < 3; i++) {
    p += normalize(uLightPos[i] - p) * 0.0 + uLightColor[i] * 0.0 + invModel[0] * 0.0;
  }
  vWorldPos = p;
  vNormal = n;
  vUv = aUv;
  gl_Position = uViewProj * vec4(p, 1.0);
}`;
const PBR_FS = `#version 300 es
precision highp float;
in vec3 vWorldPos;
in vec3 vNormal;
in vec2 vUv;
struct Material { vec3 albedo; float roughness; };
uniform Material uMaterial;
uniform vec3 uLightPos[3];
uniform vec3 uLightColor[3];
uniform sampler2D uAlbedo;
uniform sampler2D uNormalMap;
uniform sampler2D uRoughness;
uniform vec3 uEye;
out vec4 fragColor;
void main() {
  vec3 n = normalize(vNormal);
  vec3 texNormal = texture(uNormalMap, vUv).xyz * 2.0 - 1.0;
  n = normalize(n + texNormal * 0.1);
  vec4 albedo = texture(uAlbedo, vUv);
  float rough = texture(uRoughness, vUv).r;
  vec3 color = albedo.rgb * uMaterial.albedo * 0.05 + vec3(uMaterial.roughness * 0.0);
  for (int i = 0; i < 3; i++) {
    vec3 L = uLightPos[i] - vWorldPos;
    float d = length(L);
    vec3 l = L / d;
    float diff = max(dot(n, l), 0.0);
    vec3 V = normalize(uEye - vWorldPos);
    vec3 H = normalize(l + V);
    float spec = pow(max(dot(n, H), 0.0), mix(8.0, 128.0, 1.0 - rough));
    color += (albedo.rgb * diff + vec3(spec)) * uLightColor[i] / (1.0 + 0.1 * d * d);
  }
  fragColor = vec4(color, 1.0);
}`;

function shaderCompileState() {
  const { doc, node } = glDocument(800, 600, { webgl2: true });
  const state = {
    doc,
    node,
    ok: false,
    runs: 0,
    verify() {
      check(state.ok && state.runs > 0, "shader-compile did not link");
    },
  };
  return state;
}

function compilePbr(doc, node, state) {
  const vs = glCreateObj(doc, node, OBJ.SHADER, GL.VERTEX_SHADER);
  const fs = glCreateObj(doc, node, OBJ.SHADER, GL.FRAGMENT_SHADER);
  let program = 0;
  try {
    doc.webglShaderSource(node, vs, PBR_VS);
    doc.webglCompileShader(node, vs);
    const vsOk = doc.webglGetShaderParameter(node, vs, GL.COMPILE_STATUS);
    check(vsOk === 1, `compile vs: ${doc.webglGetShaderInfoLog(node, vs)}`);
    doc.webglShaderSource(node, fs, PBR_FS);
    doc.webglCompileShader(node, fs);
    const fsOk = doc.webglGetShaderParameter(node, fs, GL.COMPILE_STATUS);
    check(fsOk === 1, `compile fs: ${doc.webglGetShaderInfoLog(node, fs)}`);
    program = glCreateObj(doc, node, OBJ.PROGRAM, 0);
    doc.webglAttachShader(node, program, vs);
    doc.webglAttachShader(node, program, fs);
    doc.webglLinkProgram(node, program);
    const linkOk = doc.webglGetProgramParameter(node, program, GL.LINK_STATUS);
    check(linkOk === 1, `link: ${doc.webglGetProgramInfoLog(node, program)}`);
    state.ok = true;
  } finally {
    if (program) doc.webglDeleteObject(node, OBJ.PROGRAM, program);
    doc.webglDeleteObject(node, OBJ.SHADER, vs);
    doc.webglDeleteObject(node, OBJ.SHADER, fs);
  }
  state.runs += 1;
  return 1;
}

// APPEND_CASES

/** Registers the extended WebGL 1 & 2 benchmark suite.
 * @returns {void} */
export function registerWebglSuiteCases({ runWebgl }) {
  function execCase(name, setup, batch = 1, timing) {
    runWebgl(
      name,
      (state) => {
        state.rc = state.doc.webglExec(state.node, state.cmds);
        return state.rc;
      },
      setup,
      batch,
      timing,
    );
  }

  execCase("webgl.alpha-blend", alphaBlendState);
  execCase("webgl.aquarium-multidraw", aquariumState);
  execCase("webgl.bump-pbr", bumpPbrState);
  execCase("webgl.clip-frustum", clipFrustumState);
  execCase("webgl.cubemap-reflect", cubemapReflectState);
  execCase("webgl.dynamic-stream", dynamicStreamState);
  execCase("webgl.lines-points", linesPointsState);
  execCase("webgl.mandelbrot-loop", mandelbrotState);
  execCase("webgl.matcap", matcapState);
  execCase("webgl.mipmap-trilinear", mipmapTrilinearState);
  execCase("webgl.mrt-deferred", mrtDeferredState);
  execCase("webgl.npot-textured", npotTexturedState);
  execCase("webgl.procedural-noise", proceduralNoiseState);
  runWebgl(
    "webgl.readpixels",
    (state) => {
      const pixels = state.doc.webglReadPixels(
        state.node,
        0,
        0,
        800,
        600,
        GL.RGBA,
        GL.UNSIGNED_BYTE,
      );
      state.length = pixels.length;
      return pixels.length;
    },
    readpixelsState,
    2,
  );
  runWebgl(
    "webgl.shader-compile",
    (state) => compilePbr(state.doc, state.node, state),
    shaderCompileState,
    1,
    { batch: 1, warmup: 0 },
  );
  execCase("webgl.shadow-pcf", shadowPcfState);
  execCase("webgl.stencil-tile", stencilTileState);
  execCase("webgl.tex3d-array", tex3dArrayState);
}
