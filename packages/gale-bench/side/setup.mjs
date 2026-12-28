// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What the comparison runs on: Node for the V8 to look at, and QEMU in a Docker image. Both are
// fetched once into CACHE, outside of the repository.

import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

// The first line is production's V8. To move on, put a line in front of it: a build of Node for
// linux-x64 from https://nodejs.org/download/v8-canary/index.json and the checksum of its .tar.xz.
export const V8_VERSIONS = {
  "16.0.141": [
    "v28.0.0-v8-canary20261201ff45797cbc",
    "110321753f24d06f92ca9eaba3dc4a8dd989edec2ecf01aabedaa985f578b4c4",
  ],
  "14.6.202": ["v26.14.0", "9d71dc178e15eb59247e7acfc863b1ad501d0c8feffbec81ff775d43cfb0e8f1"],
};
const QEMU = ["11.1.4", "2ec793f6eb71425797906837e05f7539df2ba580810d5bcfcbb06f2dc9b07458"];

export const CACHE = path.join(
  process.env.XDG_CACHE_HOME ?? path.join(os.homedir(), ".cache"),
  "kitesurf-gale-side",
);
// V8 describes its code at length, and Docker keeps what was deleted for a while.
const MIN_FREE_GB = Number(process.env.MIN_FREE_GB ?? 13);
const linux = fileURLToPath(new URL("linux/", import.meta.url));

/** Something that this machine lacks. */
export class MissingError extends Error {}

const say = (text) => console.error(text);

/** Makes the folder for all that is fetched. @returns {void} */
export function checkDisk() {
  fs.mkdirSync(CACHE, { recursive: true });
  const { bavail, bsize } = fs.statfsSync(CACHE);
  const free = (bavail * bsize) / 2 ** 30;
  if (free < MIN_FREE_GB) {
    throw new MissingError(
      `only ${free.toFixed(1)} GB of disk are free, MIN_FREE_GB is ${MIN_FREE_GB}`,
    );
  }
}

async function download(url, sha256, file) {
  if (fs.existsSync(file)) return;
  say(`fetching ${url}`);
  const answer = await fetch(url);
  if (!answer.ok) throw new Error(`${url} answers ${answer.status}`);
  const bytes = Buffer.from(await answer.arrayBuffer());
  const found = createHash("sha256").update(bytes).digest("hex");
  if (found !== sha256) throw new Error(`${url} has the checksum ${found}, not ${sha256}`);
  // Several runs can fetch at the same time, and none must see half a file.
  const part = `${file}.${process.pid}`;
  fs.writeFileSync(part, bytes);
  fs.renameSync(part, file);
}

function run(command, args, options) {
  const { status, error } = spawnSync(command, args, { stdio: ["ignore", 2, 2], ...options });
  if (status !== 0) throw new Error(`${command} ${args[0]} failed: ${error ?? status}`);
}

/** The folder of a `node` with the V8 `wanted`, by its first digits. @returns {Promise<string>} */
export async function fetchNode(wanted = "") {
  const version = Object.keys(V8_VERSIONS).find((name) => name.startsWith(wanted));
  if (!version) {
    throw new MissingError(`no V8 ${wanted}: setup.mjs has ${Object.keys(V8_VERSIONS).join(", ")}`);
  }
  const [node, sha256] = V8_VERSIONS[version];
  const folder = path.join(CACHE, node);
  if (fs.existsSync(path.join(folder, "node"))) return folder;
  const name = `node-${node}-linux-x64`;
  const kind = node.includes("-v8-canary") ? "v8-canary" : "release";
  const archive = path.join(CACHE, `${name}.tar.xz`);
  await download(`https://nodejs.org/download/${kind}/${node}/${name}.tar.xz`, sha256, archive);
  const unpacked = `${folder}.${process.pid}`;
  fs.mkdirSync(unpacked);
  run("tar", ["-xJf", archive, "-C", unpacked, "--strip-components=2", `${name}/bin/node`]);
  if (!fs.existsSync(folder)) fs.renameSync(unpacked, folder);
  fs.rmSync(archive, { force: true });
  return folder;
}

/** Builds the image with QEMU and the plugin when it is not there. @returns {Promise<string>} */
export async function buildImage() {
  const docker = spawnSync("docker", ["version", "--format", "{{.Server.Version}}"]);
  if (docker.error) throw new MissingError("this needs Docker, and there is no command `docker`");
  if (docker.status !== 0) throw new MissingError(`Docker does not run: ${docker.stderr}`.trim());
  const [version, sha256] = QEMU;
  const files = ["Dockerfile", "blocks.c"].map((name) => path.join(linux, name));
  const hash = createHash("sha256").update(version);
  for (const file of files) hash.update(fs.readFileSync(file));
  const image = `kitesurf-gale-side:${hash.digest("hex").slice(0, 12)}`;
  if (spawnSync("docker", ["image", "inspect", image]).status === 0) return image;
  const context = fs.mkdtempSync(path.join(CACHE, "image-"));
  await download(
    `https://download.qemu.org/qemu-${version}.tar.xz`,
    sha256,
    path.join(context, "qemu.tar.xz"),
  );
  for (const file of files) fs.copyFileSync(file, path.join(context, path.basename(file)));
  say("building QEMU, which takes a few minutes and happens once");
  run("docker", ["build", "--tag", image, context]);
  fs.rmSync(context, { recursive: true });
  return image;
}

