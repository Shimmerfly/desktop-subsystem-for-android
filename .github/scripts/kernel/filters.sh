#!/usr/bin/env bash
# x_nfr5_code_that_the_kernel_makes_is_interrupted_anywhere_with_each_kind_of_branches: runs a kernel whose
# programs' calls go through many filters while their processors are interrupted (dsx/kernel/linux/tests/filters.c).
# Once as this processor needs it, and once with each kind of branches that another one needs (DSX_BRANCHES). A kind
# that would take something from this processor is not used, and is said to be left out.
#
#   filters.sh <kernel out> <file for what it says> <the kernel's program, after what limits its time>...
set -euo pipefail
# Git Bash on Windows makes a path of its own of what looks like one, and this one is the guest's.
export MSYS2_ARG_CONV_EXCL="rdinit="
out=$1
said=$2
shift 2

for kind in own 1 2 3; do
  echo "the kernel's branches: $kind"
  status=0
  DSX_BRANCHES=$kind "$@" --orders --memory 128 --first-files "$out/first.cpio" "$out/vmlinux" "rdinit=/filters" < /dev/null > "$said" 2>&1 || status=$?
  cat "$said"
  bash "$(dirname "$0")/stands-still.sh" "$said"
  echo "the kernel's program ended with $status (124: it was still running when its time was up)"
  if [ "$kind" != own ] && ! grep -qaF "the kernel branches as on another processor" "$said"; then
    echo "left out: this processor keeps its own kind in place of $kind"
  fi
  if [ "$status" -ne 0 ] || ! grep -qaF "filters: every call had its answer" "$said"; then
    echo "a call through filters did not have its answer, with the kernel's branches of kind $kind" >&2
    exit 1
  fi
done
