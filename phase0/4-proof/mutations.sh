#!/bin/bash
# Experiment 4, in the container: every function with a contract, broken on purpose, is refused.
set -euo pipefail
cp -r . /tmp/p
cd /tmp/p
rm -rf target
python3 -I tests/mutations.py 3
