"""Tests for the framework patch that reads the APEXes' signatures on the threads that parse them.

The class that hands the answers over is compiled by itself and run: whoever scans gets what reading the
signature itself would have given it, and never goes on without it."""

import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

from test_services_beside_patches import ANDROIDS, changes, patch

PM = "services/core/java/com/android/server/pm/"
BESIDE = PM + "SigningDetailsBeside.java"

# What the class uses of Android, as little as it needs. The signature reader does what the test says.
STUBS = {
    "android/annotation/Nullable.java": "package android.annotation; public @interface Nullable {}",
    "android/content/pm/SigningDetails.java":
        "package android.content.pm; public class SigningDetails { public final String of;"
        " public SigningDetails(String of) { this.of = of; } }",
    "android/content/pm/parsing/result/ParseResult.java":
        "package android.content.pm.parsing.result; public interface ParseResult<T> { T getResult(); boolean isError(); }",
    "android/content/pm/parsing/result/ParseTypeImpl.java":
        "package android.content.pm.parsing.result; public class ParseTypeImpl {"
        " public static ParseTypeImpl forDefaultParsing() { return new ParseTypeImpl(); } }",
    "com/android/internal/pm/parsing/pkg/ParsedPackage.java":
        "package com.android.internal.pm.parsing.pkg; public class ParsedPackage { public String path;"
        " public ParsedPackage(String path) { this.path = path; }"
        " public String getBaseApkPath() { return path; } public boolean isStaticSharedLibrary() { return false; }"
        " public int getTargetSdkVersion() { return 37; } public String[] getSplitCodePaths() { return null; }"
        # Two packages that look alike are still two packages.
        " public boolean equals(Object o) { return true; } public int hashCode() { return 1; } }",
    "com/android/internal/pm/pkg/parsing/ParsingPackageUtils.java":
        "package com.android.internal.pm.pkg.parsing; import android.content.pm.SigningDetails;"
        " import android.content.pm.parsing.result.*; public class ParsingPackageUtils {"
        " public interface Reader { ParseResult<SigningDetails> read(ParseTypeImpl input, String path, boolean skip); }"
        " public static volatile Reader reader;"
        " public static ParseResult<SigningDetails> getSigningDetails(ParseTypeImpl input, String path,"
        " boolean library, int sdk, String[] splits, boolean skip) { return reader.read(input, path, skip); } }",
}

PROGRAM = """
package com.android.server.pm;

import android.content.pm.SigningDetails;
import android.content.pm.parsing.result.ParseResult;

import com.android.internal.pm.parsing.pkg.ParsedPackage;
import com.android.internal.pm.pkg.parsing.ParsingPackageUtils;

import java.util.Collections;
import java.util.IdentityHashMap;
import java.util.Set;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

public class Signatures {
    static void check(boolean met, String what) {
        if (!met) {
            throw new AssertionError(what);
        }
    }

    static ParseResult<SigningDetails> answer(String of, boolean error) {
        return new ParseResult<>() {
            public SigningDetails getResult() {
                return new SigningDetails(of);
            }

            public boolean isError() {
                return error;
            }
        };
    }

    static void eachPackageGetsItsOwnAnswerFromAnotherThread(ExecutorService threads) {
        SigningDetailsBeside beside = new SigningDetailsBeside();
        Thread scanning = Thread.currentThread();
        Set<Object> inputs = Collections.synchronizedSet(Collections.newSetFromMap(new IdentityHashMap<>()));
        ParsingPackageUtils.reader = (input, path, skip) -> {
            check(Thread.currentThread() != scanning, "read by the thread that scans");
            check(inputs.add(input), "one input for two packages");
            return answer(path + skip, false);
        };
        ParsedPackage[] packages = new ParsedPackage[58];
        for (int i = 0; i < packages.length; i++) {
            packages[i] = new ParsedPackage("apex" + i);
            beside.ask(threads, packages[i], i % 2 == 0);
        }
        for (int i = packages.length - 1; i >= 0; i--) {
            String of = beside.take(packages[i], i % 2 == 0).getResult().of;
            check(of.equals("apex" + i + (i % 2 == 0)), of);
            check(beside.take(packages[i], i % 2 == 0) == null, "one answer was given twice");
        }
    }

    static void whoTakesWaitsForTheAnswer(ExecutorService threads) throws Exception {
        SigningDetailsBeside beside = new SigningDetailsBeside();
        CountDownLatch mayEnd = new CountDownLatch(1);
        ParsingPackageUtils.reader = (input, path, skip) -> {
            try {
                mayEnd.await();
            } catch (InterruptedException e) {
                throw new AssertionError(e);
            }
            return answer(path, false);
        };
        ParsedPackage pkg = new ParsedPackage("slow");
        beside.ask(threads, pkg, true);
        // What the scan makes of the package meanwhile is not what is read.
        pkg.path = "changed";
        String[] got = new String[1];
        Thread scan = new Thread(() -> got[0] = beside.take(pkg, true).getResult().of);
        scan.start();
        while (scan.getState() != Thread.State.WAITING) {
            check(scan.isAlive(), "the scan went on without the answer");
            Thread.onSpinWait();
        }
        check(got[0] == null, "an answer before there was one");
        mayEnd.countDown();
        scan.join();
        check("slow".equals(got[0]), got[0]);
    }

    static void aFailureIsTheSameOne(ExecutorService threads) {
        SigningDetailsBeside beside = new SigningDetailsBeside();
        ParsedPackage bad = new ParsedPackage("bad");
        ParsingPackageUtils.reader = (input, path, skip) -> answer(path, true);
        beside.ask(threads, bad, false);
        check(beside.take(bad, false).isError(), "an error was lost");
        for (Throwable thrown : new Throwable[] {new IllegalArgumentException("no"), new OutOfMemoryError("no")}) {
            ParsingPackageUtils.reader = (input, path, skip) -> {
                if (thrown instanceof Error) {
                    throw (Error) thrown;
                }
                throw (RuntimeException) thrown;
            };
            beside.ask(threads, bad, false);
            Throwable got = null;
            try {
                beside.take(bad, false);
            } catch (Throwable e) {
                got = e;
            }
            check(got == thrown, "another failure than the reader's: " + got);
        }
    }

    static void anotherCheckIsNoAnswer(ExecutorService threads) {
        SigningDetailsBeside beside = new SigningDetailsBeside();
        ParsingPackageUtils.reader = (input, path, skip) -> answer(path, false);
        ParsedPackage pkg = new ParsedPackage("apex");
        check(beside.take(pkg, true) == null, "an answer nobody asked for");
        beside.ask(threads, pkg, true);
        check(beside.take(pkg, false) == null, "a file that was not verified passed for one that was");
        beside.ask(threads, pkg, true);
        beside.clear();
        check(beside.take(pkg, true) == null, "an answer was kept");
    }

    public static void main(String[] args) throws Exception {
        ExecutorService threads = Executors.newFixedThreadPool(4);
        eachPackageGetsItsOwnAnswerFromAnotherThread(threads);
        whoTakesWaitsForTheAnswer(threads);
        aFailureIsTheSameOne(threads);
        anotherCheckIsNoAnswer(threads);
        threads.shutdown();
        System.out.println("all held");
    }
}
"""


