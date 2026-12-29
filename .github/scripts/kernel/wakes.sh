#!/usr/bin/env bash
# nfr4_threads_that_wake_each_other_go_on_where_they_were: runs a kernel whose first program has threads that
# sleep and wake each other in every order there is (dsx/kernel/linux/tests/wakes.c), and says how long a wake
# and its answer take. Once as it is, where a thread that sleeps may do so in its processor's place, and once
# where each processor sleeps itself (DSX_IDLE_CARRIED=off).
#
#   wakes.sh <kernel out> <file for what it says> <the kernel's program, after what limits its time>...
set -euo pipefail
# Git Bash on Windows makes a path of its own of what looks like one, and this one is the guest's.
export MSYS2_ARG_CONV_EXCL="rdinit="
out=$1
said=$2
shift 2

for carried in on off; do
  echo "processors that sleep are carried by the threads that do: $carried"
  status=0
  DSX_IDLE_CARRIED=$carried "$@" --orders --memory 96 --first-files "$out/first.cpio" "$out/vmlinux" "rdinit=/wakes" < /dev/null > "$said" 2>&1 || status=$?
  cat "$said"
  bash "$(dirname "$0")/stands-still.sh" "$said"
  echo "the kernel's program ended with $status (124: it was still running when its time was up)"
  if [ "$status" -ne 0 ] || ! grep -qaF "wakes: every thread went on where it was" "$said"; then
    echo "a thread that slept was not woken, or did not go on where it was" >&2
    exit 1
  fi
done
