#!/bin/sh
# Experiment 3, in the container: FreehandR's files build and pass their tests. With Freehand's source in
# /cache/freehand-src, their answers are compared with Freehand's own.
set -e
cp -r . /tmp/p
cd /tmp/p
cargo-rattle test 2>&1 | grep -E '^test |^error|panicked'
cargo-rattle build 2>&1 | grep -E -A9 '^error|Finished'
if [ -d /cache/freehand-src/freehand ]; then
  python3 -I tests/parity.py cases "${SEED:-1}" 20000 > /tmp/cases.txt
  target/debug/rattlehand_reuse_lines < /tmp/cases.txt > /tmp/answers.txt
  python3 -I tests/parity.py python /tmp/cases.txt /tmp/answers.txt /cache/freehand-src
else
  echo "not compared with Freehand: its source isn't there"
fi
