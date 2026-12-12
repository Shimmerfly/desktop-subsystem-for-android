"""Tests for the framework patch that decides the code at timeout for each required package
verifier (0018, in services.jar).

The guest's agent is a required package verifier, which asks the host whether the computer's
install policy allows each install. Android gives all the required verifiers of an install one
code at timeout, so refusing an install the agent had not answered in time refused one whose
Google Play Protect answer came late too. VerifyingSession now gives the agent (its package name
and the platform's certificate, as the image signs it) a refusal, and every other required
verifier Android's own code, worked out without the ensure_verify_apps the agent sets itself.
Whether the patch applies to the pinned source, after 0017, is checked by
.github/scripts/framework/check-patches.sh in the framework build; these tests check what it
changes, for every Android release DSA ships."""

import json
import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[2]
BASE = HERE / "patches/frameworks/base"
COMMITS = {"android16": "45034f0663f960d9ee5fb0a101a4732b71f6e2f4",
           "android17": "94b4c163b7dfe5ce3607f7bb8456f9573f7de57d"}
SESSION = "services/core/java/com/android/server/pm/VerifyingSession.java"
AGENT_MANIFEST = REPO / "dsa/guest/agent/src/main/AndroidManifest.xml"


def versions():
    """Every Android release DSA ships an image of, as dsa/android-versions.json lists them."""
    majors = json.loads((REPO / "dsa/android-versions.json").read_text(encoding="utf-8"))["supported_majors"]
    return [f"android{major}" for major in majors]


def patch(android, number="0018"):
    found = list((BASE / android).glob(f"{number}-*.patch"))
    assert len(found) == 1, (android, number)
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


def agent_package():
    """The guest agent's package name, as its manifest names it."""
    found = re.search(r'package="([^"]+)"', AGENT_MANIFEST.read_text(encoding="utf-8"))
    assert found, "the agent's package name"
    return found.group(1)