class ApexSignaturesPatchTests(unittest.TestCase):
    def test_nfr4_both_versions_make_the_same_change(self):
        both = [changes(patch(android, "0078")) for android in ANDROIDS]
        self.assertEqual(both[0], both[1])
        self.assertEqual(set(both[0]), {BESIDE, PM + "InstallPackageHelper.java", PM + "ScanPackageUtils.java"})

    def test_nfr4_an_apex_is_checked_as_the_scan_asks(self):
        for android in ANDROIDS:
            text = patch(android, "0078")
            added, removed = changes(text)[PM + "InstallPackageHelper.java"]
            # The scan clears PARSE_IS_SYSTEM_DIR for an updated APEX, and skips the check of no other file.
            self.assertIn("parsingApexInfo.get(parseResult.scanFile).isFactory\n"
                          "                                && (parseFlags & ParsingPackageUtils.PARSE_IS_SYSTEM_DIR) != 0",
                          added)
            self.assertEqual(added.count("mSigningDetailsBeside.ask("), 1)
            self.assertIn("if (parseResult.throwable == null) {", added)
            self.assertEqual([line.strip() for line in removed.splitlines()], ["mPm.isPreNMR1Upgrade());"])

    def test_nfr4_the_scan_takes_the_answer_where_it_read_the_signature(self):
        for android in ANDROIDS:
            text = patch(android, "0078")
            part = text[text.index("+++ b/" + PM + "ScanPackageUtils.java"):]
            taken = part.index("beside.take(parsedPackage, skipVerify);")
            # Without an answer it reads the signature itself, and both ways end in Android's own look at the result.
            own = part.index("+                result = ParsingPackageUtils.getSigningDetails(input, parsedPackage, skipVerify);")
            self.assertLess(taken, own)
            self.assertLess(own, part.index("\n             if (result.isError()) {\n"))
            added, removed = changes(text)[PM + "ScanPackageUtils.java"]
            # What decides whether a signature is read at all is Android's own.
            for word in ("getLastModifiedTime", "forceCollect", "PackageManagerException("):
                self.assertNotIn(word, added + removed)

    def test_nfr4_who_scans_gets_what_reading_the_signature_gives(self):
        if shutil.which("javac") is None and not os.environ.get("CI"):
            self.skipTest("there is no JDK here")
        source = changes(patch("android17", "0078"))[BESIDE][0]
        with tempfile.TemporaryDirectory() as tmp:
            tmp = Path(tmp)
            files = {**STUBS, "com/android/server/pm/SigningDetailsBeside.java": source,
                     "com/android/server/pm/Signatures.java": PROGRAM}
            for name, text in files.items():
                (tmp / name).parent.mkdir(parents=True, exist_ok=True)
                (tmp / name).write_text(text, encoding="utf-8")
            subprocess.run(["javac", "-encoding", "UTF-8", "-d", str(tmp / "out"),
                            *(str(tmp / name) for name in files)], check=True)
            # A wait that never ends is a failure too.
            ran = subprocess.run(["java", "-ea", "-cp", str(tmp / "out"), "com.android.server.pm.Signatures"],
                                 capture_output=True, text=True, timeout=60)
            self.assertEqual((ran.returncode, ran.stdout.strip()), (0, "all held"), ran.stderr)


if __name__ == "__main__":
    unittest.main()
