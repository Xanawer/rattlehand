#!/bin/bash
# In the test container: builds the program and runs the tests that compare it with Freehand and kill it, all at once.
# Usage: tests/check.sh FREEHAND [RATTLEHAND_TARGET]   FREEHAND is a checkout of microsoft/FreeHand at 0.2.1.
set -uo pipefail
freehand=$1; target=${2:-/tmp/target}; out=$(mktemp -d); export PYTHONDONTWRITEBYTECODE=1
cargo-rattle build --release --target-dir "$target" > "$out/build" 2>&1 || { tail -n 60 "$out/build"; exit 1; }
bin=$target/release; echo "built in ${SECONDS}s"; rm "$out/build"
pids=(); names=()
run() { local name=$1; shift; timeout 400 "$@" > "$out/$name" 2>&1 & pids+=($!); names+=("$name"); }
run parity-1 python3 -B tests/provider_parity.py "$bin/rattlehand_cases" "$freehand" "${CASES:-1500}" 1
run parity-2 python3 -B tests/provider_parity.py "$bin/rattlehand_cases" "$freehand" "${CASES:-1500}" 2
run json python3 -I tests/json_parity.py "$bin/rattlehand_json_lines" 30000 4
run crash python3 tests/crash.py "$bin/rattlehand" "$freehand" 60 "${SEED:-$RANDOM}"
run oracle python3 tests/oracle.py "$bin/rattlehand" "$freehand" -j 10
status=0
for i in "${!pids[@]}"; do
  code=0; wait "${pids[$i]}" || code=$?
  [ "$code" = 0 ] || status=1
  echo "=== ${names[$i]}: exit $code"; tail -n 14 "$out/${names[$i]}"
done
exit $status
