# Copyright (c) 2026 Cloudflare, Inc.
# Licensed under the Apache 2.0 license: https://opensource.org/licenses/Apache-2.0

from contextlib import ExitStack
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tarfile
import tempfile
import zipfile
import zlib

RUN_TIMEOUT_SECONDS = 240
STDERR_TAIL_LINES = 20


def split(revision, archive, shared, *shards):
    prefix = f"test262-{revision}/"
    with ExitStack() as stack:
        support = stack.enter_context(zipfile.ZipFile(shared, "w"))
        outputs = [stack.enter_context(zipfile.ZipFile(p, "w")) for p in shards]
        with tarfile.open(archive, "r|gz") as source:
            for entry in source:
                if not entry.isfile():
                    continue
                if not entry.name.startswith(prefix):
                    raise ValueError(f"Test262 archive does not match pin {revision}")
                name = entry.name[len(prefix):]
                if not name.startswith(("harness/", "test/")):
                    continue
                # Modules import sibling tests as well as fixtures. Keep directories
                # together and give every shard the harness and non-test files.
                dest = support
                if (
                    name.startswith("test/")
                    and name.endswith(".js")
                    and not name.endswith("FIXTURE.js")
                ):
                    directory = name.rpartition("/")[0].encode()
                    dest = outputs[zlib.crc32(directory) % len(outputs)]
                dest.writestr(
                    zipfile.ZipInfo(name), source.extractfile(entry).read(), zipfile.ZIP_DEFLATED
                )


def results(suite, prefix=""):
    prefix += suite["n"] + "/"
    for case in suite.get("t", []):
        yield prefix + case["n"] + ".js", case["r"]
    for child in suite.get("s", []):
        yield from results(child, prefix)


def stderr_tail(stderr):
    if isinstance(stderr, bytes):
        stderr = stderr.decode(errors="replace")
    lines = (stderr or "").splitlines()
    return "\n".join(lines[-STDERR_TAIL_LINES:]) or "(no stderr)"


def run(revision, runner, shared, shard, output):
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        with zipfile.ZipFile(shared) as support, zipfile.ZipFile(shard) as tests:
            support.extractall(root)
            tests.extractall(root)
            names = set(tests.namelist())

        report = root / "report"
        argv = [
            os.path.abspath(runner), "run", "--test262-path", str(root),
            "--output", str(report),
        ]
        try:
            completed = subprocess.run(
                argv,
                cwd=tmp,
                env={"TZ": "UTC", "HOME": tmp},
                stdout=subprocess.DEVNULL,
                stderr=subprocess.PIPE,
                text=True,
                timeout=RUN_TIMEOUT_SECONDS,
            )
        except subprocess.TimeoutExpired as error:
            tail = stderr_tail(error.stderr)
            raise RuntimeError(
                f"Test262 shard {shard} timed out after {RUN_TIMEOUT_SECONDS}s\n{tail}"
            ) from error
        tail = stderr_tail(completed.stderr)
        if completed.returncode != 0:
            code = completed.returncode
            if code < 0:
                try:
                    reason = f"killed by signal {signal.Signals(-code).name}"
                except ValueError:
                    reason = f"killed by signal {-code}"
            else:
                reason = f"exited with status {code}"
            raise RuntimeError(f"Test262 shard {shard} {reason}\n{tail}")
        report_file = report / "latest.json"
        if not report_file.exists():
            raise RuntimeError(f"Test262 shard {shard} wrote no report\n{tail}")
        suite = json.loads(report_file.read_text())["r"]
        cases = dict(results(suite))
        panics = sorted(name for name, status in cases.items() if status not in "OFI")
        if panics:
            raise RuntimeError(
                f"Test262 shard {shard} reported {len(panics)} panic(s), first: {panics[0]}\n{tail}"
            )
        if not names or cases.keys() != names or len(cases) != suite["a"]["t"]:
            raise ValueError(f"Incomplete Test262 results for {shard}: {names ^ cases.keys()}")
        Path(output).write_text(json.dumps(cases, sort_keys=True))


if __name__ == "__main__":
    command, revision, *args = sys.argv[1:]
    if command == "split":
        split(revision, *args)
    elif command == "run":
        run(revision, *args)
    else:
        sys.exit(f"Unknown Test262 command: {command}")