class VerifierTimeoutPatchTests(unittest.TestCase):
    def test_fr45_every_supported_android_has_the_patch(self):
        self.assertIn("android16", versions())
        self.assertIn("android17", versions())
        for android in versions():
            self.assertIn(android, COMMITS, f"{android} needs the patch and its pinned commit")
            headers = [l for l in patch(android).splitlines() if l.startswith(("--- ", "+++ "))]
            self.assertEqual(headers, [f"--- a/{SESSION}", f"+++ b/{SESSION}"], android)

    def test_fr45_the_agents_timeout_is_a_refusal(self):
        response = "\n".join([
            "             final PackageVerificationResponse response = new PackageVerificationResponse(",
            "-                    verificationCodeAtTimeout, requiredUid);",
            "+                    dsaIsAgent(snapshot, requiredVerifierPackage)",
            "+                            ? PackageManager.VERIFICATION_REJECT : verificationCodeAtTimeout,",
            "+                    requiredUid);",
            " ",
            "             startVerificationTimeoutCountdown(verificationId, streaming, response,",
        ])
        for android in versions():
            # Each required verifier's response at timeout is chosen for it: a refusal for the
            # agent, the platform's code for any other. It replaces the one line that gave every
            # required verifier the same code, and that response is what the timeout delivers.
            self.assertIn(response, patch(android), android)

    def test_fr45_the_agent_is_known_by_its_name_and_the_platforms_certificate(self):
        # The agent is the package the 0017 patch names (ComputerEngine.DSA_AGENT_PACKAGE), which
        # is the agent's package, and only when it is signed with the platform's certificate, as
        # the image signs it. Its name alone is not enough.
        declared = f'static final String DSA_AGENT_PACKAGE = "{agent_package()}";'
        for android in versions():
            self.assertIn(declared, added(patch(android, "0017")), android)
            session = added(patch(android), SESSION)
            agent = method(session, "private static boolean dsaIsAgent(Computer snapshot, String packageName) {")
            self.assertIn("if (!ComputerEngine.DSA_AGENT_PACKAGE.equals(packageName)) {\n"
                          "            return false;", agent, android)
            self.assertIn("snapshot.getPackage(PackageManagerService.PLATFORM_PACKAGE_NAME);", agent, android)
            self.assertIn("return agent != null && platform != null\n"
                          "                && PackageManagerServiceUtils.compareSignatures(platform.getSigningDetails(),\n"
                          "                        agent.getSigningDetails()) == PackageManager.SIGNATURE_MATCH;",
                          agent, android)

    def test_fr45_another_verifiers_timeout_keeps_the_platform_default(self):
        for android in versions():
            text = patch(android)
            session = added(text, SESSION)
            # The code every other verifier gets is worked out with Android's own branches (the
            # emergency install of a verifier updating itself, then the default); only the
            # default it reads is the one below.
            self.assertEqual(lines(text, "-", SESSION),
                             ["        } else if (getDefaultVerificationResponse() == PackageManager.VERIFICATION_ALLOW) {",
                              "                    verificationCodeAtTimeout, requiredUid);"], android)
            self.assertIn("} else if (dsaDefaultVerificationResponseOfOthers()\n"
                          "                == PackageManager.VERIFICATION_ALLOW) {", session, android)
            others = method(session, "private int dsaDefaultVerificationResponseOfOthers() {")
            # Only the agent's own ensure_verify_apps is left out: one a device or profile owner
            # sets still refuses, as on any Android.
            self.assertIn("getUserRestrictionSource(\n"
                          "                UserManager.ENSURE_VERIFY_APPS, getUser().getIdentifier());", others, android)
            self.assertIn("if ((sources & (UserManager.RESTRICTION_SOURCE_DEVICE_OWNER\n"
                          "                | UserManager.RESTRICTION_SOURCE_PROFILE_OWNER)) != 0) {\n"
                          "            return PackageManager.VERIFICATION_REJECT;", others, android)
            self.assertNotIn("RESTRICTION_SOURCE_SYSTEM", others, android)
            # Otherwise the platform's setting and its default, as getDefaultVerificationResponse.
            self.assertIn("return android.provider.Settings.Global.getInt(mPm.mContext.getContentResolver(),\n"
                          "                android.provider.Settings.Global.PACKAGE_VERIFIER_DEFAULT_RESPONSE,\n"
                          "                DEFAULT_VERIFICATION_RESPONSE);", others, android)

    def test_fr45_the_rest_of_verification_is_unchanged(self):
        for android in versions():
            session = added(patch(android), SESSION)
            # getDefaultVerificationResponse itself, which decides whether a streaming install's
            # shorter timeout applies, the waiting for every verifier and the handling of the
            # answers are not changed.
            for kept in ("getDefaultVerificationResponse()", "startVerificationTimeoutCountdown",
                         "mWaitForVerificationToComplete", "setVerifierResponse", "extendTimeout"):
                self.assertNotIn(kept, session, (android, kept))

    def test_fr45_both_versions_make_the_same_change(self):
        first, *others = versions()
        for android in others:
            self.assertEqual(added(patch(first), SESSION), added(patch(android), SESSION), android)
            self.assertEqual(lines(patch(first), "-", SESSION), lines(patch(android), "-", SESSION), android)

    def test_fr45_every_hunk_line_starts_with_a_diff_marker(self):
        for android in versions():
            in_hunk = False
            for line in patch(android).splitlines():
                if line.startswith("@@"):
                    in_hunk = True
                elif line.startswith("diff --git"):
                    in_hunk = False
                elif in_hunk:
                    self.assertIn(line[:1], (" ", "+", "-"), (android, line))

    def test_fr45_the_hunk_counts_match_their_lines(self):
        for android in versions():
            counts = None
            for line in patch(android).splitlines() + ["@@ end"]:
                if line.startswith(("@@", "diff --git")):
                    if counts:
                        self.assertEqual(counts[:2], counts[2:4], (android, counts[4]))
                    found = re.match(r"@@ -\d+,(\d+) \+\d+,(\d+) @@", line)
                    counts = [int(found.group(1)), int(found.group(2)), 0, 0, line] if found else None
                elif counts:
                    if line[:1] in (" ", "-"):
                        counts[2] += 1
                    if line[:1] in (" ", "+"):
                        counts[3] += 1

    def test_fr45_the_patch_names_the_commit_it_was_made_for(self):
        for android in versions():
            text = patch(android)
            self.assertIn(f"Applies to frameworks/base at\n{COMMITS[android]}", text, android)
            self.assertIn("after 0017", text, android)

    def test_fr45_no_em_dash(self):
        for android in versions():
            self.assertNotIn(chr(0x2014), patch(android), android)


if __name__ == "__main__":
    unittest.main()
