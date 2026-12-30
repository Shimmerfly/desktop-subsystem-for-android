"""Tests for the framework patches that start services beside system_server's main thread.

One patch holds the way to do it (ServicesBeside), to which a later one adds a step's place, and which these tests also compile by itself and
run: what runs beside what, in which order the services end up, and what a failure does. The other
says which services start so; the tests hold it to the steps Android has, so none is dropped."""

import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
BASE = HERE / "patches/frameworks/base"
ANDROIDS = ("android16", "android17")
SERVER = "services/java/com/android/server/SystemServer.java"
MANAGER = "services/core/java/com/android/server/SystemServiceManager.java"
BESIDE = "services/core/java/com/android/server/ServicesBeside.java"

# Each step that starts beside the main thread, and its group.
STEPS = [
    ("network", "StartNetworkStatsService"),
    ("network", "StartNetworkPolicyManagerService"),
    ("wifi", "StartWifi"),
    ("wifi", "StartWifiScanning"),
    ("wifi", "StartWifiUsd"),
    ("wifi", "StartRttService"),
    ("wifi", "StartWifiAware"),
    ("wifi", "StartWifiP2P"),
    ("network", "StartPacProxyService"),
    ("network", "StartConnectivityService"),
    ("network", "StartVpnManagerService"),
    ("network", "StartVcnManagementService"),
    ("sound", "StartAudioService"),
]

# What ServicesBeside uses of Android, as little as it needs.
STUBS = {
    "android/annotation/NonNull.java": "package android.annotation; public @interface NonNull {}",
    "android/annotation/Nullable.java": "package android.annotation; public @interface Nullable {}",
    "com/android/internal/annotations/GuardedBy.java":
        "package com.android.internal.annotations; public @interface GuardedBy { String[] value(); }",
    "android/os/Process.java":
        "package android.os; public class Process { public static final int THREAD_PRIORITY_FOREGROUND = -2;"
        " public static void setThreadPriority(int p) {} }",
    "android/os/Looper.java":
        "package android.os; public class Looper { public static final ThreadLocal<String> HERE ="
        " new ThreadLocal<>(); public static void takeMainLooper() { HERE.set(\"main\"); } }",
    "android/util/Slog.java":
        "package android.util; public class Slog { public static int i(String t, String m) { return 0; }"
        " public static int e(String t, String m, Throwable e) { return 0; } }",
    "com/android/server/utils/TimingsTraceAndSlog.java":
        "package com.android.server.utils; public class TimingsTraceAndSlog {"
        " public static TimingsTraceAndSlog newAsyncLog() { return new TimingsTraceAndSlog(); }"
        " public void traceBegin(String n) {} public void traceEnd() {} }",
    "com/android/server/SystemService.java":
        "package com.android.server; public class SystemService { final String name;"
        " SystemService(String name) { this.name = name; } }",
}

