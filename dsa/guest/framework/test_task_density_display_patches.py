"""Tests for the framework patch that gives an app the density of its task in the Display it reads
and in its window contexts (0021, in framework.jar and services.jar).

The DSA host gives a task that follows its monitor the density of that monitor, and the agent
sets it as the task's own density. Android took it into the task's configuration and resources
only: Display.getMetrics and getRealMetrics reported the density of the one display every task
shares, a window context of the app's (the one Chromium and the WebView take the scale of web
content from) got the display area's density, and the app heard no onDisplayChanged for a change
of density. These tests check what the patch changes and run its arithmetic as the patch writes
it, for the case measured on 2026-12-06: Chrome moved from a 200% to a 125% monitor, task at
164 dpi, display at 262. Whether the patch applies to the pinned source, after 0020, is checked
by .github/scripts/framework/check-patches.sh in the framework build."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE / "patches/frameworks/base"
VERSIONS = ("android16", "android17")
COMMITS = {"android16": "45034f0663f960d9ee5fb0a101a4732b71f6e2f4",
           "android17": "94b4c163b7dfe5ce3607f7bb8456f9573f7de57d"}
DISPLAY = "core/java/android/view/Display.java"
EVENTS = "core/java/android/app/servertransaction/ClientTransactionListenerController.java"
CONTEXTS = "services/core/java/com/android/server/wm/WindowContextListenerController.java"
PROCESS = "services/core/java/com/android/server/wm/WindowProcessController.java"
FILES = [DISPLAY, EVENTS, CONTEXTS, PROCESS]

# android.view.WindowManager.LayoutParams' values.
TYPE_APPLICATION = 2
TYPE_APPLICATION_OVERLAY = 2038
TYPE_INPUT_METHOD = 2011
# DisplayMetrics.DENSITY_DEFAULT_SCALE, 1/160.
DENSITY_DEFAULT_SCALE = 1.0 / 160


def monitor_density(scale_percent):
    """The density rule: 131 x s dpi on a monitor of scale s, rounded, then down to even."""
    dpi = round(131 * scale_percent / 100)
    return dpi - dpi % 2


def patch(android):
    found = list((BASE / android).glob("0021-*.patch"))
    assert len(found) == 1, android
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def lines(text, marker, path=None):
    """The lines of `path` (or every file) that start with `marker` ("+" added, "-" removed)."""
    found = []
    current = None
    for line in text.splitlines():
        if line.startswith("+++ b/"):
            current = line[len("+++ b/"):]
        elif line.startswith("--- a/"):
            continue
        elif line.startswith(marker) and path in (None, current):
            found.append(line[1:])
    return found


def added(text, path=None):
    return "\n".join(lines(text, "+", path))


def removed(text, path=None):
    return lines(text, "-", path)


def patched(text, path):
    """`path` as the patch leaves it, hunk by hunk: its context and added lines, in order. A
    method the patch adds at the end of another can end on lines the diff shares with the code
    before it (git matches its closing braces with the ones already there), so its whole body
    is read from here; the added lines alone stop short of its end."""
    found = []
    current = None
    in_hunk = False
    for line in text.splitlines():
        if line.startswith("diff --git"):
            current = None
            in_hunk = False
        elif line.startswith("+++ b/"):
            current = line[len("+++ b/"):]
        elif line.startswith("@@"):
            in_hunk = True
        elif in_hunk and current == path and line[:1] in (" ", "+"):
            found.append(line[1:])
    return "\n".join(found)


def method(joined, signature):
    """The body of the method that starts with `signature` in `joined`."""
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


def squeeze(text):
    return re.sub(r"\s+", " ", text).strip()


class Metrics:
    """android.util.DisplayMetrics, the fields the patch touches."""

    def __init__(self, dpi, font_scale=1.0, compat=1.0):
        self.noncompatDensityDpi = dpi
        self.noncompatDensity = dpi * DENSITY_DEFAULT_SCALE
        self.noncompatScaledDensity = self.noncompatDensity * font_scale
        self.densityDpi = int(dpi * compat + .5)
        self.density = self.noncompatDensity * compat
        self.scaledDensity = self.noncompatScaledDensity * compat


def apply_density(metrics, density_dpi):
    """Display.dsaApplyDensity as the patch writes it (checked against its text)."""
    frm = metrics.noncompatDensityDpi
    if density_dpi <= 0 or density_dpi >= 0xfffe or frm <= 0 or density_dpi == frm:
        return
    ratio = density_dpi / frm
    compat_scaled = metrics.densityDpi != frm or metrics.density != metrics.noncompatDensity
    metrics.noncompatDensityDpi = density_dpi
    metrics.noncompatDensity = density_dpi * DENSITY_DEFAULT_SCALE
    metrics.noncompatScaledDensity *= ratio
    if compat_scaled:
        metrics.densityDpi = int(metrics.densityDpi * ratio + .5)
        metrics.density *= ratio
        metrics.scaledDensity *= ratio
    else:
        metrics.densityDpi = density_dpi
        metrics.density = metrics.noncompatDensity
        metrics.scaledDensity = metrics.noncompatScaledDensity


def with_density(config, density_dpi):
    """WindowContextListenerController.dsaWithDensity as the patch writes it: the same dict when
    nothing changes, else a copy at the new density."""
    frm = config["densityDpi"]
    if density_dpi <= 0 or frm <= 0 or density_dpi == frm:
        return config
    adjusted = dict(config)
    adjusted["densityDpi"] = density_dpi
    for key in ("screenWidthDp", "screenHeightDp", "smallestScreenWidthDp"):
        dp = config[key]
        adjusted[key] = dp if dp <= 0 else dp * frm // density_dpi
    return adjusted


def follows_task(window_type):
    """WindowContextListenerImpl.dsaFollowsTask: an app window type, 1 to 99."""
    return 1 <= window_type <= 99


def window_context_config(display_area, window_type, process_density, follows_activity):
    """WindowContextListenerImpl.dsaWithProcessDensity with WindowProcessController
    .dsaTaskDensityDpi: what the window manager sends an app's window context."""
    if not follows_task(window_type):
        return display_area
    return with_density(display_area, process_density if follows_activity else 0)


