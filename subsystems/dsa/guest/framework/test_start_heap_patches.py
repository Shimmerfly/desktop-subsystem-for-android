"""Tests for the framework patch that puts the heap's collections off while Android starts.

They also compile its class by itself and run it with a stand-in for ART's runtime."""

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_services_beside_patches import ANDROIDS, SERVER, changes, patch

HEAP = "core/java/com/android/internal/os/DsaStartHeap.java"
ZYGOTE = "core/java/com/android/internal/os/ZygoteInit.java"
ACTIVITIES = "services/core/java/com/android/server/am/ActivityManagerService.java"

STUBS = {
    "android/annotation/Nullable.java": "package android.annotation; public @interface Nullable {}",
    "android/util/Slog.java":
        "package android.util; public class Slog { public static int w(String t, String m, Throwable e) { return 0; }"
        " public static int wtf(String t, String m, Throwable e) { throw new AssertionError(e); } }",
    "android/os/SystemProperties.java":
        "package android.os; public class SystemProperties { public static String value = \"\";"
        " public static String get(String k) { return k.equals(\"ro.boot.hardware.dsa_start_collects\") ? value : \"\"; } }",
    "dalvik/system/VMRuntime.java": """
package dalvik.system;
public class VMRuntime {
    private static final VMRuntime THE = new VMRuntime();
    public static final StringBuffer calls = new StringBuffer();
    public static VMRuntime getRuntime() { return THE; }
    public void startHeapTaskProcessor() { calls.append("start "); }
    public void stopHeapTaskProcessor() { calls.append("stop "); }
    public void runHeapTasks() { calls.append("run@" + Thread.currentThread().getName() + " ");
        synchronized (calls) { calls.notifyAll(); } }
}
""",
}

PROGRAM = """
import android.os.SystemProperties;
import com.android.internal.os.DsaStartHeap;
import dalvik.system.VMRuntime;

public class Held {
    static void check(String expected) {
        if (!VMRuntime.calls.toString().equals(expected)) throw new AssertionError(VMRuntime.calls.toString());
    }

    public static void main(String[] args) throws Exception {
        DsaStartHeap.release();
        check("");
        SystemProperties.value = "1";
        DsaStartHeap.hold();
        DsaStartHeap.release();
        check("");
        SystemProperties.value = "";
        // What the zygote holds back is none of its child's, whose heap thread is another.
        DsaStartHeap.holdUntilFork();
        DsaStartHeap.release();
        check("stop ");
        DsaStartHeap.hold();
        DsaStartHeap.hold();
        check("stop stop ");
        synchronized (VMRuntime.calls) {
            DsaStartHeap.release();
            DsaStartHeap.release();
            while (VMRuntime.calls.indexOf("run") < 0) VMRuntime.calls.wait();
        }
        check("stop stop start run@HeapTaskDaemon ");
        System.out.println("all held");
    }
}
"""


class StartHeapPatchTests(unittest.TestCase):
    def test_nfr4_both_versions_make_the_same_change(self):
        both = [changes(patch(android, "0065")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        self.assertEqual(set(both[0]), {HEAP, ZYGOTE, SERVER, ACTIVITIES})
        for path, (_, removed) in both[0].items():
            self.assertEqual(removed, "", path)

    def test_nfr4_the_zygote_holds_before_its_preload_and_only_with_the_fork_behind_it(self):
        text = patch("android17", "0065")
        part = text[text.index(f"+++ b/{ZYGOTE}"):]
        self.assertLess(part.index("DsaStartHeap.holdUntilFork();"), part.index(" preload(bootTimingsTraceLog);"))
        self.assertIn("if (startSystemServer) {", changes(text)[ZYGOTE][0])

    def test_nfr1_what_the_start_leaves_is_collected_as_android_has_booted(self):
        text = patch("android17", "0065")
        part = text[text.index(f"+++ b/{ACTIVITIES}"):]
        self.assertLess(part.index('SystemProperties.set("sys.boot_completed", "1");'),
                        part.index("+            DsaStartHeap.release();"))
        # An event ends it, no time.
        self.assertNotRegex("".join(added for added, _ in changes(text).values()), r"sleep\(|Delayed|Timer")

    def test_nfr1_the_heap_has_its_thread_again_after_the_start(self):
        if shutil.which("javac") is None and not os.environ.get("CI"):
            self.skipTest("there is no JDK here")
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            files = {**STUBS, "com/android/internal/os/DsaStartHeap.java": changes(patch("android17", "0065"))[HEAP][0],
                     "Held.java": PROGRAM}
            for name, text in files.items():
                (tmp / name).parent.mkdir(parents=True, exist_ok=True)
                (tmp / name).write_text(text, encoding="utf-8")
            subprocess.run(["javac", "-encoding", "UTF-8", "-d", str(tmp / "out"),
                            *(str(tmp / name) for name in files)], check=True)
            ran = subprocess.run(["java", "-cp", str(tmp / "out"), "Held"], capture_output=True, text=True, timeout=60)
            self.assertEqual((ran.returncode, ran.stdout.strip()), (0, "all held"), ran.stderr)


if __name__ == "__main__":
    unittest.main()