PROGRAM = """
package com.android.server;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CountDownLatch;

public class Beside {
    static void check(boolean met, String what) {
        if (!met) {
            throw new AssertionError(what);
        }
    }

    static void await(CountDownLatch latch) {
        try {
            latch.await();
        } catch (InterruptedException e) {
            throw new AssertionError(e);
        }
    }

    static void groupsRunBesideEachOtherAndInOrder() {
        ServicesBeside beside = new ServicesBeside();
        CountDownLatch other = new CountDownLatch(1);
        List<String> order = new ArrayList<>();
        // The first group ends only if the second runs beside it.
        beside.add("a", "a1", 0, () -> {
            check("main".equals(android.os.Looper.HERE.get()), "no main looper");
            await(other);
            order.add("a1");
        });
        beside.add("b", "b1", 0, other::countDown);
        beside.add("a", "a2", 0, () -> order.add("a2"));
        beside.start();
        beside.join();
        check(order.equals(List.of("a1", "a2")), order.toString());
    }

    /** The main thread waits for a step that needs a lock the main thread held before. */
    static void aStepMayTakeAnyLock() {
        ServicesBeside beside = new ServicesBeside();
        Object lock = new Object();
        beside.add("a", "a1", 0, () -> {
            synchronized (lock) {
                check(beside.startedHere() != null, "a step's thread is not known");
            }
        });
        synchronized (lock) {
            beside.start();
        }
        beside.join();
    }

    static void theServicesKeepTheirPlaces() {
        ServicesBeside beside = new ServicesBeside();
        List<String> services = new ArrayList<>(List.of("m0", "m1", "m2"));
        beside.add("a", "a1", 1, () -> beside.startedHere().add(new SystemService("a1")));
        beside.add("b", "b1", 1, () -> beside.startedHere().add(new SystemService("b1")));
        beside.add("a", "a2", 2, () -> beside.startedHere().add(new SystemService("a2")));
        beside.start();
        beside.add("c", "c1", 3, () -> beside.startedHere().add(new SystemService("c1")));
        beside.start();
        check(beside.startedHere() == null, "this thread runs no step");
        List<ServicesBeside.Step> steps = beside.join();
        for (int i = steps.size() - 1; i >= 0; i--) {
            List<String> names = new ArrayList<>();
            steps.get(i).started.forEach(service -> names.add(service.name));
            services.addAll(steps.get(i).place, names);
        }
        check(services.equals(List.of("m0", "a1", "b1", "m1", "a2", "m2", "c1")), services.toString());
    }

    /** A step that starts before its turn is given the place of its turn, whether it has ended or not. */
    static void aStepStartedAheadHasThePlaceOfItsTurn() {
        for (boolean ended : new boolean[] {true, false}) {
            ServicesBeside beside = new ServicesBeside();
            CountDownLatch placed = new CountDownLatch(1);
            CountDownLatch done = new CountDownLatch(1);
            List<String> services = new ArrayList<>(List.of("m0"));
            beside.add("a", "ahead", 1, () -> {
                if (!ended) {
                    await(placed);
                }
                beside.startedHere().add(new SystemService("ahead"));
                done.countDown();
            });
            beside.add("b", "b1", 1, () -> beside.startedHere().add(new SystemService("b1")));
            beside.start();
            services.addAll(List.of("m1", "m2"));
            if (ended) {
                await(done);
            }
            beside.place("ahead", services.size());
            placed.countDown();
            services.add("m3");
            List<ServicesBeside.Step> steps = beside.join();
            for (int i = steps.size() - 1; i >= 0; i--) {
                List<String> names = new ArrayList<>();
                steps.get(i).started.forEach(service -> names.add(service.name));
                services.addAll(steps.get(i).place, names);
            }
            check(services.equals(List.of("m0", "b1", "m1", "m2", "ahead", "m3")), services.toString());
            try {
                beside.place("none", 0);
            } catch (IllegalStateException e) {
                continue;
            }
            check(false, "a step that is not there was placed");
        }
    }

    static void aFailureFailsTheStart() {
        ServicesBeside beside = new ServicesBeside();
        List<String> after = new ArrayList<>();
        beside.add("a", "bad", 0, () -> {
            throw new IllegalStateException("no");
        });
        beside.add("a", "never", 0, () -> after.add("never"));
        beside.start();
        try {
            beside.join();
        } catch (RuntimeException e) {
            check(e.getMessage().contains("bad") && e.getCause() instanceof IllegalStateException, "cause");
            check(after.isEmpty(), "went on after a failure");
            return;
        }
        check(false, "the failure was lost");
    }

    public static void main(String[] args) {
        groupsRunBesideEachOtherAndInOrder();
        aStepMayTakeAnyLock();
        theServicesKeepTheirPlaces();
        aStepStartedAheadHasThePlaceOfItsTurn();
        aFailureFailsTheStart();
        System.out.println("all held");
    }
}
"""


# The manager's own wait, in as much of the manager as it uses.
SEALED = """
package com.android.server;

import com.android.server.utils.TimingsTraceAndSlog;
import java.util.*;

public class Sealed {
    List<SystemService> mServices = new ArrayList<>();
    Set<String> mServiceClassnames = new HashSet<>();
    volatile ServicesBeside mBeside;

    %s

    public static void main(String[] args) {
        Sealed manager = new Sealed();
        manager.mServices.add(new SystemService("m0"));
        manager.mBeside = new ServicesBeside();
        manager.mBeside.add("a", "a1", 1,
                () -> manager.mBeside.startedHere().add(new SystemService("a1")));
        manager.mBeside.start();
        manager.waitForThoseBeside(new TimingsTraceAndSlog());
        Beside.check(manager.mServices.size() == 2, "the service is not there");
        // Android lets nobody add a service once all have started, and boot phases come after that.
        manager.mServices = Collections.unmodifiableList(manager.mServices);
        manager.mServiceClassnames = Collections.unmodifiableSet(manager.mServiceClassnames);
        boolean[] ran = {false};
        manager.mBeside = new ServicesBeside();
        manager.mBeside.add("b", "phase", 2, () -> ran[0] = true);
        manager.mBeside.start();
        manager.waitForThoseBeside(new TimingsTraceAndSlog());
        Beside.check(ran[0] && manager.mBeside == null, "the phase did not end");
        System.out.println("all held");
    }
}
"""


