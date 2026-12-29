#!/bin/sh
# Experiment 1, in the container: a sample program builds, runs and is proved, and a program that calls libc links.
set -e
grep -m1 -o -w avx2 /proc/cpuinfo
cp -r libc_call /tmp/
cd /tmp
cargo-rattle new hello > /dev/null 2>&1
cd hello
cargo-rattle run 2> /dev/null
cargo-rattle prove --no-cache 2>&1 | grep -E 'Proved|error'
cd ../libc_call
cargo-rattle run 2> /dev/null
