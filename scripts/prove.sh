#!/usr/bin/env bash
# Proves the package in each DIR, in a container each and at the same time, on copies, so that no two runs share a
# target folder. LINES_MAX (default 90) bounds what each prints. The exit status is 0 only if every package is proved.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
"$here/box.sh" sync
out=$(mktemp -d); pids=()
for dir in "$@"; do
  "$here/box.sh" run . sh -c "cp -r . /tmp/p && cd '/tmp/p/$dir' && cargo-rattle prove --no-cache" > "$out/${dir//\//_}" 2>&1 & pids+=($!)
done
status=0; i=0
for dir in "$@"; do
  code=0; wait "${pids[$i]}" || code=$?; i=$((i + 1))
  [ "$code" = 0 ] || status=1
  echo "=== $dir: exit $code"; head -n "${LINES_MAX:-90}" "$out/${dir//\//_}"
done
exit $status