def patch(android, number):
    found = list((BASE / android).glob(f"{number}-*.patch"))
    assert len(found) == 1, (android, number, found)
    return found[0].read_text(encoding="utf-8")


def changes(text):
    """The added and the removed lines of each file."""
    files = {}
    for part in re.split(r"^diff --git ", text, flags=re.M)[1:]:
        path = re.search(r"^\+\+\+ b/(\S+)$", part, re.M)[1]
        body = part[part.index("\n@@ "):].splitlines()
        files[path] = tuple("\n".join(line[1:] for line in body if line.startswith(sign))
                            for sign in "+-")
    return files


def after(android, path, numbers):
    """The lines of `path` that the patches `numbers` leave, one run of lines for each place they touch,
    from the patches alone. A later patch changes the runs of the earlier."""
    runs = []
    for number in numbers:
        for part in re.split(r"^diff --git ", patch(android, number), flags=re.M)[1:]:
            if re.search(r"^\+\+\+ b/(\S+)$", part, re.M)[1] != path:
                continue
            for hunk in re.split(r"^@@ .*\n", part, flags=re.M)[1:]:
                lines = hunk.rstrip("\n").split("\n")
                old = [line[1:] for line in lines if line[:1] != "+"]
                new = [line[1:] for line in lines if line[:1] != "-"]
                for run in runs:
                    at = [i for i in range(len(run)) if run[i:i + len(old)] == old]
                    if at:
                        run[at[0]:at[0] + len(old)] = new
                        break
                else:
                    runs.append(new)
    return ["\n".join(run) + "\n" for run in runs]


