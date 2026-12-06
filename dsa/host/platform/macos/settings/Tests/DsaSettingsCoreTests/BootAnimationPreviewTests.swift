import DsaSettingsCore
import XCTest

/// The About page's boot animation row: it runs the app window program inside DSA.app with the
/// argument that program takes for the preview, and its texts are there in every interface
/// language. That the program starts nothing is tested where it is written.
final class BootAnimationPreviewTests: XCTestCase {
    private var package: URL {
        URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    }

    /// The repository's dsa folder, from this package at dsa/host/platform/macos/settings.
    private var dsa: URL {
        package.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    }

    func test_fr17_the_row_runs_the_app_window_program_with_its_preview_argument() throws {
        let core = try String(contentsOf: dsa.appendingPathComponent("host/core/src/compositor/boot_splash.rs"),
                              encoding: .utf8)
        XCTAssertTrue(core.contains("pub const PREVIEW_ARGUMENT: &str = \"\(BootAnimationPreview.argument)\";"),
                      "the window program takes another argument for the preview")
        XCTAssertEqual(BootAnimationPreview.arguments, [BootAnimationPreview.argument])

        // The helper bundle the package puts the window host in.
        let build = try String(contentsOf: dsa.appendingPathComponent("host/platform/macos/packaging/build-app.sh"),
                               encoding: .utf8)
        XCTAssertTrue(build.contains("helper=\"$app/Contents/Helpers/DSA App Window.app\""))
        XCTAssertTrue(build.contains("cp \"$programs/dsa-app-window\" \"$helper/Contents/MacOS/\""))

        // Inside the DSA.app the settings app runs from, else the usual install place.
        let app = URL(fileURLWithPath: "/Volumes/Test/DSA.app")
        let inApp = "/Volumes/Test/DSA.app/Contents/Helpers/DSA App Window.app/Contents/MacOS/dsa-app-window"
        XCTAssertEqual(BootAnimationPreview.locate(appBundle: app, exists: { $0 == inApp }), inApp)
        XCTAssertEqual(BootAnimationPreview.locate(appBundle: app, exists: { _ in false }),
                       "/Applications/DSA.app/" + BootAnimationPreview.pathInApp)
    }

    func test_fr17_the_row_is_named_in_every_interface_language() throws {
        let data = try Data(contentsOf: package.appendingPathComponent("Resources/Localizable.xcstrings"))
        let root = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        let strings = try XCTUnwrap(root["strings"] as? [String: Any])
        for key in ["AboutBootAnimationCard.Header", "AboutBootAnimationCard.Description"] {
            let entry = try XCTUnwrap(strings[key] as? [String: Any], "\(key) is not in the catalog")
            let localizations = try XCTUnwrap(entry["localizations"] as? [String: Any])
            func value(_ language: String) -> String? {
                ((localizations[language] as? [String: Any])?["stringUnit"] as? [String: Any])?["value"] as? String
            }
            let english = try XCTUnwrap(value("en"))
            for language in InterfaceLanguage.all {
                let text = try XCTUnwrap(value(language), "\(key) has no \(language)")
                XCTAssertFalse(text.trimmingCharacters(in: .whitespaces).isEmpty, "\(key) \(language)")
                if language != "en" {
                    XCTAssertNotEqual(text, english, "\(key) is still English in \(language)")
                }
            }
        }
        let pages = try String(contentsOf: package.appendingPathComponent("Sources/DsaSettings/SystemPages.swift"),
                               encoding: .utf8)
        XCTAssertTrue(pages.contains("Shell.playBootAnimation()"))
    }
}
