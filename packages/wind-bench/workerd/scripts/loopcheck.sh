#!/usr/bin/env bash
# loopcheck.sh ENGINE: checks V8 TurboFan dispatch code for run_u32
# and fails with exit 1 if V8 spills pc onto the stack in the header.
set -euo pipefail
dir="$(cd -- "$(dirname -- "$0")" && pwd)"
exec node "$dir/loopcheck.mjs" "$@"