def reports_display_change(pre, post):
    """ClientTransactionListenerController.shouldReportDisplayChange after the patch."""
    stock = pre["maxBounds"] != post["maxBounds"] or pre["rotation"] != post["rotation"]
    return stock or pre["densityDpi"] != post["densityDpi"]


# Display 0 on the owner's PC: 4096x4096 at 262 dpi, the display area's configuration.
DISPLAY_AREA = {"densityDpi": 262, "screenWidthDp": 2501, "screenHeightDp": 2501,
                "smallestScreenWidthDp": 2501, "maxBounds": (0, 0, 4096, 4096), "rotation": 0}


class TaskDensityDisplayPatchTests(unittest.TestCase):
    def test_fr4_the_density_rule_gives_164_dpi_on_125_percent_and_262_on_200(self):
        self.assertEqual(monitor_density(125), 164)
        self.assertEqual(monitor_density(200), 262)

    def test_fr4_the_patch_changes_the_display_the_event_and_the_window_contexts(self):
        for android in VERSIONS:
            for path in FILES:
                self.assertTrue(added(patch(android), path), (android, path))
            # framework.jar and services.jar only: both are files the image takes.
            for line in patch(android).splitlines():
                if line.startswith("+++ b/"):
                    self.assertIn(line[len("+++ b/"):], FILES, android)

    def test_fr4_the_display_reports_the_density_of_its_context_in_get_metrics_and_get_real_metrics(self):
        for android in VERSIONS:
            joined = added(patch(android), DISPLAY)
            # getMetrics once, getRealMetrics on both of its ways out (max bounds and logical).
            self.assertEqual(joined.count("dsaApplyContextDensity(outMetrics);"), 3, android)
            body = squeeze(method(joined, "private void dsaApplyContextDensity("))
            self.assertIn("if (mResources == null) { return; }", body, android)
            self.assertIn("final Configuration config = mResources.getConfiguration();", body)
            self.assertIn("dsaApplyDensity(outMetrics, config.densityDpi);", body)
            expected = squeeze("""
                static void dsaApplyDensity(DisplayMetrics metrics, int densityDpi) {
                    final int from = metrics.noncompatDensityDpi;
                    if (densityDpi <= Configuration.DENSITY_DPI_UNDEFINED
                            || densityDpi >= Configuration.DENSITY_DPI_ANY
                            || from <= 0 || densityDpi == from) {
                        return;
                    }
                    final float ratio = (float) densityDpi / from;
                    final boolean compatScaled = metrics.densityDpi != from
                            || metrics.density != metrics.noncompatDensity;
                    metrics.noncompatDensityDpi = densityDpi;
                    metrics.noncompatDensity = densityDpi * DisplayMetrics.DENSITY_DEFAULT_SCALE;
                    metrics.noncompatScaledDensity *= ratio;
                    if (compatScaled) {
                        metrics.densityDpi = (int) (metrics.densityDpi * ratio + .5f);
                        metrics.density *= ratio;
                        metrics.scaledDensity *= ratio;
                    } else {
                        metrics.densityDpi = densityDpi;
                        metrics.density = metrics.noncompatDensity;
                        metrics.scaledDensity = metrics.noncompatScaledDensity;
                    }
                }""")
            # The patch adds the method; its last two closing braces are lines the diff shares
            # with the end of the method before it.
            self.assertIn("    static void dsaApplyDensity(", joined, android)
            self.assertEqual(squeeze(method(patched(patch(android), DISPLAY),
                                            "static void dsaApplyDensity(")), expected, android)
            # Nothing else in Display changes: only lines are added.
            self.assertEqual(removed(patch(android), DISPLAY), [], android)

    def test_fr4_a_display_at_262_dpi_read_from_a_task_at_164_reports_164(self):
        metrics = Metrics(262)
        apply_density(metrics, monitor_density(125))
        self.assertEqual(metrics.densityDpi, 164)
        self.assertEqual(metrics.noncompatDensityDpi, 164)
        self.assertAlmostEqual(metrics.density, 1.025)
        self.assertAlmostEqual(metrics.scaledDensity, 1.025)
        # The text size follows the same ratio: font scale 1.2 stays 1.2 times the density.
        metrics = Metrics(262, font_scale=1.2)
        apply_density(metrics, 164)
        self.assertAlmostEqual(metrics.scaledDensity / metrics.density, 1.2)

    def test_fr4_a_display_read_where_the_task_has_the_displays_density_is_unchanged(self):
        # System scaling, an app on a monitor of the main monitor's scale, a Display without
        # resources (undefined density): what DisplayInfo gave stays.
        for density in (262, 0):
            metrics = Metrics(262)
            before = dict(vars(metrics))
            apply_density(metrics, density)
            self.assertEqual(vars(metrics), before, density)

    def test_fr4_a_compatibility_scaled_display_keeps_its_scale_at_the_tasks_density(self):
        metrics = Metrics(262, compat=0.5)
        apply_density(metrics, 164)
        self.assertEqual(metrics.noncompatDensityDpi, 164)
        self.assertEqual(metrics.densityDpi, 82)
        self.assertAlmostEqual(metrics.density, 1.025 * 0.5)

    def test_fr4_a_change_of_density_alone_is_reported_as_a_change_of_the_display(self):
        for android in VERSIONS:
            joined = added(patch(android), EVENTS)
            self.assertIn("return !areConfigurationsEqualForDisplay(postChangedConfig, "
                          "preChangedConfig)\n                || dsaDensityChanged("
                          "postChangedConfig, preChangedConfig);", joined, android)
            self.assertIn("return newConfig.densityDpi != oldConfig.densityDpi;", joined)
            self.assertEqual(removed(patch(android), EVENTS),
                             ["        return !areConfigurationsEqualForDisplay(postChangedConfig, "
                              "preChangedConfig);"], android)
        task_262 = dict(DISPLAY_AREA)
        task_164 = dict(DISPLAY_AREA, densityDpi=164)
        self.assertTrue(reports_display_change(task_262, task_164))
        # A task resize that changes neither the max bounds nor the density stays quiet.
        self.assertFalse(reports_display_change(task_262, dict(task_262)))

    def test_fr4_an_apps_window_context_takes_the_density_of_the_task_its_process_follows(self):
        for android in VERSIONS:
            joined = added(patch(android), CONTEXTS)
            self.assertIn("final Configuration config = dsaWithProcessDensity("
                          "mContainer.getConfiguration(), dc);", joined, android)
            self.assertEqual(removed(patch(android), CONTEXTS),
                             ["            final Configuration config = "
                              "mContainer.getConfiguration();"], android)
            follows = squeeze(method(joined, "boolean dsaFollowsTask()"))
            self.assertIn("mType >= android.view.WindowManager.LayoutParams."
                          "FIRST_APPLICATION_WINDOW && mType <= android.view.WindowManager."
                          "LayoutParams.LAST_APPLICATION_WINDOW", follows, android)
            process = squeeze(method(joined, "private Configuration dsaWithProcessDensity("))
            self.assertIn("if (!dsaFollowsTask()) { return config; } return dsaWithDensity("
                          "config, mWpc.dsaTaskDensityDpi(dc));", process, android)
            density = squeeze(method(joined, "static Configuration dsaWithDensity("))
            self.assertIn("if (densityDpi <= Configuration.DENSITY_DPI_UNDEFINED || from <= 0 "
                          "|| densityDpi == from) { return config; }", density, android)
            self.assertIn("final Configuration adjusted = new Configuration(config);", density)
            for key in ("screenWidthDp", "screenHeightDp", "smallestScreenWidthDp"):
                self.assertIn(f"adjusted.{key} = dsaDpAt(config.{key}, from, densityDpi);",
                              density)
            self.assertIn("return dp <= 0 ? dp : (int) ((long) dp * from / to);", joined)
            # Added by the patch, and closed by a brace the diff shares with the method before.
            self.assertIn("    int dsaTaskDensityDpi(", added(patch(android), PROCESS), android)
            task = squeeze(method(patched(patch(android), PROCESS), "int dsaTaskDensityDpi("))
            self.assertIn("final ActivityRecord activity = mConfigActivityRecord; if (activity "
                          "== null || activity.mDisplayContent != dc) { return 0; }", task)
            self.assertIn("return mLastReportedConfiguration.densityDpi;", task, android)

    def test_fr4_a_process_given_another_density_resends_its_window_contexts(self):
        for android in VERSIONS:
            joined = added(patch(android), PROCESS)
            self.assertIn("lastDensityDpi = mLastReportedConfiguration.densityDpi;", joined)
            self.assertIn("if (config.densityDpi != lastDensityDpi) {", joined, android)
            self.assertIn("wm.mWindowContextListenerController.dsaDispatchProcessDensity(this);",
                          joined, android)
            dispatch = squeeze(method(added(patch(android), CONTEXTS),
                                      "void dsaDispatchProcessDensity("))
            self.assertIn("if (l.mWpc == wpc && l.dsaFollowsTask() && l.getDisplayId() != "
                          "INVALID_DISPLAY) { l.dispatchWindowContextInfoChange(); }", dispatch)
            # The process's own configuration is set as before; nothing is taken out.
            self.assertEqual(removed(patch(android), PROCESS), [], android)

    def test_fr4_a_chromium_style_reader_in_a_task_moved_to_a_125_percent_monitor_gets_164_dpi_and_a_display_change(self):
        # Chromium 158 on Android 12 and later (PhysicalDisplayAndroid): a window context of
        # TYPE_APPLICATION made from the application context, the device scale factor from its
        # Resources.getDisplayMetrics().density, read again on its onConfigurationChanged and on
        # DisplayManager's onDisplayChanged; Display.getRealMetrics before Android 12.
        target = monitor_density(125)
        # On the 200% monitor the task, the process and the window context are all at 262.
        before = window_context_config(DISPLAY_AREA, TYPE_APPLICATION, 262, True)
        self.assertIs(before, DISPLAY_AREA)
        # Moved: the host gives the task 164, the process follows its activity and is given 164
        # (setLastReportedConfiguration), which resends the process's window contexts.
        after = window_context_config(DISPLAY_AREA, TYPE_APPLICATION, target, True)
        self.assertEqual(after["densityDpi"], 164)
        self.assertEqual(after["screenWidthDp"], 2501 * 262 // 164)
        self.assertEqual(after["maxBounds"], DISPLAY_AREA["maxBounds"])
        # The window context's resources take 164: the device scale factor is 164/160.
        self.assertAlmostEqual(after["densityDpi"] * DENSITY_DEFAULT_SCALE, 1.025)
        # Its configuration changed in density only, and the process reports that as a change
        # of the display: DisplayManager's listeners hear onDisplayChanged.
        self.assertTrue(reports_display_change(before, after))
        # Display.getRealMetrics through the app's context reports 164 as well.
        metrics = Metrics(262)
        apply_density(metrics, after["densityDpi"])
        self.assertEqual(metrics.densityDpi, 164)
        # Back on the 200% monitor: 262 again, and another display change.
        back = window_context_config(DISPLAY_AREA, TYPE_APPLICATION, 262, True)
        self.assertEqual(back["densityDpi"], 262)
        self.assertTrue(reports_display_change(after, back))

    def test_fr4_window_contexts_of_other_types_and_other_processes_keep_the_display_areas_density(self):
        for window_type in (TYPE_APPLICATION_OVERLAY, TYPE_INPUT_METHOD):
            self.assertIs(window_context_config(DISPLAY_AREA, window_type, 164, True),
                          DISPLAY_AREA, window_type)
        # A process that follows no activity on the display (a service, an input method).
        self.assertIs(window_context_config(DISPLAY_AREA, TYPE_APPLICATION, 164, False),
                      DISPLAY_AREA)
        # A task scaled the system way keeps the display's density: nothing changes.
        self.assertIs(window_context_config(DISPLAY_AREA, TYPE_APPLICATION, 262, True),
                      DISPLAY_AREA)

    def test_fr4_nothing_polls_or_waits(self):
        # The change rides on the configuration the window manager already sends: no timer,
        # no handler post, no thread.
        for android in VERSIONS:
            joined = added(patch(android))
            for word in ("postDelayed", "Handler", "Thread", "sleep", "Timer", "schedule("):
                self.assertNotIn(word, joined, (android, word))

    def test_fr4_both_versions_make_the_same_change(self):
        for path in FILES:
            self.assertEqual(added(patch("android16"), path), added(patch("android17"), path), path)
            self.assertEqual(removed(patch("android16"), path), removed(patch("android17"), path),
                             path)

    def test_fr4_every_hunk_line_starts_with_a_diff_marker(self):
        for android in VERSIONS:
            in_hunk = False
            for line in patch(android).splitlines():
                if line.startswith("@@"):
                    in_hunk = True
                elif line.startswith("diff --git"):
                    in_hunk = False
                elif in_hunk:
                    self.assertIn(line[:1], (" ", "+", "-"), (android, line))

    def test_fr4_the_patch_names_the_commit_it_was_made_for(self):
        for android, commit in COMMITS.items():
            self.assertIn(f"Applies to frameworks/base at {commit}", patch(android), android)
            self.assertIn("after 0020", patch(android), android)

    def test_fr4_no_em_dash(self):
        for android in VERSIONS:
            self.assertNotIn(chr(0x2014), patch(android), android)


if __name__ == "__main__":
    unittest.main()
