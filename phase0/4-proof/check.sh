#!/bin/bash
# Experiment 4, in the container: the proofs, from nothing, and tests of what the contracts say.
set -euo pipefail
cp -r . /tmp/p
cd /tmp/p
rm -rf target
cargo-rattle prove --no-cache > /tmp/log 2>&1 || { cat /tmp/log; exit 1; }
grep 'Proving the program `rattlehand_core_check` as a whole' /tmp/log
grep 'Proved `rattlehand_sse`, `rattlehand_json`, `rattlehand_core_check`' /tmp/log
target/prove/bin/rattlehand_core_check
echo "core_check ran and found the text it expects"
cargo-rattle build > /tmp/log 2>&1 || { cat /tmp/log; exit 1; }
python3 -I tests/sse_parity.py target/debug/rattlehand_sse_lines 60000 "${SEED:-1}"
python3 -I tests/json_parity.py target/debug/rattlehand_json_lines 30000 "${SEED:-1}"
