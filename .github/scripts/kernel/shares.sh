#!/usr/bin/env bash
# x_nfr5_the_share_of_programs_that_run_is_changed: runs a kernel whose first program changes how much of the
# processors a cgroup may have, thousands of times, while its programs compute (dsx/kernel/linux/tests/shares.c).
#
#   shares.sh <kernel out> <file for what it says> <the kernel's program, after what limits its time>...
#
# The kernel has PROCESSORS processors, 4 if nothing is said, as a small computer has. When a change does not end the
# kernel says what each processor's thread of the host is at, and this shows it.
set -euo pipefail
# Git Bash on Windows makes a path of its own of what looks like one, and this one is the guest's.
export MSYS2_ARG_CONV_EXCL="rdinit="
out=$1
said=$2
shift 2

status=0
"$@" --orders --memory 256 --first-files "$out/first.cpio" "$out/vmlinux" "rdinit=/shares maxcpus=${PROCESSORS:-4} rcupdate.rcu_cpu_stall_timeout=8 sysrq_always_enabled" < /dev/null > "$said" 2>&1 || status=$?
echo "the kernel's program ended with $status (124: it was still running when its time was up)"
grep -a "^shares: \|shares: " "$said" || true
if [ "$status" -ne 0 ] || ! grep -qaF "shares: every change ended, and every program went on" "$said"; then
  grep -a "on the host\|hosted: processor \|rcu: \|kernel's code: " "$said" | head -n 200 >&2 || true
  echo "a change of a cgroup's share did not end, or a program did not go on: all of it is in $said" >&2
  exit 1
fi
bash "$(dirname "$0")/stands-still.sh" "$said"
