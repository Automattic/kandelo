#!/usr/bin/env bash
# Run a command, killing it if free space on the volume holding $PWD drops
# below DISK_GUARD_GIB (default 8). The disk is shared with other worktrees.
set -u
min_kib=$(( ${DISK_GUARD_GIB:-8} * 1048576 ))
"$@" &
child=$!
while kill -0 "$child" 2>/dev/null; do
  free=$(df -k . | tail -1 | awk '{print $4}')
  if [ "$free" -lt "$min_kib" ]; then
    echo "disk-guard: only $((free / 1048576)) GiB free; stopping $*" >&2
    pkill -TERM -P "$child" 2>/dev/null; kill -TERM "$child" 2>/dev/null
    wait "$child"; exit 99
  fi
  sleep 10
done
wait "$child"
