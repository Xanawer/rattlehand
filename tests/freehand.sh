#!/bin/bash
# In the test container: runs Freehand's own tests with Rattlehand in place of the agent (see rattlehand_plugin.py).
# The six that are known to fail want Freehand's version, its Python file or a sign-in. Any other failure is an error.
# Usage: tests/freehand.sh FREEHAND [RATTLEHAND_TARGET]
set -uo pipefail
target=${2:-/tmp/target}; out=$(mktemp -d); export PYTHONDONTWRITEBYTECODE=1
cargo-rattle build --release --target-dir "$target" > "$out/build" 2>&1 || { tail -n 60 "$out/build"; exit 1; }
cp "$target/release/rattlehand" /tmp/rattlehand; export RATTLEHAND=/tmp/rattlehand
cp -r "$1" /tmp/freehand; export PYTHONPATH=/tmp/freehand/tests:/tmp/freehand/src:$PWD/tests; cd /tmp/freehand
modules="runtime providers transport cache_keepalive chat_images state_recovery compaction anthropic_images calltrace"
for m in $modules; do
  timeout 150 python3 -m pytest -q -p no:cacheprovider -p rattlehand_plugin -rf --tb=short --basetemp="/tmp/t_$m" \
    "tests/test_$m.py" > "$out/$m" 2>&1 &
done
wait
for m in $modules; do echo "$m: $(tail -n 1 "$out/$m")"; done
cat > "$out/known" <<'K'
tests/test_runtime.py::test_loop_runs_bash_then_finishes_and_carries_reasoning
tests/test_runtime.py::test_runner_propagates_failure_without_restart[1]
tests/test_runtime.py::test_runner_propagates_failure_without_restart[75]
tests/test_transport.py::test_401_refreshes_the_sign_in_once_and_retries
tests/test_transport.py::test_chatgpt_sign_in_forces_streaming_and_drops_rejected_fields
tests/test_transport.py::test_signed_out_run_stops_with_a_login_hint
K
for m in $modules; do
  grep -qE '^[0-9]+ (passed|failed|skipped)|^=* ?[0-9]+ (passed|failed|skipped)' "$out/$m" || { echo "$m didn't finish"; exit 1; }
done
(cd "$out" && grep -hE '^(FAILED|ERROR) ' $modules | cut -d' ' -f2 | LC_ALL=C sort > failed)
if LC_ALL=C diff <(LC_ALL=C sort "$out/known") "$out/failed"; then echo "only the six known failures"; else exit 1; fi
