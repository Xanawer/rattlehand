#!/usr/bin/env bash
# Runs the four experiments of phase 0 at the same time, in a container each, and prints what each one said.
# The exit status is 0 only if all pass. RATTLEHAND_HOST names the build host, as in box.sh.
#
# FREEHAND_SRC=DIR (the `src` folder of microsoft/FreeHand at 455669e5) lets experiment 3 compare with the original.
# Without it, that comparison is left out, and the output says so.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
"$here/box.sh" sync
if [ -n "${FREEHAND_SRC:-}" ]; then
  rsync -a --delete --chown=10001:10001 "$FREEHAND_SRC/" "$RATTLEHAND_HOST:/var/lib/rattlehand/cache/freehand-src/"
fi
out=$(mktemp -d); names=(); pids=()
check() {  # NAME CPUS MEMORY FOLDER SCRIPT
  BOX_CPUS=$2 BOX_MEMORY=$3 BOX_SECONDS=500 "$here/box.sh" run "phase0/$4" bash "$5" > "$out/$1" 2>&1 & pids+=($!); names+=("$1")
}
check 1-build-host 1 3g 1-build-host check.sh
check 2-processes 1 2g 2-processes check.sh
check 3-reuse 1 3g 3-reuse check.sh
check 4-proof 1.5 6g 4-proof check.sh
check 4-mutations 2.5 7g 4-proof mutations.sh
status=0
for i in "${!pids[@]}"; do
  code=0; wait "${pids[$i]}" || code=$?
  [ "$code" = 0 ] || status=1
  echo "=== ${names[$i]}: exit $code"; cat "$out/${names[$i]}"
done
rm -r "$out"
exit $status
