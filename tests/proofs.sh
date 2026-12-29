#!/bin/bash
# In the build container: proves the whole core from nothing, as one program, and runs the program that was proved.
set -euo pipefail
cp -r . /tmp/p; cd /tmp/p/core_check
cargo-rattle prove --no-cache > /tmp/log 2>&1 || { head -n 200 /tmp/log; exit 1; }
grep 'Proved `' /tmp/log
target/prove/bin/rattlehand_core_check
echo "the proved program ran and gave the right answers"
