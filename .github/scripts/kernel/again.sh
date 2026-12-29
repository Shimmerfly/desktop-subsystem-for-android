#!/usr/bin/env bash
# x_fr33_the_first_program_runs_another_in_new_processes_again_and_again: runs the kernel's first program
# (dsx/kernel/linux/tests/init.S) as the job of the first programs does, again and again. What goes wrong
# there once in thousands of processes ended its run twice, with nobody to say how often it does.
#
#   again.sh whole|many <kernel out> <folder to work in> <how many runs> <the folder of the built programs>
#
# `whole` is its whole run, whose checks of how long things take are for a kernel without the checks of
# dsx/kernel/linux/tests/checks.config. `many` goes no further than where it has a program run in new processes, of which
# there are 4000 then. With programs built with the feature settle-dump, what a thread did last is said
# where it could not go on, and where a page fault of a program came late and was dropped.
#
# Each run is made, whatever became of the ones before, so that the number of those that failed says how
# often it is. It goes into the summary of the workflow's run. What is in the environment is as for
# first-run.sh, and RUN_SECONDS is how long one run of `many` may take, 300 where nothing is said.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
what=$1
out=$2
work=$3
runs=$4
built=$5
export PROCESSOR_TIME="$work/processor-time.txt"
failed=0
late=0

# run <name> <what looks at what it said> [<archive> <seconds>]
run() {
  local name=$1 looks=$2 said="$work/guest-$1.txt" passed=0 came
  shift 2
  # Each has its folder from the beginning. The host may not let go of one that a stopped run left.
  rm -rf "$work/shared" "$work/ended" 2> /dev/null || mv "$work/shared" "$work/left-before-$name"
  : > "$said"
  bash "$here/first-run.sh" "$out" "$work/shared" "$work/ended" "$said" "$built" "$@" > "$work/ran.txt" 2>&1 || passed=1
  "$looks" "$said" >> "$work/ran.txt" 2>&1 || passed=1
  came=$(grep -ac "a page fault of a program's came late" "$said" || true)
  if [ "$came" -gt 0 ]; then
    late=$((late + came))
    echo "== run $name: $came page faults came late"
    grep -a -m 3 -A 33 "a page fault of a program's came late" "$said"
  fi
  if [ "$passed" -ne 0 ]; then
    failed=$((failed + 1))
    echo "== run $name failed"
    grep -aE "cannot run|cannot leave|is gone|Kernel panic|init: failed" "$said" || true
    grep -a -A 33 "the last ways of a thread" "$said" || true
    tail -n 5 "$work/ran.txt"
    if [ "$failed" -le 3 ]; then
      tail -n 60 "$said"
    fi
  fi
}

whole() {
  bash "$here/first-program.sh" first "$1" "$work/shared"
}

many() {
  # What the kernel finds wrong with its pages need not end it.
  if grep -a -m 10 -E "BUG: Bad (page|rss)|(list_add|list_del) corruption" "$1"; then
    return 1
  fi
  bash "$here/stands-still.sh" "$1" && grep -a "init: the same with a program run in it took" "$1"
}

began=$SECONDS
for ((number = 1; number <= runs; number++)); do
  if [ "$what" = whole ]; then
    run "$number" whole
  else
    run "$number" many "$out/first-4000.cpio" "${RUN_SECONDS:-300}"
  fi
done
said="its whole run"
[ "$what" = whole ] || said="4000 processes that run a program"
result="the first program, $said: $failed of $runs runs failed, in $((SECONDS - began)) s; $late page faults that came late and were dropped, where the build says so"
echo "$result"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  echo "$result  " >> "$GITHUB_STEP_SUMMARY"
fi
[ "$failed" -eq 0 ]
