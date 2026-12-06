"""Tests for the framework patch that lets microG, and only microG, present Google's signature
(0017, in services.jar).

microG is the open source stand-in for Google Play services a user may install from its
official releases. Apps accept it only when the package manager reports Google's signature for
it, so ComputerEngine.generatePackageInfo shows Google's certificate in its place, but only for
a package signed by microG's official certificate alone that asks for it the way microG does
(FAKE_PACKAGE_SIGNATURE and its fake-signature meta-data), and only when the value it names is
Google's certificate. The guest's agent is shown the real signature. Whether the patch applies
to the pinned source, after 0016, is checked by .github/scripts/framework/check-patches.sh in
the framework build; these tests check what it changes, for every Android release DSA ships,
and that the values it records are the ones the host's core records."""

import json
import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = HERE / "patches/frameworks/base"
COMMITS = {"android16": "45034f0663f960d9ee5fb0a101a4732b71f6e2f4",
           "android17": "94b4c163b7dfe5ce3607f7bb8456f9573f7de57d"}
ENGINE = "services/core/java/com/android/server/pm/ComputerEngine.java"
FILTER = "services/core/java/com/android/server/pm/AppsFilterImpl.java"
CORE = REPO / "dsa/host/core/src/alt_stores.rs"


def versions():
    """Every Android release DSA ships an image of, as dsa/android-versions.json lists them."""
    majors = json.loads((REPO / "dsa/android-versions.json").read_text(encoding="utf-8"))["supported_majors"]
    return [f"android{major}" for major in majors]


def patch(android):
    found = list((BASE / android).glob("0017-*.patch"))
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


def core_value(name):
    """A string constant of the host's core (dsa/host/core/src/alt_stores.rs)."""
    found = re.search(rf'pub const {name}: &str =\s*"([^"]*)";', CORE.read_text(encoding="utf-8"))
    assert found, name
    return found.group(1)


