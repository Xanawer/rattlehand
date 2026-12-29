#!/bin/bash
# Experiment 3, in the container: FreehandR's files build and pass their tests. With Freehand's source in
# /cache/freehand-src, their answers are compared with Freehand's own.
set -euo pipefail
cp -r . /tmp/p
cd /tmp/p
rm -rf target stand-ins/*/target
cargo-rattle test > /tmp/log 2>&1 || { cat /tmp/log; exit 1; }
grep '^test ' /tmp/log
grep -q '^test result: ok. 12 passed; 0 failed' /tmp/log
(cd stand-ins/sha2 && cargo-rattle test > /tmp/log 2>&1) || { cat /tmp/log; exit 1; }
cargo-rattle build > /tmp/log 2>&1 || { cat /tmp/log; exit 1; }
if [ -d /cache/freehand-src/freehand ]; then
  python3 -I tests/parity.py cases "${SEED:-1}" 20000 > /tmp/cases.txt
  target/debug/rattlehand_reuse_lines < /tmp/cases.txt > /tmp/answers.txt
  python3 -I tests/parity.py python /tmp/cases.txt /tmp/answers.txt /cache/freehand-src
else
  echo "NOT COMPARED with Freehand: run phase0.sh with FREEHAND_SRC"
fi
