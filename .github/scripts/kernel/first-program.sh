#!/usr/bin/env bash
# What a run of the kernel's first program (dsx/kernel/linux/tests/init.S and init_arm64.S) has to
# have said in its output, whatever the host and the processor. The jobs of each host run this one
# list, so that no host is asked for less than another.
#
#   first-program.sh first <output> <shared folder>: a whole run, and what it left in the folder
#   first-program.sh again <output> <shared folder>: the run after one that the host ended at once,
#     whose kernel was told to let the data's disk grow (hosted_disk_grows)
#   first-program.sh inside <output>: a run in the host's container, on the folder of the first
#   first-program.sh signals <output>: of a run on a host whose programs have the kernel's code in their
#     compartments, that a program's own signals stay there
#
# and what a kernel that the host ends leaves, before `first` and before `again`:
#
#   first-program.sh cut <kernel out> <shared folder>: makes the host file of a file of the data that
#     a crash left on the ext4's list as it was being cut (dsx/kernel/linux/tests/disk.sh), and of
#     one that ext4 never had the length of, and one whose tree of fs-verity cannot be found
#   first-program.sh torn <kernel out> <shared folder>: puts the superblock of the data's disk where it
#     belongs, as if the kernel ended as it wrote the journal of a growth out
#   first-program.sh left <output> <shared folder>: the kernel ended with files that were removed and
#     still open, whose host files are full, and with some whose removal or cut the ext4's disk has
set -eu
run=$1
said=$2

# How many host files hold what each removed file of init.S does (LEFT_SIZE).
removed() {
  find "$1/contents" -type f -size 28672c | wc -l
}

# How many host files hold what each file did that checkpoint.c lets go of just before the kernel ends
# (LET_GO_SIZE). No other file is as long.
let_go() {
  find "$1/contents" -type f -size 53248c | wc -l
}

# Whatever else a run did: no thread of a guest went on with registers of an earlier time.
if [ "$run" = first ] || [ "$run" = again ] || [ "$run" = inside ]; then
  if grep "is given registers that are not whole" "$said"; then
    echo "the kernel gave a thread registers it had not taken from the host" >&2
    exit 1
  fi
fi

case $run in
first | again | left | inside)
  bash "$(dirname "$0")/stands-still.sh" "$said"
  ;;
esac

case $run in
cut)
  shared=$3
  cut="$shared/contents/$(cat "$said/data.cut")"
  mkdir -p "$(dirname "$cut")"
  head -c 28672 /dev/zero | tr '\0' x > "$cut"
  longer="$shared/contents/$(cat "$said/data.longer")"
  mkdir -p "$(dirname "$longer")"
  head -c 20480 /dev/zero | tr '\0' x > "$longer"
  broken="$shared/contents/$(cat "$said/data.broken")"
  mkdir -p "$(dirname "$broken")"
  cp "$longer" "$broken"
  ;;
torn)
  shared=$3
  dd if="$said/data.super" of="$shared/data.img" bs=4096 count=1 conv=notrunc status=none
  ;;
signals)
  # x_fr33_a_signal_of_the_programs_own_is_handled_in_its_compartment: the kernel's process is asked for the
  # registers of the program's thread only where the thread left, as for the first touch of its frame's pages.
  # What leaves without that question shows in the time: a signal takes less than one way out and back.
  awk '
    /cost: out of the compartment and back \(cpuid\)/ { sub(/.*\(cpuid\)/, ""); out = $2 + 0 }
    /cost: a signal of its own, handled/ { line = $0; sub(/.*handled/, "", line); split(line, of); took = of[2] + 0 }
    /cost: a signal of its own, handled/ { found = 1; next }
    found && /cost: \.\.\. for [0-9]+ memory:/ {
      for (at = 1; at <= NF; at++) {
        if ($at == "for") rounds = $(at + 1) + 0
        if ($at == "saved" || $at == "loaded") asked += $(at + 1)
      }
      printf "%d signals had the host asked %d times for the registers\n", rounds, asked
      seen = rounds > 0
      exit
    }
    END {
      printf "a signal took %d ns, and a way out of the compartment and back %d ns\n", took, out
      exit !seen || asked * 10 > rounds || (out && took >= out)
    }
  ' "$said" || { echo "the program's own signals leave its compartment, or were not counted" >&2; exit 1; }
  ;;
