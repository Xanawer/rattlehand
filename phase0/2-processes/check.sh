#!/bin/sh
# Experiment 2, in the container: processes, streaming and cancelling.
set -e
cp -r .. /tmp/phase0
cd /tmp/phase0/2-processes
cargo-rattle build 2>&1 | grep -E -A9 '^error|Finished'
python3 -I tests/run.py target/debug/rattlehand_probe
