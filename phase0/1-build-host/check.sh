#!/bin/bash
# Experiment 1, in the container: a sample program builds, runs and is proved, and a program that calls libc links.
set -euo pipefail
grep -m1 -o -w avx2 /proc/cpuinfo
cp -r libc_call /tmp/
rm -rf /tmp/libc_call/target
cd /tmp
cargo-rattle new hello > /dev/null 2>&1
cd hello
cargo-rattle run 2> /dev/null
cargo-rattle prove --no-cache > /tmp/log 2>&1 || { cat /tmp/log; exit 1; }
grep 'Proved `hello`' /tmp/log
cd ../libc_call
cargo-rattle run 2> /tmp/log || { cat /tmp/log; exit 1; }