left)
  shared=$3
  # nfr9_a_growth_that_a_crash_cut_short_as_it_was_written_out_is_mounted_whole
  if ! grep -q "group descriptors corrupted!" "$said" || ! grep -q "was growing when the kernel ended: it is mounted again" "$said"; then
    echo "the data's ext4 was not mounted again after its journal was replayed" >&2
    exit 1
  fi
  # Half of the 64 were open, so nothing could give their room back.
  if [ "$(removed "$shared")" -lt 32 ]; then
    echo "$(removed "$shared") host files of removed files are full after the host ended the kernel, not the 32 that were open" >&2
    exit 1
  fi
  echo "$(removed "$shared") host files of removed files were left full"
  # The ext4's disk had what became of these four, and the host's files had not let go of it yet.
  if [ "$(let_go "$shared")" -ne 4 ]; then
    echo "$(let_go "$shared") host files wait for what the ext4 let go of after the host ended the kernel, not 4" >&2
    exit 1
  fi
  ;;
first)
  shared=$3
  # nfr9_a_growth_that_a_crash_left_in_the_journal_is_mounted_whole
  if ! grep -q "was growing when the kernel ended: it is mounted again" "$said"; then
    echo "the data's ext4 went on with the groups it had before its journal was replayed" >&2
    exit 1
  fi
  # nfr9_a_cut_that_a_crash_left_is_made_as_the_data_is_mounted
  if [ "$(stat -c %s "$shared/contents/$(cat "$shared/data.cut")")" != 4096 ]; then
    echo "a file that was being cut when the kernel ended kept its room on the host's disk" >&2
    exit 1
  fi
  # nfr9_what_a_crash_left_past_a_files_length_goes_as_the_file_is_opened
  if [ "$(stat -c %s "$shared/contents/$(cat "$shared/data.longer")")" != 4096 ]; then
    echo "a file kept what a crash left after its length on the host's disk" >&2
    exit 1
  fi
  # nfr9_a_file_whose_tree_cannot_be_found_is_not_cut
  if [ "$(stat -c %s "$shared/contents/$(cat "$shared/data.broken")")" != 20480 ]; then
    echo "a file lost what is after its length, though it may be a tree of fs-verity" >&2
    exit 1
  fi
  if ! grep -q "Attempted to kill init! exitcode=0x00000700" "$said"; then
    echo "the kernel's first program did not run to its end in a guest process" >&2
    exit 1
  fi
  # What the program wrote to its output came out of the host process.
  if ! grep -q "init: a guest program runs" "$said"; then
    echo "the line the kernel's first program wrote was not shown" >&2
    exit 1
  fi
  if ! grep -q "hosted_bytes: PASSED" "$said"; then
    echo "the kernel does not copy or clear bytes as a loop would" >&2
    grep "hosted_bytes" "$said" >&2 || true
    exit 1
  fi
  if ! grep -q "hosted_aes: PASSED" "$said"; then
    echo "the kernel's AES by the processor's instructions is not the one in C" >&2
    grep "hosted_aes\|alg: " "$said" >&2 || true
    exit 1
  fi
  grep "hosted_aes: a page takes" "$said"
  # Also that the data's disk, which was encrypted apart from the kernel, reads the same by both.
  if ! grep -q "the ciphers: PASSED" "$said" || ! grep -q "the ciphers: .* data is read by" "$said"; then
    echo "what is on the guest's disk is not the same to both of its ciphers" >&2
    grep "the ciphers: " "$said" >&2 || true
    exit 1
  fi
  grep "the ciphers: " "$said"
  # nfr4_a_program_has_its_vector_registers_after_the_kernel_used_them
  if ! grep -q "init: the vector registers are the program's own" "$said"; then
    echo "a program lost what it had in its vector registers as the kernel encrypted" >&2
    exit 1
  fi
  # nfr4_the_end_of_a_mapping_waits_for_no_other_processor
  if ! grep -q "init: a mapping of a file of /data .* no .* processor" "$said"; then
    echo "the end of a mapping of a file of /data waited for every processor" >&2
    exit 1
  fi
  if ! grep -q "init: the pages of a lost file are told as lost" "$said"; then
    echo "the program was not told that the file it had mapped was lost" >&2
    exit 1
  fi
  if ! grep -q "init: a process with a program from a disk run in it took" "$said"; then
    echo "the program did not use the disk it was given" >&2
    exit 1
  fi
  if ! grep -q "traced: threads that others stopped and let go kept their registers and memory" "$said"; then
    echo "threads that another process stopped and let go of were not seen to go on as before" >&2
    exit 1
  fi
  if ! grep -q "places: a new program has its memory where the processor's Linux puts it" "$said"; then
    echo "a program did not find its memory where it asked for it" >&2
    exit 1
  fi
  if ! grep -q "init: the host's first files are here" "$said"; then
    echo "the program did not find the first files the host gave" >&2
    exit 1
  fi
  if ! grep -q "init: a word to a program of the host and back took" "$said"; then
    echo "the program did not reach the program of the host it was to have" >&2
    exit 1
  fi
  if ! grep -q "init: a program of the host that started again was waited for and reached" "$said"; then
    echo "the program was not told when the program of the host listened again" >&2
    exit 1
  fi
  if ! grep -q "init: a fence waited for another process, and a killed program's ended with an error" "$said"; then
    echo "the fences a program signals itself were not there" >&2
    exit 1
  fi
  if ! grep -q "init: a word over the network and back took" "$said"; then
    echo "the program did not reach the network" >&2
    exit 1
  fi
  if ! grep -q "init: a datagram over the network and back took" "$said"; then
    echo "the program's datagrams did not reach the network" >&2
    exit 1
  fi
  if ! grep -q "init: the guest knows the host's addresses" "$said"; then
    echo "the program was not told the host's addresses" >&2
    exit 1
  fi
  if ! grep -q "init: the host's networks are links of the guest's, and folders in /sys/class/net" "$said"; then
    echo "the host's networks were not among the guest's links, its IPv4 addresses, or /sys/class/net" >&2
    exit 1
  fi
  if ! grep -q "init: what was sent to a group came to its member" "$said"; then
    echo "the program did not get what was sent to the group it joined" >&2
    exit 1
  fi
  if ! grep -q "init: a connection ended when another program ended it" "$said"; then
    echo "a connection that left the guest could not be ended by another program" >&2
    exit 1
  fi
  if ! grep -q "init: datagrams through the host ended when another program ended them" "$said"; then
    echo "a socket for datagrams that left the guest could not be ended by another program" >&2
    exit 1
  fi
  if ! grep -q "init: the host answered an echo request of ICMP" "$said"; then
    echo "an echo request of ICMP that a guest's program sent was not answered through the host" >&2
    exit 1
  fi
  if ! grep -q "init: the guest's own routes come before the host" "$said"; then
    echo "a program's network did not go by the guest's own routes" >&2
    exit 1
  fi
  if ! grep -q "init: a rule of the guest's own forbids a way, and its last rule leaves the host's" "$said"; then
    echo "the guest's rules did not tell a forbidden way from one that is the host's" >&2
    exit 1
  fi
  # fr28_an_android_vpn_app_carries_the_apps_it_was_given: what an app sends is a packet in the VPN
  # app's file, the answer written there reaches the app, a protected socket goes to the host and
  # not into the file, and once the file is closed the device is gone and the way is the host's.
  if ! grep -q "init: a VPN app's device carried the app's packets, and its protected socket went to the host" "$said"; then
    echo "an app's packets did not go through a VPN app's device, or a protected socket did not go to the host (fr28_an_android_vpn_app_carries_the_apps_it_was_given)" >&2
    exit 1
  fi
  if ! grep -q "init: the host's resolver answered a name" "$said"; then
    echo "the host did not answer a name that a guest's program asked for" >&2
    exit 1
  fi
  if ! grep -q "init: what goes through the host is counted, and kept back" "$said"; then
    echo "the guest's rules for packets do not hold for what goes through the host" >&2
    exit 1
  fi
  if ! grep -q "init: the host's proxy answered for the way" "$said"; then
    echo "the host's proxy did not answer a guest's program" >&2
    exit 1
  fi
  if ! grep -q "init: somebody elsewhere connected to the guest" "$said"; then
    echo "nobody could connect to where the guest's program listens" >&2
    exit 1
  fi
  if ! grep -q "Free page reporting enabled" "$said"; then
    echo "the kernel does not tell the host of the memory it frees" >&2
    exit 1
  fi
  # The kernel's code and read-only data are the host's cache of its file: the host says
  # how much of the image is that, and how much of it is this process's own memory.
  if ! grep -a "hosted: the kernel's image is" "$said"; then
    echo "the host did not say how the pages of the kernel's image are held" >&2
    exit 1
  fi
  # What reading the time took, by a call and through the vDSO. Where the host cannot vouch for
  # the processor's counter the vDSO makes the call itself, and is not the cheaper one.
  if ! grep -a "init: the time by a system call took" "$said" || ! grep -a "init: the time through the vDSO took" "$said"; then
    echo "the first program did not say what reading the time took" >&2
    exit 1
  fi
  # What an app's memory took with large folios and without, and where it was.
  if ! grep -a "init: an app's 32 MiB" "$said"; then
    echo "the first program did not say what an app's memory took" >&2
    exit 1
  fi
  # What the cipher of /data costs for a page by itself, and what part of a read of a file it is.
  if ! grep -a "init: cipher " "$said" || ! grep -a "init: an encrypted file of /data" "$said"; then
    echo "the first program did not say what the cipher of /data costs" >&2
    exit 1
  fi
  # The file it made in the host's folder is the host's: a word and a half.
  if [ "$(cat "$shared/inner/moved.txt")" != "$(printf 'from the host\nfrom th')" ]; then
    echo "the file the program made is not in the host's folder as it wrote it" >&2
    exit 1
  fi
  # What it wrote to its other disk is in that disk's file.
  if ! grep -qa "init: a word for the disk" "$shared/spare.img"; then
    echo "what the program wrote to a disk is not in the host's file" >&2
    exit 1
  fi
  # So are its large writes, each word where it belongs.
  if ! grep -q "init: large writes to a disk are where they belong in the host's file" "$said"; then
    echo "the program's large writes to a disk are not where they belong" >&2
    exit 1
  fi
  bash "$(dirname "$0")/disk-words.sh" "$shared/spare.img" 131072 4194304
  # And one it wrote as memory.
  if [ "$(cat "$shared/mapped.txt")" != "From the host" ]; then
    echo "the file the program mapped is not in the host's folder as it wrote it" >&2
    exit 1
  fi
  # The guest's data: what it wrote, synced, read back and removed.
  for line in "init: a file of /data was written and synced" "init: /data read 8 MiB and the kernel kept none of it" "init: a mapped file of /data was read from the host many pages at a time" "init: /data's host files hold only cipher text" "init: a file of /data that was removed left its host file for the next" "init: a page far past the end of a file of /data was written, with nothing before it" "init: what a removed file had on the disk of /data is the host's again" "init: file systems in files of /data have the host's pages" "init: a file system behind dm-verity in a file of /data has the host's pages, and a changed page is an error" "init: a file of /data can be passed on by FUSE, as those of the shared storage are" "init: what /data was before a checkpoint is there after it went back" "init: what a committed checkpoint changed in /data stays" "init: what found no room on the host's volume was written once there was some" "init: files of /data were locked as their key was removed" "init: what files of /data let go of was the host's after a sync, and after they were unmounted" "init: parts of pages of /data were read, bounded and written as they should be"; do
    if ! grep -q "$line" "$said"; then
      echo "the guest's data did not do what it should: $line" >&2
      exit 1
    fi
  done
  # The host's file with a page after 8 MiB of nothing: those take no room of the host's disk.
  apart=$(find "$shared/contents" -type f -size 8392704c)
  if [ "$(printf '%s' "$apart" | grep -c '')" -ne 1 ]; then
    echo "the host has not one file with a page after 8 MiB of nothing, but: $apart" >&2
    exit 1
  fi
  taken=$(($(stat -c '%b * %B' "$apart")))
  echo "a page after 8 MiB of nothing takes $taken bytes of the host's disk"
  if [ "$taken" -gt 524288 ]; then
    echo "what a program left out of a file of /data takes room of the host's disk" >&2
    exit 1
  fi
  # Neither the host's files of the data nor its ext4 hold what the program wrote.
  if grep -rqa DSXPLAIN "$shared/contents" "$shared/data.img"; then
    echo "the guest's data is on the host's disk as plain text" >&2
    exit 1
  fi
  # Nor does the ext4's disk hold a name of it in plain text: the folder that is not
  # encrypted, nor the one every ext4 has.
  for name in the-thirty-ninth-checks-folder lost+found; do
    if grep -qaF "$name" "$shared/data.img"; then
      echo "the disk of the guest's data holds the name $name in plain text" >&2
      exit 1
    fi
  done
  ;;
