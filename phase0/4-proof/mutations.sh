#!/bin/sh
# Experiment 4, in the container: every proved function, broken on purpose, is refused.
set -e
cp -r . /tmp/p
cd /tmp/p
python3 -I tests/mutations.py 3
