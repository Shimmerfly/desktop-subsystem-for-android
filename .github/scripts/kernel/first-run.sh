#!/usr/bin/env bash
# Runs the kernel's first program (dsx/kernel/linux/tests/init.S) in guest processes of Windows, with all that
# it looks for: the folder of the host, the disks, the key, the host's program that answers and the one
# that loses a file. The job of the first programs and again.sh both run it by this, so that what goes
# wrong in the one can be looked for in the other. What the program said is in the file; whoever calls this
# looks at it (first-program.sh).
#
#   first-run.sh <kernel out> <the folder to make> <a copy of it to make> <file for what it says>
#     <folder of the built programs> [<archive of first files> [<seconds>]]
#
# DATA_KEY is the key of the data's disk, ECHO_PIPE the pipe that the host's program answers at, and
# PROCESSOR_TIME the file for what used the host's processors (cpu-use.ps1). GUEST_MEMORY is how many MiB the kernel
# has, 96 where nothing is said, and KERNEL_WORDS what is on its command line besides.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=$1
shared=$2
ended=$3
said=$4
built=$5
archive=${6:-$out/first.cpio}
seconds=${7:-120}

# A folder of the host with a file and a folder, which the program mounts.
mkdir -p "$shared/inner"
printf 'from the host\n' > "$shared/word.txt"
# And the disk it mounts, which the kernel finds in that folder.
cp "$out/disk.erofs" "$shared/"
# And one it writes, which is empty.
head -c 4194304 /dev/zero > "$shared/spare.img"
# And the ext4 of the guest's data, whose files hold their bytes in the folder "contents". A run in the
# container after this one finds what this one synced there.
cp "$out/data.img" "$shared/"
mkdir -p "$shared/contents"
# One of its files was being cut when an earlier kernel ended: its host file is longer.
cp "$out/data.cut" "$out/data.longer" "$out/data.broken" "$shared/"
bash "$here/first-program.sh" cut "$out" "$shared"
# The same once more, for a run that the host ends at once.
cp -r "$shared" "$ended"
powershell.exe -NoProfile -NonInteractive -File "$here/cpu-use.ps1" mark "$(cygpath -w "$PROCESSOR_TIME")" < /dev/null
status=0
# The program of the host also answers on the network, at an address that is not the guest's own.
export PEER_ADDRESS="$shared/peer.addr"
# The program reads a line from its console: the host process is given it on its own input, which it
# passes to the kernel, after the key of the data's disk. A file in the folder is lost while the program has
# it mapped.
printf '%sdsx\n' "$DATA_KEY" | "$here/timed.sh" "$seconds" "$built/examples/lose.exe" "$shared" "$built/examples/echo.exe" dsx.test.echo "$built/dsx-process-kernel.exe" --disk-key data --link "echo=$ECHO_PIPE" --folder "shared=$shared" --memory "${GUEST_MEMORY:-96}" --first-files "$archive" "$out/vmlinux" "hosted_disk=system=shared/disk.erofs hosted_disk_writable=spare=shared/spare.img hosted_disk_writable=data=shared/data.img${KERNEL_WORDS:+ $KERNEL_WORDS}" > "$said" 2>&1 || status=$?
echo "the host process ended with $status (124: it was still running after $seconds seconds)"