again)
  shared=$3
  # nfr9_what_removed_files_held_at_a_crash_goes_as_the_data_is_mounted
  if [ "$(removed "$shared")" -ne 0 ]; then
    echo "$(removed "$shared") files that were removed when the host ended the kernel kept their room on the host's disk" >&2
    exit 1
  fi
  # nfr9_what_waited_for_the_journal_as_the_kernel_ended_is_let_go_of_by_the_next_mount
  if [ "$(let_go "$shared")" -ne 0 ]; then
    echo "$(let_go "$shared") files that were removed, replaced or cut just before the host ended the kernel kept their room on the host's disk" >&2
    exit 1
  fi
  for line in "init: what /data synced was there after the kernel ended" "init: what files of /data had as the host ended the kernel is what was written" "Attempted to kill init! exitcode=0x00000700"; do
    if ! grep -q "$line" "$said"; then
      echo "what the guest synced before the host ended its kernel is not as it was: $line" >&2
      exit 1
    fi
  done
  # The disk was made with 256 MiB.
  if [ "$(stat -c %s "$shared/data.img")" -le 268435456 ] || ! grep -q "resized filesystem to" "$said"; then
    echo "the guest's data did not grow to the host's disk while it was in use" >&2
    exit 1
  fi
  # The ext4 read two bitmaps of each group it added, a page each, and keeps none of them.
  if ! sed -n 's/.*the ext4 grew by \([0-9]*\) groups: \([0-9]*\) pages .*/\1 \2/p' "$said" |
    awk '{ groups += $1; pages += $2 } END { exit !(groups && pages >= 2 * groups) }'; then
    echo "the kernel kept what it read of the disk to have the guest's data grow" >&2
    exit 1
  fi
  ;;