// ---- running ----

const QEMU_COMMAND = ["qemu-x86_64", "-cpu", "EPYC-Milan"];
// The first is needed because QEMU cannot move V8's built-ins next to the code it compiles.
const NODE_FLAGS = [
  "--no-short-builtin-calls",
  "--no-freeze-flags-after-init",
  "--no-warnings",
  "--no-flush-liftoff-code",
  "--disable-wasm-trap-handler",
  "--stack-size=3900",
];
const STEPS = 4_000_000;

const startedHere = () => `kitesurf-gale-side=${process.pid}`;

// The container sees `folder` as /work. What the program prints goes to `argument`.out, and what
// the plugin counts to `blocks`.

/** Runs one of the programs in `linux/`. @returns {Promise<void>} */
export function runInLinux({ image, node, folder, flags, program, argument, blocks }) {
  checkDisk();
  const plugin = `/usr/local/lib/blocks.so,out=/work/${blocks},max=${STEPS}`;
  const command = [
    ...QEMU_COMMAND,
    ...(blocks ? ["-plugin", plugin] : []),
    "/node/node",
    ...NODE_FLAGS,
    ...flags,
    `/work/bench/side/linux/${program}`,
    `/work/${argument}`,
  ];
  const args = [
    ...["run", "--rm", "--init", "--label", startedHere(), "--shm-size=3g"],
    ...["--user", `${process.getuid()}:${process.getgid()}`],
    ...["-v", `${node}:/node:ro`, "-v", `${folder}:/work`, "-w", "/work", image],
    ...["sh", "-c", `"$@" > /work/${argument}.out 2>&1`, "sh", ...command],
  ];
  return new Promise((resolve, reject) => {
    const container = spawn("docker", args, { stdio: ["ignore", "ignore", "pipe"] });
    let said = "";
    container.stderr.on("data", (text) => (said += text));
    container.on("error", reject);
    container.on("close", (status) => {
      if (status === 0) resolve();
      else
        reject(new Error(`${program} failed (${status}): ${said}${lastLines(folder, argument)}`));
    });
  });
}

function lastLines(folder, argument) {
  const file = path.join(folder, `${argument}.out`);
  if (!fs.existsSync(file)) return "";
  const lines = fs.readFileSync(file, "latin1").slice(-20_000).split("\n");
  return lines.slice(-8).join("\n");
}

/** Stops the containers of this process. @returns {void} */
export function stopContainers() {
  const filter = `label=${startedHere()}`;
  const { stdout } = spawnSync("docker", ["ps", "--quiet", "--filter", filter], {
    encoding: "utf8",
  });
  const running = stdout?.split("\n").filter(Boolean) ?? [];
  if (running.length) spawnSync("docker", ["kill", ...running]);
}

/** A folder for this process's files. Those of processes that were killed go. @returns {string} */
export function makeWorkFolder() {
  checkDisk();
  const runs = path.join(CACHE, "runs");
  fs.mkdirSync(runs, { recursive: true });
  for (const name of fs.readdirSync(runs)) {
    if (!isRunning(Number(name.split("-")[0]))) removeFolder(path.join(runs, name));
  }
  const folder = fs.mkdtempSync(path.join(runs, `${process.pid}-`));
  // Containers do not see the repository, and links into it, as Bazel makes them, lead nowhere.
  const programs = ["side/linux/measure.mjs", "side/linux/graphs.mjs", "lib/engine.mjs"];
  for (const program of programs) {
    const to = path.join(folder, "bench", program);
    fs.mkdirSync(path.dirname(to), { recursive: true });
    fs.copyFileSync(fileURLToPath(new URL(`../${program}`, import.meta.url)), to);
  }
  return folder;
}

function isRunning(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    return error.code === "EPERM";
  }
}

/** Empties files first: Docker's virtual machine can keep deleted ones. @returns {void} */
export function removeFolder(folder) {
  if (!fs.existsSync(folder)) return;
  for (const entry of fs.readdirSync(folder, { recursive: true, withFileTypes: true })) {
    if (!entry.isFile()) continue;
    const file = path.join(entry.parentPath, entry.name);
    // Copies of what Bazel built are read-only.
    fs.chmodSync(file, 0o600);
    fs.truncateSync(file);
  }
  fs.rmSync(folder, { recursive: true });
}