class MicrogSignaturePatchTests(unittest.TestCase):
    def test_fr43_every_supported_android_has_the_patch(self):
        self.assertIn("android16", versions())
        self.assertIn("android17", versions())
        for android in versions():
            self.assertIn(android, COMMITS, f"{android} needs the patch and its pinned commit")
            headers = [l for l in patch(android).splitlines() if l.startswith(("--- ", "+++ "))]
            expected = [h for path in (FILTER, ENGINE) for h in (f"--- a/{path}", f"+++ b/{path}")]
            self.assertEqual(headers, expected, android)

    def test_fr43_only_microg_may_spoof_a_signature(self):
        microg = core_value("MICROG_CERTIFICATE_SHA256")
        google = core_value("GOOGLE_CERTIFICATE_SHA256")
        self.assertEqual(microg, "9bd06727e62796c0130eb6dab39b73157451582cbd138e86c468acc395d14165")
        self.assertEqual(google, "f0fd6c5b410f25cb25c3b53346c8972fae30f8ee7411df910480ad6b2d60db83")
        for android in versions():
            engine = added(patch(android), ENGINE)
            # The framework records the same values as the host.
            self.assertIn(f'static final String DSA_MICROG_CERTIFICATE_SHA256 =\n            "{microg}";',
                          engine, android)
            self.assertIn(f'static final String DSA_GOOGLE_CERTIFICATE_SHA256 =\n            "{google}";',
                          engine, android)
            self.assertIn(f'"{core_value("FAKE_SIGNATURE_PERMISSION")}"', engine, android)
            self.assertIn(f'"{core_value("FAKE_SIGNATURE_META_DATA")}"', engine, android)

            # Signed by microG's certificate, and by it alone.
            signed = method(engine, "static boolean dsaIsMicrogSigned(AndroidPackage p) {")
            self.assertIn("return signers != null && signers.length == 1\n"
                          "                && DSA_MICROG_CERTIFICATE_SHA256.equalsIgnoreCase(", signed, android)
            self.assertIn("computeSha256Digest(signers[0].toByteArray())", signed, android)

            # Asked for the way microG asks, and only Google's certificate is presented.
            fake = method(engine, "static Signature dsaFakeSignature(AndroidPackage p) {")
            self.assertIn("if (!dsaIsMicrogSigned(p)\n"
                          "                || !p.getRequestedPermissions().contains(DSA_FAKE_SIGNATURE_PERMISSION)) {\n"
                          "            return null;", fake, android)
            self.assertIn("metaData.getString(DSA_FAKE_SIGNATURE_META_DATA)", fake, android)
            self.assertIn("return DSA_GOOGLE_CERTIFICATE_SHA256.equalsIgnoreCase(", fake, android)
            self.assertIn("? fake : null;", fake, android)
            # A value that is not hex is refused, not a crash of the package manager.
            self.assertIn("} catch (IllegalArgumentException e) {\n            return null;", fake, android)

    def test_fr43_the_signature_is_presented_only_in_the_fields_asked_for(self):
        for android in versions():
            engine = added(patch(android), ENGINE)
            present = method(engine, "private static void dsaPresentSignature(PackageInfo info, Signature fake) {")
            self.assertIn("if (info.signatures != null) {\n            info.signatures = signatures;", present, android)
            self.assertIn("if (info.signingInfo != null) {", present, android)
            self.assertIn("new SigningInfo(new SigningDetails(signatures,", present, android)

    def test_fr43_the_agent_sees_the_real_signature(self):
        for android in versions():
            engine = added(patch(android), ENGINE)
            self.assertIn('static final String DSA_AGENT_PACKAGE = "io.github.thisisthepy.dsa.agent";', engine, android)
            agent = method(engine, "private boolean dsaCallerIsAgent(int callingUid) {")
            self.assertIn("UserHandle.getAppId(callingUid) == agent.getAppId()", agent, android)
            self.assertIn("if (dsaFake != null && !dsaCallerIsAgent(callingUid)) {\n"
                          "                dsaPresentSignature(packageInfo, dsaFake);", engine, android)

    def test_fr43_the_package_info_is_changed_only_after_it_is_made(self):
        for android in versions():
            text = patch(android)
            # Nothing of Android's own code is removed.
            self.assertEqual(lines(text, "-", ENGINE), [], android)
            self.assertEqual(lines(text, "-", FILTER), [], android)
            # The call is the last thing before the package info is returned.
            hunk = text.split("isAppMetadataVerified());\n                 }\n             }\n", 1)[1]
            self.assertTrue(hunk.startswith("+            // DSA: microG, and only microG"), android)

    def test_fr43_only_microg_is_made_queryable_by_every_app(self):
        for android in versions():
            queries = added(patch(android), FILTER)
            self.assertIn("|| (newPkg.isForceQueryable()\n"
                          "                                    && ComputerEngine.dsaIsMicrogSigned(newPkg))",
                          queries, android)

    def test_fr43_both_versions_make_the_same_change(self):
        first, *others = versions()
        for android in others:
            for path in (ENGINE, FILTER):
                self.assertEqual(added(patch(first), path), added(patch(android), path), (android, path))

    def test_fr43_every_hunk_line_starts_with_a_diff_marker(self):
        for android in versions():
            in_hunk = False
            for line in patch(android).splitlines():
                if line.startswith("@@"):
                    in_hunk = True
                elif line.startswith("diff --git"):
                    in_hunk = False
                elif in_hunk:
                    self.assertIn(line[:1], (" ", "+", "-"), (android, line))

    def test_fr43_the_patch_names_the_commit_it_was_made_for(self):
        for android in versions():
            text = patch(android)
            self.assertIn(f"Applies to frameworks/base at\n{COMMITS[android]}", text, android)
            self.assertIn("after 0016", text, android)

    def test_fr43_no_em_dash(self):
        for android in versions():
            self.assertNotIn(chr(0x2014), patch(android), android)


if __name__ == "__main__":
    unittest.main()
