"""Tests for the framework patch that lets an activity window under the DSA host's title bar
find the controls of its app's top bar in the band itself, from its own views (0022, in
framework.jar and services.jar).

The DSA host can draw an app in the title bar although the app never asked for a transparent
caption bar (the title bar contract forced on it, as on Firefox). Such an app marks no controls
in the band. The DSA agent gives the window manager the band's height over such a task through
the shell command dsa-caption-band; the window manager tells each activity main window of the
task (IWindow#executeCommand); the window finds what can be pressed in the band from its views
and its views' virtual nodes, after a frame that changed a view in the band, and reports it as
its system gesture exclusion inside the band, which the agent already hears. Nothing turns
accessibility on. Whether the patch applies to the pinned source, after 0021, is checked by
.github/scripts/framework/check-patches.sh in the framework build; these tests check what it
changes and that it changes nothing for a window given no band."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE / "patches/frameworks/base"
VERSIONS = ("android16", "android17")
COMMITS = {"android16": "45034f0663f960d9ee5fb0a101a4732b71f6e2f4",
           "android17": "94b4c163b7dfe5ce3607f7bb8456f9573f7de57d"}
CONTROLS = "core/java/android/view/DsaCaptionControls.java"
ROOT = "core/java/android/view/ViewRootImpl.java"
BANDS = "services/core/java/com/android/server/wm/DsaCaptionBands.java"
SERVICE = "services/core/java/com/android/server/wm/WindowManagerService.java"
SHELL = "services/core/java/com/android/server/wm/WindowManagerShellCommand.java"
FILES = [CONTROLS, ROOT, BANDS, SERVICE, SHELL]


def patch(android):
    found = list((BASE / android).glob("0022-*.patch"))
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


class CaptionBandPatchTests(unittest.TestCase):
    def test_fr22_the_patch_changes_the_view_root_and_the_window_manager_only(self):
        for android in VERSIONS:
            headers = [l for l in patch(android).splitlines() if l.startswith(("--- ", "+++ "))]
            expected = ["--- /dev/null", f"+++ b/{CONTROLS}",
                        f"--- a/{ROOT}", f"+++ b/{ROOT}",
                        "--- /dev/null", f"+++ b/{BANDS}",
                        f"--- a/{SERVICE}", f"+++ b/{SERVICE}",
                        f"--- a/{SHELL}", f"+++ b/{SHELL}"]
            self.assertEqual(headers, expected, android)
            self.assertEqual(lines(patch(android), "-", SERVICE), [], android)
            self.assertEqual(lines(patch(android), "-", SHELL), [], android)

    def test_fr18_finding_the_controls_turns_no_accessibility_on(self):
        # The controls come from the app's own views in its own process. Nothing enables an
        # accessibility service or tells apps that accessibility is on, so no other app sends
        # events or builds a tree for it.
        for android in VERSIONS:
            text = "\n".join(added(patch(android), path) for path in FILES)
            for word in ("AccessibilityManager", "ENABLED_ACCESSIBILITY_SERVICES",
                         "ACCESSIBILITY_ENABLED", "AccessibilityService", "setServiceInfo",
                         "UiAutomation"):
                self.assertNotIn(word, text, (android, word))
            self.assertIn("view.getAccessibilityNodeProvider()", added(patch(android), CONTROLS),
                          android)

    def test_fr22_the_band_is_found_again_only_after_a_view_in_it_changed(self):
        for android in VERSIONS:
            root = added(patch(android), ROOT)
            # The invalidated view's place decides; a change elsewhere marks nothing.
            self.assertIn("if (mDsaCaptionBand > 0 && !mDsaCaptionDirty\n"
                          "                && DsaCaptionControls.touchesBand(descendant, mDsaCaptionBand, mDsaLocation)) {\n"
                          "            mDsaCaptionDirty = true;", root, android)
            # Once at the end of the frame that drew it, not on a timer or every frame.
            self.assertIn("if (mDsaCaptionDirty && isViewVisible) {\n"
                          "            mDsaCaptionDirty = false;\n"
                          "            dsaFindCaptionControls();", root, android)
            self.assertNotIn("postDelayed", root, android)
            self.assertNotIn("Choreographer", root, android)
            touches = method(added(patch(android), CONTROLS), "static boolean touchesBand(")
            self.assertIn("return location[1] < band && location[1] + view.getHeight() > 0;",
                          touches, android)

    def test_fr22_the_hooks_stand_where_the_pinned_source_has_them(self):
        for android in VERSIONS:
            context = lines(patch(android), " ", ROOT)
            self.assertIn("        mLastTraversalWasVisible = isViewVisible;", context, android)
            self.assertIn("            mIsAnimating = true;", context, android)
            # Before the view dump every other command goes to.
            self.assertIn("                    OutputStream clientStream = null;", context, android)
            self.assertIn("        win.mToken.addWindow(win);", lines(patch(android), " ", SERVICE),
                          android)
            # After 0020's command.
            self.assertIn('                case "dsa-turn-size":', lines(patch(android), " ", SHELL),
                          android)

    def test_fr22_a_window_given_no_band_reports_what_its_app_set(self):
        for android in VERSIONS:
            root = added(patch(android), ROOT)
            report = method(root, "private List<Rect> dsaExclusionForWindowManager(")
            self.assertIn("if (mDsaCaptionBand <= 0) {\n            return app;", report, android)
            # Only what the window manager hears changes: the app's own listeners still hear
            # the app's own rects.
            self.assertEqual(lines(patch(android), "-", ROOT),
                             ["                mWindowSession.reportSystemGestureExclusionChanged(mWindow, rectsForWindowManager);"],
                             android)
            self.assertIn("dsaExclusionForWindowManager(rectsForWindowManager));", root, android)

    def test_fr22_the_controls_replace_the_apps_exclusion_inside_the_band_only(self):
        for android in VERSIONS:
            helper = method(added(patch(android), CONTROLS), "static List<Rect> withControls(")
            self.assertIn("region.op(-FAR, -FAR, FAR, band, Region.Op.DIFFERENCE);", helper, android)
            self.assertLess(helper.index("Region.Op.DIFFERENCE"),
                            helper.index("for (Rect rect : controls)"), android)

    def test_fr22_a_control_is_a_view_or_virtual_node_that_can_be_pressed(self):
        for android in VERSIONS:
            helper = added(patch(android), CONTROLS)
            view = method(helper, "private static boolean pressable(View view)")
            for check in ("view.isClickable()", "view.isLongClickable()",
                          "view.isContextClickable()", "view.onCheckIsTextEditor()"):
                self.assertIn(check, view, android)
            node = method(helper, "private static boolean pressable(AccessibilityNodeInfo node)")
            for check in ("node.isClickable()", "node.isLongClickable()", "node.isCheckable()",
                          "node.isEditable()", "AccessibilityAction.ACTION_CLICK",
                          "AccessibilityAction.ACTION_LONG_CLICK"):
                self.assertIn(check, node, android)

    def test_fr22_the_walk_is_bounded_by_the_band_and_ends_on_a_broken_provider(self):
        for android in VERSIONS:
            helper = added(patch(android), CONTROLS)
            collect = method(helper, "private static void collect(")
            self.assertIn("if (!bounds.intersect(area)) {\n            return;", collect, android)
            # Nothing inside a control is read.
            self.assertIn("found.add(bounds);\n            return;", collect, android)
            virtual = method(helper, "private static void virtual(")
            self.assertIn("if (!bounds.intersect(area)) {\n                        continue;",
                          virtual, android)
            self.assertIn("!seen.add(child)", virtual, android)
            self.assertIn("catch (RuntimeException e)", virtual, android)
            # No cap on how many nodes are read.
            self.assertNotRegex(virtual, r"MAX_|\b400\b", android)

    def test_fr22_only_activity_windows_of_a_task_with_a_band_are_told(self):
        for android in VERSIONS:
            bands = added(patch(android), BANDS)
            added_window = method(bands, "static void windowAdded(WindowState win) {")
            self.assertIn("if (sBands.isEmpty()) {\n            return;", added_window, android)
            band_of = method(bands, "private static int bandOf(WindowState win) {")
            self.assertIn("win.mActivityRecord == null || win.mAttrs.type != TYPE_BASE_APPLICATION",
                          band_of, android)
            tell = method(bands, "private static void tell(WindowState win, int band) {")
            self.assertIn("if ((told != null ? told : 0) == band) {\n            return;", tell, android)
            self.assertIn("win.mClient.executeCommand(DsaCaptionControls.CAPTION_BAND_COMMAND,",
                          tell, android)
            self.assertIn("        DsaCaptionBands.windowAdded(win);",
                          lines(patch(android), "+", SERVICE), android)
            root = added(patch(android), ROOT)
            self.assertIn("if (DsaCaptionControls.CAPTION_BAND_COMMAND.equals(command)) {\n"
                          "                        viewAncestor.dsaCaptionBandCommand(parameters, out);",
                          root, android)

    def test_fr22_the_shell_command_answers_and_gives_or_takes_the_band(self):
        for android in VERSIONS:
            text = patch(android)
            self.assertIn('                case "dsa-caption-band":', lines(text, "+", SHELL), android)
            self.assertIn("                    return DsaCaptionBands.runShellCommand(this, mInternal, pw);",
                          lines(text, "+", SHELL), android)
            run = method(added(text, BANDS), "static int runShellCommand(")
            self.assertIn('pw.println("supported");', run, android)
            self.assertIn("android.Manifest.permission.MANAGE_ACTIVITY_TASKS", run, android)
            self.assertIn("synchronized (wm.mGlobalLock) {", run, android)
            self.assertIn("sBands.remove(task);", run, android)
            self.assertIn("sBands.put(task, band);", run, android)
            self.assertIn("task.forAllWindows(win -> {", run, android)

    def test_fr22_the_bands_end_with_their_tasks_and_windows(self):
        for android in VERSIONS:
            bands = added(patch(android), BANDS)
            self.assertIn("private static final WeakHashMap<Task, Integer> sBands", bands, android)
            self.assertIn("private static final WeakHashMap<WindowState, Integer> sTold", bands,
                          android)

    def test_fr22_the_new_class_is_hidden_from_apps(self):
        for android in VERSIONS:
            self.assertIn(" * @hide\n */\npublic final class DsaCaptionControls {",
                          added(patch(android), CONTROLS), android)

    def test_fr22_both_versions_make_the_same_change(self):
        for path in FILES:
            self.assertEqual(added(patch("android16"), path), added(patch("android17"), path), path)

    def test_fr22_every_hunk_has_the_lines_its_header_counts(self):
        for android in VERSIONS:
            counts = None
            for line in patch(android).splitlines() + ["diff --git end"]:
                header = re.match(r"^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@", line)
                if header or line.startswith("diff --git"):
                    if counts is not None:
                        self.assertEqual(counts, [0, 0], android)
                    counts = ([int(header.group(1) or 1), int(header.group(2) or 1)]
                              if header else None)
                elif counts is not None:
                    self.assertIn(line[:1], (" ", "+", "-"), (android, line))
                    if line[:1] in (" ", "-"):
                        counts[0] -= 1
                    if line[:1] in (" ", "+"):
                        counts[1] -= 1

    def test_fr22_the_patch_names_the_commit_it_was_made_for(self):
        for android, commit in COMMITS.items():
            self.assertIn(f"Applies to frameworks/base at {commit}", patch(android), android)
            self.assertIn("after 0021", patch(android), android)

    def test_fr22_no_em_dash(self):
        for android in VERSIONS:
            self.assertNotIn(chr(0x2014), patch(android), android)


if __name__ == "__main__":
    unittest.main()
