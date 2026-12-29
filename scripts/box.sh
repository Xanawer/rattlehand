#!/usr/bin/env bash
# Runs a command in the build container on a remote x86-64 Linux host, on a copy of this checkout.
#
#   RATTLEHAND_HOST=user@host scripts/box.sh setup               build the images (once)
#   RATTLEHAND_HOST=user@host scripts/box.sh sync                copy the checkout there
#   RATTLEHAND_HOST=user@host scripts/box.sh run DIR COMMAND..   run COMMAND in DIR of the copy
#
# The toolchain is an unaudited preview, so it only ever runs in this container: no network, no capabilities, a user
# that is nobody on the host, and limits on memory, processors and processes (BOX_MEMORY, BOX_CPUS, BOX_SECONDS).
#
# It leaves out `--security-opt=no-new-privileges`: with it, Ubuntu's AppArmor profile for containers refuses signals
# between the container's own processes, so nothing in it can `kill`. The image has no setuid file instead.
set -euo pipefail
host=${RATTLEHAND_HOST:?set RATTLEHAND_HOST to an ssh destination}
# rattlehand-test has Python packages too, for the comparisons with Freehand.
image=localhost/rattlehand-${BOX_IMAGE:-build}:preview4
base=/var/lib/rattlehand
here=$(cd "$(dirname "$0")/.." && pwd)
case ${1:?setup, sync or run} in
  setup)
    ssh "$host" "install -d -o 10001 -g 10001 $base $base/work $base/cache && install -d $base/image"
    rsync -a "$here/container/" "$host:$base/image/"
    ssh "$host" "podman build --network=host -q -t localhost/rattlehand-build:preview4 $base/image && \
      podman build --network=host -q -t localhost/rattlehand-test:preview4 $base/image/test"
    ;;
  sync)
    rsync -a --delete --chown=10001:10001 --exclude=.git --exclude=target "$here/" "$host:$base/work/"
    ;;
  run)
    dir=${2:?a folder of the checkout}; shift 2
    quoted=$(printf '%q ' "$@")
    exec ssh "$host" "timeout -k 5 ${BOX_SECONDS:-900} podman run --rm --network=none --init --cap-drop=all \
      --user 10001:10001 --memory=${BOX_MEMORY:-10g} --cpus=${BOX_CPUS:-4} \
      --pids-limit=512 -e HOME=/cache -e ANTT_CACHE_DIR=/cache/antt -e LANG=C.UTF-8 \
      -v $base/work:/work -v $base/cache:/cache -w /work/$(printf %q "$dir") $image $quoted"
    ;;
  *) echo "unknown command $1" >&2; exit 2 ;;
esac
