"""Tests for the framework patch that gives a task the turned size the DSA agent gave it before
an activity of another fixed orientation is first laid out in it (0020, in services.jar).

The DSA agent gives each task the size it takes for such an activity through the window
manager's shell command dsa-turn-size, as the host says: the host's window turned on its side,
or none while the window may not turn. When an activity starts in an open freeform task with
another activity, and its manifest declares a fixed orientation the task's size does not have
while the size has it, the task takes the size before the activity is started in its root task
and resumed, so the activity's first configuration is at the turned size and the host's turn of
the window to that size does not relaunch it. Whether the patch applies to the pinned source,
after 0019, is checked by .github/scripts/framework/check-patches.sh in the framework build;
these tests check what it changes and that it changes nothing for a task the agent gave no
size."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE / "patches/frameworks/base"
VERSIONS = ("android16", "android17")
COMMITS = {"android16": "45034f0663f960d9ee5fb0a101a4732b71f6e2f4",
           "android17": "94b4c163b7dfe5ce3607f7bb8456f9573f7de57d"}
STARTER = "services/core/java/com/android/server/wm/ActivityStarter.java"
HELPER = "services/core/java/com/android/server/wm/DsaTurnSizes.java"
SHELL = "services/core/java/com/android/server/wm/WindowManagerShellCommand.java"
FILES = [STARTER, HELPER, SHELL]


def patch(android):
    found = list((BASE / android).glob("0020-*.patch"))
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


class TurnSizePatchTests(unittest.TestCase):
    def test_fr30_the_patch_changes_the_window_manager_only(self):
        for android in VERSIONS:
            headers = [l for l in patch(android).splitlines() if l.startswith(("--- ", "+++ "))]
            expected = [f"--- a/{STARTER}", f"+++ b/{STARTER}",
                        "--- /dev/null", f"+++ b/{HELPER}",
                        f"--- a/{SHELL}", f"+++ b/{SHELL}"]
            self.assertEqual(headers, expected, android)
            self.assertEqual(lines(patch(android), "-", STARTER), [], android)
            self.assertEqual(lines(patch(android), "-", SHELL), [], android)

    def test_fr30_the_task_takes_the_size_before_the_activity_is_first_laid_out(self):
        for android in VERSIONS:
            text = patch(android).splitlines()
            call = text.index("+            DsaTurnSizes.beforeStart(mStartActivity);")
            # In an open task only: a new task's window is sized for its app when it opens.
            self.assertEqual(text[call - 1], "+        if (!newTask) {", android)
            # Before the activity is started in its root task and resumed, where it gets its
            # first configuration.
            self.assertEqual(text[call - 4], "         final boolean isTaskSwitch = startedTask != prevTopTask;",
                             android)
            self.assertEqual(text[call + 2],
                             "         mTargetRootTask.startActivityLocked(mStartActivity, topRootTask, newTask, isTaskSwitch,",
                             android)

    def test_fr30_the_hook_stands_where_the_pinned_source_has_it(self):
        # ActivityStarter is changed by no patch before this one; the shell command's lines are
        # counted after 0019's three.
        starts = {"android16": (2116, 174), "android17": (2211, 178)}
        for android, (starter, shell) in starts.items():
            headers = [l for l in patch(android).splitlines() if l.startswith("@@")]
            self.assertTrue(headers[0].startswith(f"@@ -{starter},6 +{starter},11 @@"), android)
            self.assertTrue(headers[2].startswith(f"@@ -{shell},6 +{shell},9 @@"), android)

    def test_fr30_only_an_activity_of_the_other_orientation_turns_the_task(self):
        for android in VERSIONS:
            helper = added(patch(android), HELPER)
            before = method(helper, "static void beforeStart(ActivityRecord r) {")
            self.assertIn("!task.inFreeformWindowingMode()", before, android)
            self.assertIn("final int[] size = sSizes.get(task);", before, android)
            self.assertIn("if (size == null) {\n            return;", before, android)
            # The manifest's declaration, also where Android ignores it on a large screen.
            self.assertIn("ActivityInfo.isFixedOrientationLandscape(\n                r.info.screenOrientation)",
                          before, android)
            self.assertIn("ActivityInfo.isFixedOrientationPortrait(\n                r.info.screenOrientation)",
                          before, android)
            self.assertIn("if (!landscape && !portrait) {\n            return;", before, android)
            # The size is of the activity's orientation, and the task's is not.
            self.assertIn("landscape != (size[0] > size[1]) || portrait != (size[1] > size[0])",
                          before, android)
            self.assertIn("(landscape && bounds.width() > bounds.height())", before, android)
            self.assertIn("(portrait && bounds.height() > bounds.width())", before, android)
            # It covers the activity below, and the task has one.
            self.assertIn("!r.occludesParent()", before, android)
            self.assertIn("task.getActivity(a -> !a.finishing && a != r) == null", before, android)
            # The left and top stay; only the task's bounds change.
            self.assertIn("bounds.right = bounds.left + size[0];", before, android)
            self.assertIn("bounds.bottom = bounds.top + size[1];", before, android)
            self.assertIn("task.setBounds(bounds);", before, android)
            self.assertNotIn("ensureActivityConfiguration", before, android)

    def test_fr30_the_shell_command_answers_and_gives_or_takes_the_size(self):
        for android in VERSIONS:
            text = patch(android)
            self.assertIn('                case "dsa-turn-size":', lines(text, "+", SHELL), android)
            self.assertIn("                    return DsaTurnSizes.runShellCommand(this, mInternal, pw);",
                          lines(text, "+", SHELL), android)
            # After 0019's command.
            self.assertIn('                case "dsa-return-size":', lines(text, " ", SHELL), android)
            run = method(added(text, HELPER), "static int runShellCommand(")
            self.assertIn('pw.println("supported");', run, android)
            self.assertIn("android.Manifest.permission.MANAGE_ACTIVITY_TASKS", run, android)
            self.assertIn("synchronized (wm.mGlobalLock) {", run, android)
            self.assertIn("sSizes.remove(task);", run, android)
            self.assertIn("sSizes.put(task, new int[] {width, height});", run, android)

    def test_fr30_the_sizes_end_with_their_tasks(self):
        for android in VERSIONS:
            helper = added(patch(android), HELPER)
            self.assertIn("private static final WeakHashMap<Task, int[]> sSizes", helper, android)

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
            self.assertIn("after 0019", patch(android), android)

    def test_fr30_no_em_dash(self):
        for android in VERSIONS:
            self.assertNotIn(chr(0x2014), patch(android), android)


if __name__ == "__main__":
    unittest.main()
