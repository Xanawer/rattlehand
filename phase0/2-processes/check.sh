#!/bin/bash
# Experiment 2, in the container: processes, streaming and cancelling.
set -euo pipefail
cp -r .. /tmp/phase0
cd /tmp/phase0/2-processes
rm -rf target ../4-proof/target
cargo-rattle build > /tmp/log 2>&1 || { cat /tmp/log; exit 1; }
python3 -I tests/run.py target/debug/rattlehand_probe
