import XCTest
@testable import DsaSettingsCore

/// A task window's App Info opens the Apps page at the app through a link.
final class AppPageLinkTests: XCTestCase {
    func test_fr22_app_info_opens_the_apps_page_at_the_app() {
        XCTAssertEqual(AppPageLink.package(of: URL(string: "dsa-settings://apps/com.example.notes")!), "com.example.notes")
        XCTAssertEqual(AppPageLink.package(of: URL(string: "DSA-SETTINGS://Apps/com.example.notes/")!), "com.example.notes")
    }

    func test_fr22_a_link_that_names_no_app_opens_nothing() {
        XCTAssertNil(AppPageLink.package(of: URL(string: "dsa-settings://apps/notes")!))
        XCTAssertNil(AppPageLink.package(of: URL(string: "dsa-settings://apps/..%2Fevil")!))
        XCTAssertNil(AppPageLink.package(of: URL(string: "dsa-settings://memory/com.example.notes")!))
        XCTAssertNil(AppPageLink.package(of: URL(string: "https://apps/com.example.notes")!))
        XCTAssertNil(AppPageLink.package(of: URL(string: "dsa-settings://apps/")!))
    }

    func test_fr12_create_widget_stack_opens_the_widgets_page_as_the_stacks_picker() {
        XCTAssertEqual(AppPageLink.stackWith(of: URL(string: "dsa-settings://widgets?stack-with=12")!), 12)
        XCTAssertEqual(AppPageLink.stackWith(of: URL(string: "DSA-SETTINGS://Widgets?stack-with=3")!), 3)
        XCTAssertNil(AppPageLink.stackWith(of: URL(string: "dsa-settings://widgets")!))
        XCTAssertNil(AppPageLink.stackWith(of: URL(string: "dsa-settings://widgets?stack-with=0")!))
        XCTAssertNil(AppPageLink.stackWith(of: URL(string: "dsa-settings://widgets?stack-with=x")!))
        XCTAssertNil(AppPageLink.stackWith(of: URL(string: "dsa-settings://apps?stack-with=12")!))
        XCTAssertNil(AppPageLink.package(of: URL(string: "dsa-settings://widgets?stack-with=12")!))
    }

    func test_fr15_a_click_on_update_news_opens_the_updates_page() {
        XCTAssertTrue(AppPageLink.isUpdates(URL(string: "dsa-settings://updates")!))
        XCTAssertTrue(AppPageLink.isUpdates(URL(string: "DSA-SETTINGS://Updates/")!))
        XCTAssertFalse(AppPageLink.isUpdates(URL(string: "dsa-settings://apps/com.example.notes")!))
        XCTAssertFalse(AppPageLink.isUpdates(URL(string: "dsa-settings://updates/evil")!))
        XCTAssertFalse(AppPageLink.isUpdates(URL(string: "https://updates")!))
        XCTAssertNil(AppPageLink.package(of: URL(string: "dsa-settings://updates")!))
    }
}
