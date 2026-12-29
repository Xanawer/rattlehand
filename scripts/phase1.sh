#!/usr/bin/env bash
# Runs the checks of phase 1 in containers on the build host (see box.sh). The exit status is 0 only if all pass.
#
#   RATTLEHAND_HOST=user@host FREEHAND=DIR scripts/phase1.sh [proofs] [mutations] [tests] [freehand]
#
# FREEHAND is a checkout of microsoft/FreeHand at 455669e5 (version 0.2.1). Only `tests` and `freehand` need it.
# proofs and mutations run at the same time; the other two run alone, since they measure what happens in time.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
host=${RATTLEHAND_HOST:?set RATTLEHAND_HOST to an ssh destination}
wanted=" ${*:-proofs mutations tests freehand} "
if [[ $wanted == *" tests "* || $wanted == *" freehand "* ]]; then
  rsync -a --delete --chown=10001:10001 --exclude=.git "${FREEHAND:?set FREEHAND to a checkout of Freehand 0.2.1}/" \
    "$host:/var/lib/rattlehand/cache/freehand-pin/"
fi
"$here/box.sh" sync
out=$(mktemp -d); trap 'rm -r "$out"' EXIT; status=0
report() { [ "$2" = 0 ] || status=1; echo "=== $1: exit $2"; cat "$out/$1"; }
start() {  # NAME IMAGE CPUS COMMAND, which runs in a copy of the checkout
  BOX_IMAGE=$2 BOX_CPUS=$3 "$here/box.sh" run . bash -c "cp -r . /tmp/c && cd /tmp/c && $4" > "$out/$1" 2>&1
}
pids=(); names=()
if [[ $wanted == *" proofs "* ]]; then start proofs build 2 "bash tests/proofs.sh" & pids+=($!); names+=(proofs); fi
if [[ $wanted == *" mutations "* ]]; then
  start mutations build 4 "python3 -I tests/mutations.py 4" & pids+=($!); names+=(mutations)
fi
for i in "${!pids[@]}"; do code=0; wait "${pids[$i]}" || code=$?; report "${names[$i]}" "$code"; done
for name in tests freehand; do
  [[ $wanted == *" $name "* ]] || continue
  script=$([ "$name" = tests ] && echo check || echo freehand); code=0
  start "$name" test 6 "bash tests/$script.sh /cache/freehand-pin" || code=$?
  report "$name" "$code"
done
exit $status
