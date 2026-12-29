"""Tests for the frameworks/base patch that lets the process of the notification assistant and the
text classifier (android.ext.services) end while the device rests (0061, in services.jar).

Both were bound for as long as Android ran. Whether the patches apply to the pinned source is
checked by .github/scripts/framework/check-patches.sh in the framework build; these tests check
what they change."""

import re
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
VERSIONS = ("android16", "android17")
NOTIFICATIONS = "services/core/java/com/android/server/notification/NotificationManagerService.java"
CLASSIFIER = "services/core/java/com/android/server/textclassifier/TextClassificationManagerService.java"


def patch(android):
    found = list((HERE / "patches/frameworks/base" / android).glob("0061-*.patch"))
    assert len(found) == 1, android
    return found[0].read_text(encoding="utf-8").replace("\r\n", "\n")


def added(android):
    files = {}
    path = None
    for line in patch(android).splitlines():
        if line.startswith("+++ b/"):
            path = line[len("+++ b/"):]
        elif path and line.startswith("+"):
            files.setdefault(path, []).append(line[1:])
    return {name: "\n".join(lines) for name, lines in files.items()}


class RestingAssistantTests(unittest.TestCase):
    def test_nfr1_both_releases_let_go_of_the_assistant_alike(self):
        self.assertEqual(added("android16")[NOTIFICATIONS], added("android17")[NOTIFICATIONS])
        for android in VERSIONS:
            self.assertEqual(set(added(android)), {NOTIFICATIONS, CLASSIFIER}, android)

    def test_nfr1_the_assistant_and_the_classifier_are_let_go_of_when_the_device_rests(self):
        for android in VERSIONS:
            files = added(android)
            self.assertIn("DsaOnCallServices.addHolder(mAssistants::dsaLetGo);", files[NOTIFICATIONS], android)
            self.assertIn("setComponentState(info.component, info.userid, false);", files[NOTIFICATIONS], android)
            self.assertIn("DsaOnCallServices.addHolder(mManagerService::dsaLetGoOfServices);", files[CLASSIFIER],
                          android)
            self.assertIn("serviceState.unbindIfBoundLocked();", files[CLASSIFIER], android)

    def test_nfr1_the_next_notification_binds_the_assistant_and_is_told_to_it(self):
        for android in VERSIONS:
            text = patch(android)
            self.assertRegex(text, r"\+                mAssistants\.dsaTakeAgainLocked\(r\);\n"
                                   r"                 if \(mAssistants\.isEnabled\(\)\) \{", android)
            source = added(android)[NOTIFICATIONS]
            self.assertIn("setComponentState(one.first, one.second, true);", source, android)
            self.assertIn("mDsaUnheard.add(r.getKey());", source, android)
            # Told once it is there, whether the notification is posted by then or not.
            self.assertRegex(text, r"             mListeners\.registerGuestService\(info\);\n"
                                   r"\+            dsaTellUnheard\(info\);", android)
            for place in ("mEnqueuedNotifications", "mNotificationList"):
                self.assertIn(f"findNotificationByListLocked({place}, key)", source, android)

    def test_nfr1_an_assistant_at_work_and_a_request_that_waits_are_kept(self):
        for android in VERSIONS:
            files = added(android)
            self.assertIn("mDsaLastEnqueued < DSA_AT_WORK_MILLIS", files[NOTIFICATIONS], android)
            self.assertIn("!serviceState.mPendingRequests.isEmpty()", files[CLASSIFIER], android)
            for name, source in files.items():
                self.assertNotRegex(source, r"postDelayed|sendMessageDelayed", f"{android} {name}")

    def test_nfr1_a_classifier_that_was_let_go_of_is_not_taken_for_a_lost_one(self):
        # Android 17 fails a request when the classifier has been gone for ten seconds.
        source = added("android17")[CLASSIFIER]
        self.assertIn("&& !serviceState.mDsaLetGo) {", source)
        self.assertIn("if (service != null) mDsaLetGo = false;", source)
        self.assertIsNone(re.search("mDsaLetGo", added("android16")[CLASSIFIER]))


if __name__ == "__main__":
    unittest.main()