inside)
  # On Windows no computer but the host answers there. On Linux it pings a network of its own.
  echoed="init: the host answered an echo request of ICMP"
  [ "${RUNNER_OS:-}" != Windows ] || echoed="init: an echo request to the host itself was refused"
  for line in "Attempted to kill init! exitcode=0x00000700" "init: a guest program runs" "init: a word to a program of the host and back took" "init: a program of the host that started again was waited for and reached" "init: another computer answered" "init: another computer answered a datagram" "init: the host's resolver answered a name" "init: what goes through the host is counted, and kept back" "init: the host's proxy answered for the way" "$echoed" "init: a rule of the guest's own forbids a way, and its last rule leaves the host's" "init: a fence waited for another process, and a killed program's ended with an error" "init: what /data synced was there after the kernel ended"; do
    if ! grep -q "$line" "$said"; then
      echo "the kernel's first program did not do all it should in the container: $line" >&2
      exit 1
    fi
  done
  # The guest's data was as large as the host's disk when it was mounted here: more than a thousand
  # groups, which would be three pages each if the mount had the kernel read about all of them.
  rest=$(sed -n 's/.*the cache has of the disk past its first groups pages: 0x\([0-9a-f]*\).*/\1/p' "$said" | head -n 1)
  if [ -z "$rest" ] || [ "$((0x$rest))" -gt 512 ]; then
    echo "the kernel has pages of groups of the disk that nobody used: ${rest:+0x}${rest:-no number}" >&2
    exit 1
  fi
  ;;
*)
  echo "usage: first-program.sh first|again|left|inside <output> [shared folder], or cut|torn <kernel out> <shared folder>" >&2
  exit 2
  ;;
esac
