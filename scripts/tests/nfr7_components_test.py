# /// script
# requires-python = ">=3.11"
# ///
"""Tests for the licence rule on the components Cargo does not list (dsa/third-party.toml).

They load installer/generate-licenses.py and check its rule on made-up components, then
check the real dsa/third-party.toml against the real .csproj and Gradle files.
"""

import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
SCRIPT = REPO / "dsa/host/platform/windows/installer/generate-licenses.py"
spec = importlib.util.spec_from_file_location("generate_licenses", SCRIPT)
gl = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gl)

POLICY = {"allow": ["MIT", "Apache-2.0", "BSD-3-Clause"], "weak_copyleft": ["MS-RL"],
          "separate_program": ["GPL-2.0-only"]}


def component(**over):
    c = {"name": "thing", "license": "MIT", "part": "settings", "distribution": "linked",
         "source": "https://example.invalid/thing"}
    c.update(over)
    return c


MANIFEST = """\
[policy]
allow = ["MIT"]
weak_copyleft = []
separate_program = []

[[component]]
name = "WPF UI"
package = "WPF-UI"
version = "3.0.5"
license = "MIT"
part = "settings"
distribution = "linked"
source = "https://github.com/lepoco/wpfui"
"""


class ComponentRule(unittest.TestCase):
    def test_nfr7_permissive_licence_is_allowed(self):
        self.assertEqual(gl.component_problems(component(), POLICY), [])

    def test_nfr7_dual_licence_with_one_allowed_side_is_allowed(self):
        self.assertEqual(gl.component_problems(component(license="MIT OR GPL-3.0-only"), POLICY), [])

    def test_nfr7_licence_off_the_allow_list_is_rejected(self):
        problems = gl.component_problems(component(license="GPL-3.0-only"), POLICY)
        self.assertEqual(len(problems), 1)
        self.assertIn("not on the allow list", problems[0])

    def test_nfr7_gpl_linked_into_a_dsa_program_is_rejected(self):
        problems = gl.component_problems(component(license="GPL-2.0-only"), POLICY)
        self.assertIn("separate program", problems[0])

    def test_nfr7_gpl_separate_program_without_shipped_source_is_rejected(self):
        problems = gl.component_problems(
            component(license="GPL-2.0-only", distribution="separate-program"), POLICY)
        self.assertIn("source is shipped beside it", problems[0])

    def test_nfr7_gpl_separate_program_with_shipped_source_is_allowed(self):
        c = component(license="GPL-2.0-only", distribution="separate-program", shipped_source="notice.txt")
        self.assertEqual(gl.component_problems(c, POLICY), [])

    def test_nfr7_weak_copyleft_needs_an_unmodified_component(self):
        self.assertIn("unmodified", gl.component_problems(component(license="MS-RL"), POLICY)[0])
        self.assertEqual(gl.component_problems(component(license="MS-RL", modified=False), POLICY), [])

    def test_fr36_map_data_licences_are_only_for_data_with_its_attribution(self):
        policy = dict(POLICY, data=["CC-BY-4.0"])
        data = component(license="CC-BY-4.0", part="data", distribution="data", notice="Data by someone")
        self.assertEqual(gl.component_problems(data, policy), [])
        # Without the attribution the licence asks for.
        problems = gl.component_problems(dict(data, notice=""), policy)
        self.assertIn("attribution", problems[0])
        # Linked into a program.
        problems = gl.component_problems(dict(data, distribution="linked"), policy)
        self.assertIn("only for data", problems[0])

    def test_nfr7_component_without_a_source_is_rejected(self):
        problems = gl.component_problems(component(source=""), POLICY)
        self.assertIn("has no source", problems[0])


class ListedPackages(unittest.TestCase):
    def make(self, csproj: str) -> Path:
        root = Path(self.tmp.name)
        (root / "third-party.toml").write_text(MANIFEST, encoding="utf-8")
        (root / "app").mkdir()
        (root / "app/App.csproj").write_text(csproj, encoding="utf-8")
        return root

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()

    def tearDown(self):
        self.tmp.cleanup()

    def test_nfr7_listed_package_passes(self):
        root = self.make('<PackageReference Include="WPF-UI" Version="3.0.5" />')
        self.assertEqual(gl.check_components(root), [])

    def test_nfr7_unlisted_package_fails(self):
        root = self.make('<PackageReference Include="Newtonsoft.Json" Version="13.0.3" />')
        problems = gl.check_components(root)
        self.assertEqual(len(problems), 1)
        self.assertIn("Newtonsoft.Json 13.0.3 is not listed", problems[0])

    def test_nfr7_package_at_another_version_fails(self):
        root = self.make('<PackageReference Include="WPF-UI" Version="4.0.0" />')
        self.assertEqual(len(gl.check_components(root)), 1)

    def test_nfr7_test_projects_are_left_out(self):
        root = self.make("")
        (root / "app/App.Tests.csproj").write_text(
            '<PackageReference Include="xunit" Version="2.9.2" />', encoding="utf-8")
        self.assertEqual(gl.check_components(root), [])

    def test_nfr7_module_yaml_dependencies_are_checked_and_compile_only_or_test_left_out(self):
        root = self.make('<PackageReference Include="WPF-UI" Version="3.0.5" />')
        (root / "agent").mkdir()
        (root / "agent/module.yaml").write_text(
            "product: jvm/lib\n"
            "dependencies:\n"
            "  - ./hidden-api: compile-only\n"
            "  - io.github.thisisthepy.dsa:android-sdk:36: compile-only\n"
            "test-dependencies:\n"
            "  - junit:junit:4.13.2\n",
            encoding="utf-8",
        )
        self.assertEqual(gl.check_components(root), [])
        (root / "agent/module.yaml").write_text(
            "product: jvm/lib\n"
            "dependencies:\n"
            "  - com.example:unlisted:1.0.0\n",
            encoding="utf-8",
        )
        problems = gl.check_components(root)
        self.assertEqual(len(problems), 1)
        self.assertIn("com.example:unlisted 1.0.0 is not listed", problems[0])


