#!/usr/bin/env bash
# x_nfr7_pages_that_programs_have_mapped_stay_theirs_as_files_are_dropped: runs a kernel whose first program has many
# programs map a file, write, move memory, fork and end, while the kernel is told again and again that the host's
# memory is short (dsx/kernel/linux/tests/shortage.c). None of the host's memory is filled for it.
#
#   shortage.sh <kernel out> <folder to make> <ms from one shortage to the next> <what the kernel does then>
#     <the kernel's program, after what limits its time>...
#
# The kernel is built with CONFIG_HOSTED_TEST_SHORTAGE, whose words for what it does are in
# arch/hosted/mm/shortage.c: `files,walks,round` is what every kernel does. DATA_KEY is the key of the data's disk.
set -euo pipefail
# Git Bash on Windows makes a path of its own of what looks like one, and this one is the guest's.
export MSYS2_ARG_CONV_EXCL="rdinit="
out=$1
shared=$2
between=$3
does=$4
shift 4

rm -rf "$shared"
mkdir -p "$shared/contents"
cp "$out/disk.erofs" "$out/data.img" "$shared/"
head -c 4194304 /dev/zero > "$shared/spare.img"
status=0
printf '%s' "$DATA_KEY" | "$@" --orders --disk-key data --folder "shared=$shared" --memory 2048 --first-files "$out/first.cpio" "$out/vmlinux" "rdinit=/shortage hosted_shortage_again=$between hosted_shortage_test=$does hosted_disk=system=shared/disk.erofs hosted_disk_writable=spare=shared/spare.img hosted_disk_writable=data=shared/data.img" > "$shared.txt" 2>&1 || status=$?
grep -aE "shortage: |BUG: |Kernel panic|corruption|touched memory it may not" "$shared.txt" | grep -av "of files not used lately\|, 0 of " | head -n 60 || true
told=$(grep -ac "hosted_shortage: the host's memory is short" "$shared.txt" || true)
dropped=$(sed -n 's/.*the host.s memory is short: dropped \([0-9]*\) kB.*/\1/p' "$shared.txt" | awk '{ all += $1 } END { print int(all / 1024) }')
wrong=$(grep -acE "BUG: |corruption" "$shared.txt" || true)
result="$does every $between ms: told $told times of a shortage, $dropped MiB of files dropped, $wrong lines of what is wrong, ended with $status (124: it was still running when its time was up)"
echo "$result"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  echo "$result  " >> "$GITHUB_STEP_SUMMARY"
fi
if [ "$status" -ne 0 ] || [ "$wrong" -ne 0 ] || [ "$told" -eq 0 ] ||
  ! grep -qaF "shortage: every page was as it should be" "$shared.txt"; then
  echo "== the end of what it said"
  tail -n 120 "$shared.txt"
  echo "a page was not as it should be, or the run did not come to its end" >&2
  exit 1
fi
bash "$(dirname "$0")/stands-still.sh" "$shared.txt"
