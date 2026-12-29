#!/bin/sh
# Experiment 4, in the container: the proofs, from nothing, and tests of what the contracts say.
set -e
cp -r . /tmp/p
cd /tmp/p
cargo-rattle prove --no-cache > /tmp/log 2>&1 || { cat /tmp/log; exit 1; }
grep -E 'Proved|Proving the program' /tmp/log
target/prove/bin/rattlehand_core_check
echo "core_check ran, exit $?"
cargo-rattle build 2>&1 | grep -E -A9 '^error|Finished'
python3 -I tests/sse_parity.py target/debug/rattlehand_sse_lines 60000 "${SEED:-1}"
python3 -I tests/json_parity.py target/debug/rattlehand_json_lines 30000 "${SEED:-1}"