class RealManifest(unittest.TestCase):
    def test_nfr6_master_notice_carries_the_trademark_notice(self):
        source = SCRIPT.read_text(encoding="utf-8")
        self.assertIn('"Android is a trademark of Google LLC."', source)
        self.assertIn("not affiliated with", source.replace('",\n        "', " "))

    def test_fr7_notices_carry_the_android_robot_attribution(self):
        attribution = ("The Android robot is reproduced or modified from work created and shared "
                       "by Google and used according to terms described in the Creative Commons 3.0 "
                       "Attribution License.")
        source = SCRIPT.read_text(encoding="utf-8")
        self.assertIn(attribution, " ".join(line.strip().strip('",') for line in source.splitlines()))
        robot = [c for c in gl.load_components(REPO / "dsa")["component"] if c["name"] == "Android robot"]
        self.assertEqual(len(robot), 1)
        self.assertEqual(robot[0]["license"], "CC-BY-3.0")
        self.assertEqual(robot[0]["notice"], attribution)
        self.assertIn(attribution, gl.components_notice(REPO / "dsa"))
        for readme in ("README.md", "docs/locales/README_ko.md"):
            text = " ".join((REPO / readme).read_text(encoding="utf-8").split())
            self.assertIn(attribution, text, readme)
        # The settings apps' About pages show it, from core's text or their string tables.
        two_lines = attribution.replace("by Google and", "by Google\nand")
        settings = REPO / "dsa/host/platform/windows/settings/DsaSettings"
        tables = sorted(settings.glob("Strings*.resx"))
        self.assertEqual(len(tables), 14)
        for table in tables:
            # A checkout with Windows line endings keeps the text the same.
            text = table.read_text(encoding="utf-8").replace("\r\n", "\n")
            self.assertIn(f"<value>{two_lines}</value>", text, table.name)
        self.assertIn("AboutRobotAttribution.Text",
                      (settings / "Pages/AboutPage.xaml").read_text(encoding="utf-8"))
        mac = REPO / "dsa/host/platform/macos/settings"
        self.assertIn('T("AboutRobotAttribution.Text")',
                      (mac / "Sources/DsaSettings/SystemPages.swift").read_text(encoding="utf-8"))
        catalog = json.loads((mac / "Resources/Localizable.xcstrings").read_text(encoding="utf-8"))
        texts = catalog["strings"]["AboutRobotAttribution.Text"]["localizations"]
        self.assertEqual(len(texts), 14)
        self.assertTrue(all(t["stringUnit"]["value"] == two_lines for t in texts.values()))
        self.assertIn("robot_head::ATTRIBUTION", (REPO / "dsa/host/platform/linux/settings/src/ui/status.rs")
                      .read_text(encoding="utf-8"))
        core = (REPO / "dsa/host/core/src/compositor/robot_head.rs").read_text(encoding="utf-8")
        self.assertIn("shared by Google\\nand used", core)

    def test_nfr7_every_shipped_component_follows_the_licence_rule(self):
        self.assertEqual(gl.check_components(REPO / "dsa"), [])

    def test_nfr7_kernel_source_notice_names_the_release_asset(self):
        tag = (REPO / "dsa/kernel/wsl-kernel.tag").read_text(encoding="utf-8").strip()
        notice = gl.kernel_source_notice(REPO / "dsa", "v1.2.3")
        self.assertIn(tag, notice)
        self.assertIn("/releases/download/v1.2.3/kernel-source.tar.gz", notice)
        # The source goes with the binary; no time-limited promise stands in for it.
        self.assertNotIn("three years", notice)
        self.assertNotIn("written offer", notice)

    def test_nfr7_kernel_source_notice_without_a_release_still_names_the_asset(self):
        self.assertIn("kernel-source.tar.gz", gl.kernel_source_notice(REPO / "dsa"))

    def test_nfr7_components_notice_lists_every_component(self):
        notice = gl.components_notice(REPO / "dsa")
        for c in gl.load_components(REPO / "dsa")["component"]:
            self.assertIn(c["name"], notice)


if __name__ == "__main__":
    unittest.main()
