"""Tests for the framework patches that keep what is known of the installed apps over an upgrade."""

import hashlib
import unittest

from test_services_beside_patches import ANDROIDS, BASE, changes, patch

PM = "services/core/java/com/android/server/pm/"


class InstalledAppsScanPatchTests(unittest.TestCase):
    def test_nfr4_both_versions_make_the_same_change(self):
        for number in ("0059", "0062"):
            both = [changes(patch(android, number)) for android in ANDROIDS]
            self.assertEqual(both[0], both[1], number)

    def test_nfr4_an_app_keeps_its_abis_only_when_nothing_they_come_from_changed(self):
        files = changes(patch("android17", "0059"))
        self.assertEqual(set(files), {PM + name for name in (
            "InitAppsHelper.java", "PackageManagerService.java", "ScanPackageUtils.java", "Settings.java")})
        keeps = files[PM + "ScanPackageUtils.java"][0]
        for condition in ("(scanFlags & SCAN_DSA_KEEP_ABIS) != 0", "ps != null",
                          "ps.getPathString().equals(parsedPackage.getPath())",
                          "ps.getLastModifiedTime() == getLastModifiedTime(parsedPackage)"):
            self.assertIn(condition, keeps)
        self.assertNotIn("||", keeps)
        # The code that derives them, Android's build of it and the ABIs of the device.
        self.assertIn('return "1 " + Build.ID + " " + String.join(",", Build.SUPPORTED_ABIS);',
                      files[PM + "Settings.java"][0])
        # Only the scan of the installed apps has the flag, never that of the image's own.
        scan, _ = files[PM + "InitAppsHelper.java"]
        self.assertIn("mScanFlags | SCAN_REQUIRE_KNOWN | mInstalledAppsScanFlags", scan)
        self.assertNotIn("mSystemScanFlags", scan)

    def test_nfr4_the_word_of_the_last_abis_is_written_only_as_an_upgrade_ends(self):
        added = changes(patch("android17", "0059"))[PM + "PackageManagerService.java"][0]
        self.assertIn("if (mIsUpgrade && VersionInfo.currentAbis().equals(ver.dsaAbis)) {", added)
        self.assertEqual(added.count("ver.dsaAbis = VersionInfo.currentAbis();"), 1)
        # Android's own place for it: beside the fingerprint, which only an upgrade writes.
        text = patch("android17", "0059")
        at = text.index("+                ver.dsaAbis = VersionInfo.currentAbis();")
        self.assertIn("                 ver.fingerprint = PackagePartitions.FINGERPRINT;", text[at - 120:at])

    def test_nfr4_a_change_of_how_abis_are_derived_raises_their_version(self):
        """currentAbis starts with 1 for the only patch to derivePackageAbi as it is now. Who changes that
        patch, or adds another, raises the number there and says so here."""
        derives = []
        for android in ANDROIDS:
            for file in sorted((BASE / android).glob("*.patch")):
                text = file.read_text(encoding="utf-8")
                for name in ("PackageAbiHelperImpl.java", "NativeLibraryHelper"):
                    if any(name in path for path in changes_of(text)):
                        lines = [line for line in text[text.index("\n@@ "):].split("\n")
                                 if line[:1] in ("+", "-") and line.strip()]
                        derives.append((file.name[:4], hashlib.sha256("\n".join(lines).encode()).hexdigest()[:16]))
        self.assertEqual(derives, [("0004", "157891648a45a589")] * 2)

    def test_nfr4_signatures_are_checked_as_before(self):
        for number in ("0059", "0062"):
            for added, removed in changes(patch("android17", number)).values():
                for word in ("skipVerify", "forceCollect", "getSigningDetails", "ApkSignatureVerifier"):
                    self.assertNotIn(word, added + removed)

    def test_nfr4_the_kept_results_go_with_the_parser_and_with_their_app(self):
        files = changes(patch("android17", "0062"))
        cacher, removed = files[PM + "parsing/PackageCacher.java"]
        # Reading, writing and removing look at the same place.
        self.assertEqual(cacher.count("cacheDirOf(packageFile)"), 3)
        self.assertEqual(removed.count("mCacheDir"), 3)
        self.assertNotIn("isCacheFileUpToDate", cacher + removed)
        kept, _ = files[PM + "PackageManagerServiceUtils.java"]
        self.assertIn("|| Objects.equals(appsCacheName, cacheDir.getName())) {", kept)

    def test_nfr4_only_a_start_that_parses_everything_has_more_threads(self):
        files = changes(patch("android17", "0062"))
        self.assertIn("mIsDeviceUpgrading || mPm.isFirstBoot()", files[PM + "InitAppsHelper.java"][0])
        threads, _ = files[PM + "ParallelPackageParser.java"]
        self.assertIn("DSA_MAX_THREADS_ALL_NEW = 8;", threads)
        self.assertIn(": MAX_THREADS;", threads)


def changes_of(text):
    return [line[6:] for line in text.splitlines() if line.startswith("+++ b/")]


if __name__ == "__main__":
    unittest.main()
