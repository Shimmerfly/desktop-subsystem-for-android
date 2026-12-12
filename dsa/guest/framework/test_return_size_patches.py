"""Tests for the framework patch that returns a task to the size the DSA agent gave it while its
top activity finishes, before the activity below resumes (0019, in services.jar).

The DSA agent gives the size through the window manager's shell command dsa-return-size, for
the task's top activity, as the host says: the window's size before it filled its monitor for
that activity, or before it turned to the orientation the activity declares. When that activity
finishes in any way (ActivityRecord.finishIfPossible, which every finish goes through) and it is
still the top of its freeform task with an activity below, the task takes the size before the
activity is made finishing, so the activity below resumes at the
size it had and is not relaunched. Whether the patch applies to the pinned source, after 0012,
is checked by .github/scripts/framework/check-patches.sh in the framework build; these tests
check what it changes and that it changes nothing for a task the agent gave no size."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE / "patches/frameworks/base"
VERSIONS = ("android16", "android17")
COMMITS = {"android16": "45034f0663f960d9ee5fb0a101a4732b71f6e2f4",
           "android17": "94b4c163b7dfe5ce3607f7bb8456f9573f7de57d"}
RECORD = "services/core/java/com/android/server/wm/ActivityRecord.java"
HELPER = "services/core/java/com/android/server/wm/DsaReturnSizes.java"
SHELL = "services/core/java/com/android/server/wm/WindowManagerShellCommand.java"
FILES = [RECORD, HELPER, SHELL]


def patch(android):
    found = list((BASE / android).glob("0019-*.patch"))
    assert len(found) == 1, android
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def lines(text, marker, path):
    """The lines of `path` that start with `marker` ("+" added, "-" removed, " " context)."""
    found = []
    current = None
    in_hunk = False
    for line in text.splitlines():
        if line.startswith("diff --git"):
            in_hunk = False
        elif line.startswith("+++ "):
            current = line[len("+++ b/"):]
        elif line.startswith("@@"):
            in_hunk = True
        elif in_hunk and line.startswith(marker) and current == path:
            found.append(line[1:])
    return found


def added(text, path):
    return "\n".join(lines(text, "+", path))


def method(joined, signature):
    """The body of the method that starts with `signature` among the added lines."""
    start = joined.index(signature)
    depth = 0
    for i in range(start, len(joined)):
        if joined[i] == "{":
            depth += 1
        elif joined[i] == "}":
            depth -= 1
            if depth == 0:
                return joined[start:i + 1]
    raise AssertionError(f"{signature} does not end")


class ReturnSizePatchTests(unittest.TestCase):
    def test_fr30_the_patch_changes_the_window_manager_only(self):
        for android in VERSIONS:
            headers = [l for l in patch(android).splitlines() if l.startswith(("--- ", "+++ "))]
            expected = [f"--- a/{RECORD}", f"+++ b/{RECORD}",
                        "--- /dev/null", f"+++ b/{HELPER}",
                        f"--- a/{SHELL}", f"+++ b/{SHELL}"]
            self.assertEqual(headers, expected, android)
            self.assertEqual(lines(patch(android), "-", RECORD), [], android)
            self.assertEqual(lines(patch(android), "-", SHELL), [], android)

    def test_fr30_the_task_returns_before_the_activity_is_made_finishing(self):
        for android in VERSIONS:
            text = patch(android)
            context = lines(text, " ", RECORD)
            hunk = [l for l in text.splitlines()]
            # The call stands in ActivityRecord.finishIfPossible, which every way an activity
            # finishes goes through (finish, Back, finishAffinity, a parent's
            # finishActivity(requestCode), navigateUpTo, a cleared task), after its checks for a
            # finish already under way and inside the layout it defers, right before the
            # activity is made finishing.
            call = hunk.index("+            DsaReturnSizes.beforeFinish(this);")
            # Above the call, the patch adds only its two comment lines; above them stand the
            # pinned source's lines, unchanged.
            self.assertEqual(hunk[call - 5], "         mAtmService.deferWindowLayout();", android)
            self.assertEqual(hunk[call - 4], "         try {", android)
            self.assertEqual(hunk[call - 3],
                             "             mTaskSupervisor.mNoHistoryActivities.remove(this);",
                             android)
            for comment in hunk[call - 2:call]:
                self.assertTrue(comment.startswith("+            // "), (android, comment))
            self.assertEqual(hunk[call + 1], "             makeFinishingLocked();", android)
            self.assertIn("            mTaskSupervisor.mNoHistoryActivities.remove(this);", context,
                          android)
            # Not only the app's own finish: nothing is added to ActivityClientController.
            self.assertNotIn("ActivityClientController.java", text, android)

    def test_fr30_the_hook_stands_where_the_pinned_source_has_it(self):
        # The hunk's lines are counted after 0010 and 0011, which add 17 and 19 lines above it.
        starts = {"android16": 3660, "android17": 3682}
        for android, start in starts.items():
            headers = [l for l in patch(android).splitlines() if l.startswith("@@")]
            self.assertTrue(headers[0].startswith(f"@@ -{start},6 +{start},9 @@"), android)

    def test_fr30_only_the_top_activity_of_a_freeform_task_with_one_below_returns_it(self):
        for android in VERSIONS:
            helper = added(patch(android), HELPER)
            before = method(helper, "static void beforeFinish(ActivityRecord r) {")
            # A size is used once, and only for the activity it was given for.
            self.assertIn("final int[] size = sSizes.remove(r);", before, android)
            self.assertIn("if (size == null) {\n            return;", before, android)
            self.assertIn("!task.inFreeformWindowingMode()", before, android)
            self.assertIn("task.getTopNonFinishingActivity() != r", before, android)
            # A task cleared to start another activity in it has nothing below to come back.
            self.assertIn("task.isClearingToReuseTask()", before, android)
            self.assertIn("task.getActivity(a -> !a.finishing && a != r) == null", before, android)
            # The left and top stay; only the size changes, and only the task's bounds.
            self.assertIn("bounds.right = bounds.left + size[0];", before, android)
            self.assertIn("bounds.bottom = bounds.top + size[1];", before, android)
            self.assertIn("task.setBounds(bounds);", before, android)
            self.assertNotIn("ensureActivityConfiguration", before, android)
            self.assertNotIn("resize(", before, android)

    def test_fr30_the_shell_command_answers_and_gives_or_takes_the_size(self):
        for android in VERSIONS:
            text = patch(android)
            self.assertIn('                case "dsa-return-size":', lines(text, "+", SHELL), android)
            self.assertIn("                    return DsaReturnSizes.runShellCommand(this, mInternal, pw);",
                          lines(text, "+", SHELL), android)
            run = method(added(text, HELPER), "static int runShellCommand(")
            self.assertIn('pw.println("supported");', run, android)
            self.assertIn("android.Manifest.permission.MANAGE_ACTIVITY_TASKS", run, android)
            self.assertIn("synchronized (wm.mGlobalLock) {", run, android)
            self.assertIn("task.getTopNonFinishingActivity()", run, android)
            self.assertIn("sSizes.remove(top);", run, android)
            self.assertIn("sSizes.put(top, new int[] {width, height});", run, android)

    def test_fr30_the_sizes_end_with_their_activities(self):
        for android in VERSIONS:
            helper = added(patch(android), HELPER)
            self.assertIn("private static final WeakHashMap<ActivityRecord, int[]> sSizes", helper, android)

    def test_fr30_both_versions_make_the_same_change(self):
        for path in FILES:
            self.assertEqual(added(patch("android16"), path), added(patch("android17"), path), path)

    def test_fr30_every_hunk_has_the_lines_its_header_counts(self):
        for android in VERSIONS:
            counts = None
            for line in patch(android).splitlines() + ["diff --git end"]:
                header = re.match(r"^@@ -\d+,(\d+) \+\d+,(\d+) @@", line)
                if header or line.startswith("diff --git"):
                    if counts is not None:
                        self.assertEqual(counts, [0, 0], android)
                    counts = [int(header.group(1)), int(header.group(2))] if header else None
                elif counts is not None:
                    self.assertIn(line[:1], (" ", "+", "-"), (android, line))
                    if line[:1] in (" ", "-"):
                        counts[0] -= 1
                    if line[:1] in (" ", "+"):
                        counts[1] -= 1

    def test_fr30_the_patch_names_the_commit_it_was_made_for(self):
        for android, commit in COMMITS.items():
            self.assertIn(f"Applies to frameworks/base at {commit}", patch(android), android)
            self.assertIn("after 0012", patch(android), android)

    def test_fr30_no_em_dash(self):
        for android in VERSIONS:
            self.assertNotIn(chr(0x2014), patch(android), android)


if __name__ == "__main__":
    unittest.main()