class ServicesBesidePatchTests(unittest.TestCase):
    def test_nfr4_the_way_itself_is_the_same_in_both_versions(self):
        both = [changes(patch(android, "0051")) for android in ANDROIDS]
        self.assertEqual(set(both[0]), {
            BESIDE, MANAGER, "core/java/android/os/Looper.java",
            "core/java/com/android/internal/os/SystemServerClassLoaderFactory.java"})
        self.assertEqual(both[0], both[1])

    def test_nfr4_nothing_waits_for_a_time(self):
        for android in ANDROIDS:
            for number in ("0051", "0052", "0075"):
                for added, _ in changes(patch(android, number)).values():
                    self.assertNotRegex(added, r"sleep\(|postDelayed|wait\(\w|Timer|schedule\(")

    def test_nfr4_every_step_taken_from_the_main_thread_starts_beside_it(self):
        for android in ANDROIDS:
            with self.subTest(android=android):
                files = changes(patch(android, "0052"))
                self.assertEqual(set(files), {SERVER})
                added, removed = files[SERVER]
                steps = [step for step in STEPS
                         if android == "android16" or step[1] != "StartVcnManagementService"]
                self.assertEqual(
                    re.findall(r'startBeside\("(\w+)", "(\w+)"', added), steps)
                self.assertEqual(sorted(re.findall(r'traceBegin\("(\w+)"\)', removed)),
                                 sorted(step[1] for step in steps))
                # Every service class and name that left the main thread's steps is still there.
                for used in set(re.findall(r"\b[A-Z][A-Z0-9_]+_(?:CLASS|SERVICE)\b", removed)):
                    self.assertIn(used, added)

    def test_nfr4_only_the_main_thread_waits_and_before_adb_which_asks_first(self):
        for android in ANDROIDS:
            text = patch(android, "0052")
            wait = text.index("+            mSystemServiceManager.waitForThoseBeside(t);")
            self.assertGreater(wait, text.rindex("startThoseBeside"))
            # adb's step is the next one.
            self.assertEqual(re.search(r'traceBegin\("(\w+)"\)', text[wait:])[1], "StartAdbService")
            self.assertEqual(text.count("waitForThoseBeside"), 1)
            # No look-up waits: whoever looks may hold a lock the step needs.
            way = changes(patch(android, "0051"))
            self.assertEqual(sum(added.count(".wait()") for added, _ in way.values()), 1)
            self.assertIn("mLock.wait();", way[BESIDE][0][way[BESIDE][0].index("List<Step> join()"):])

    def test_nfr4_the_last_three_large_services_start_beside_each_other(self):
        self.assertEqual(changes(patch("android16", "0053")), changes(patch("android17", "0053")))
        text = patch("android17", "0053")
        added, removed = changes(text)[SERVER]
        self.assertEqual(re.findall(r'startBeside\("(\w+)", "(\w+)"', added), [
            ("safety", "StartSafetyCenterService"), ("search", "AppSearchModule"),
            ("health", "HealthConnectManagerService")])
        for service in re.findall(r"startService\((\w+)\)", removed):
            self.assertIn(f"startService({service})", added)
        # The wait is the last, before what the activity manager's start is handed.
        wait = text.index("+        mSystemServiceManager.waitForThoseBeside(t);")
        self.assertGreater(wait, text.rindex("startThoseBeside"))
        self.assertIn("propagate to the runnable below", text[wait:])

    def test_nfr4_the_sound_starts_with_the_network_and_keeps_its_place(self):
        for android in ANDROIDS:
            with self.subTest(android=android):
                files = changes(patch(android, "0075"))
                self.assertEqual(set(files), {SERVER, MANAGER, BESIDE})
                added, removed = files[SERVER]
                step = re.compile(r'startBeside\("sound", "StartAudioService", \(\) ->\n'
                                  r" +mSystemServiceManager\.startService\(AudioService\.Lifecycle\.class\)\);")
                self.assertRegex(added, step)
                self.assertRegex(removed, step)
                # A device that brings its own sound service starts it on the main thread, as before.
                self.assertRegex(added, r"if \(!isArc\) \{\n +mSystemServiceManager\." + step.pattern)
                text = patch(android, "0075")
                # It is among the groups of the network's turn, and its own turn gives it only the place.
                start = text.index('+                mSystemServiceManager.startBeside("sound"')
                together = text.index("             mSystemServiceManager.startThoseBeside();\n", start)
                place = text.index('+                mSystemServiceManager.placeBeside("StartAudioService");')
                self.assertTrue(start < together < place)
                self.assertNotIn("startThoseBeside", added)
                self.assertEqual(removed.count("startThoseBeside"), 1)

    def test_nfr4_the_sound_is_there_before_the_media_session_asks_for_it(self):
        """The media session and media router services register with the sound as they start."""
        for android in ANDROIDS:
            with self.subTest(android=android):
                # No later patch takes the wait away or moves it: it stays right before adb's step, and
                # Android starts the media session and router after that.
                wait = re.compile(r"mSystemServiceManager\.waitForThoseBeside\(t\);\n(?:.*\n){0,4}?"
                                  r' +t\.traceBegin\("StartAdbService"\);')
                numbers = [found.name[:4] for found in sorted((BASE / android).glob("*.patch"))
                           if SERVER in changes(found.read_text(encoding="utf-8")) and found.name[:4] >= "0052"]
                self.assertIn("0075", numbers)
                self.assertEqual(len(wait.findall("".join(after(android, SERVER, numbers)))), 1)
                for number in numbers:
                    removed = changes(patch(android, number))[SERVER][1]
                    self.assertNotIn("waitForThoseBeside", removed)
                    for later in ("StartMediaSessionService", "StartMediaRouterService", "StartAdbService"):
                        self.assertNotIn(later, removed)

    def test_nfr4_three_services_do_their_long_phase_beside_the_others(self):
        both = [changes(patch(android, "0054")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        added, removed = both[0][MANAGER]
        self.assertEqual(removed, "")
        self.assertEqual(re.findall(r'"([\w.]+)",\n +SystemService\.(\w+)', added), [
            ("com.android.server.NetworkStatsServiceInitializer", "PHASE_ACTIVITY_MANAGER_READY"),
            ("com.android.server.GestureLauncherService", "PHASE_THIRD_PARTY_APPS_CAN_START"),
            ("com.android.server.emergency.EmergencyAffordanceService", "PHASE_THIRD_PARTY_APPS_CAN_START")])
        # Each does its phase once, and the phase ends only with all.
        self.assertEqual(added.count("service.onBootPhase(phase)"), 1)
        self.assertIn("if (isPhaseBeside(service, phase)) continue;", added)
        for android in ANDROIDS:
            text = patch(android, "0054")
            wait = text.index("+            waitForThoseBeside(t);\n         } finally {")
            self.assertGreater(wait, text.index("+            startPhaseBeside(phase);"))

    def test_nfr4_four_services_do_their_part_of_the_finished_boot_beside_the_others(self):
        both = [changes(patch(android, "0056")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        self.assertEqual(set(both[0]), {MANAGER})
        added, removed = both[0][MANAGER]
        # The last entry goes on where it ended, and every service of before keeps its phase.
        self.assertEqual(removed.strip(), "SystemService.PHASE_THIRD_PARTY_APPS_CAN_START);")
        self.assertTrue(added.strip().startswith("SystemService.PHASE_THIRD_PARTY_APPS_CAN_START,"))
        moved = re.findall(r'"([\w.$]+)",\n +SystemService\.(\w+)', added)
        self.assertEqual(moved, [
            ("com.android.server.blob.BlobStoreManagerService", "PHASE_BOOT_COMPLETED"),
            ("com.android.server.SensorNotificationService", "PHASE_BOOT_COMPLETED"),
            ("com.android.server.app.GameManagerService$Lifecycle", "PHASE_BOOT_COMPLETED"),
            ("com.android.server.camera.CameraServiceProxy", "PHASE_BOOT_COMPLETED")])
        # A service has one phase in the table, and Map.of takes ten entries.
        before = re.findall(r'"([\w.$]+)",\n +SystemService\.', changes(patch("android17", "0054"))[MANAGER][0])
        names = before + [name for name, _ in moved]
        self.assertEqual(len(set(names)), len(names))
        self.assertLessEqual(len(names), 10)

    def test_nfr4_a_start_that_asks_too_early_fails_the_boot_test(self):
        """Android writes every look-up of a service that is not there."""
        lines = (HERE.parents[3] / ".github/scripts/kernel-boot/kernel-lines.tsv").read_text(encoding="utf-8")
        for name in ("netstats", "netpolicy", "connectivity", "servicediscovery", "ipsec", "wifi]"):
            self.assertIn(f"forbidden\tNo service published for: {name}\t", lines)

    def test_nfr4_a_start_beside_the_main_thread_leaves_what_the_main_thread_would(self):
        if shutil.which("javac") is None and not os.environ.get("CI"):
            self.skipTest("there is no JDK here")
        way = changes(patch("android17", "0051"))
        wait = re.search(r"    void waitForThoseBeside\(.*?\n    }\n", way[MANAGER][0], re.S)[0]
        wait = wait.replace("@NonNull ", "")
        self.assertEqual(changes(patch("android16", "0075"))[BESIDE], changes(patch("android17", "0075"))[BESIDE])
        [source] = after("android17", BESIDE, ("0051", "0075"))
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            files = {**STUBS, "com/android/server/ServicesBeside.java": source,
                     "com/android/server/Beside.java": PROGRAM,
                     "com/android/server/Sealed.java": SEALED % wait}
            for name, text in files.items():
                (tmp / name).parent.mkdir(parents=True, exist_ok=True)
                (tmp / name).write_text(text, encoding="utf-8")
            subprocess.run(["javac", "-encoding", "UTF-8", "-d", str(tmp / "out"),
                            *(str(tmp / name) for name in files)], check=True)
            for program in ("Beside", "Sealed"):
                # A wait that never ends is a failure too.
                ran = subprocess.run(["java", "-ea", "-cp", str(tmp / "out"), "com.android.server." + program],
                                     capture_output=True, text=True, timeout=60)
                self.assertEqual((ran.returncode, ran.stdout.strip()), (0, "all held"), ran.stderr)


if __name__ == "__main__":
    unittest.main()
