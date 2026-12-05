import XCTest
@testable import DsaSettingsCore

/// The Memory page keeps its numbers live while it is seen, and reads nothing while it is not.
@MainActor
final class LiveRefreshTests: XCTestCase {
    func test_nfr3_the_memory_page_is_read_at_a_ui_rate_only_while_it_is_seen() async {
        XCTAssertEqual(LiveRefresh.intervalNanoseconds, 1_000_000_000)
        var pauses: [UInt64] = []
        var reads = 0
        let live = LiveRefresh(pause: { pauses.append($0) })
        let read: @MainActor () async -> Void = {
            reads += 1
            if reads == 3 {
                // Minimised after the third read.
                live.update(appeared: true, windowVisible: false) {}
            }
        }

        // On screen in a window that is not visible yet: nothing.
        live.update(appeared: true, windowVisible: false, refresh: read)
        XCTAssertFalse(live.running)

        live.update(appeared: true, windowVisible: true, refresh: read)
        XCTAssertTrue(live.running)
        // Another event while seen starts no second loop.
        live.update(appeared: true, windowVisible: true, refresh: read)
        await live.ended()

        XCTAssertEqual(reads, 3, "read at once, then after each pause, until minimised")
        XCTAssertEqual(pauses, [1_000_000_000, 1_000_000_000])
        XCTAssertFalse(live.running)
    }

    func test_nfr3_the_memory_page_stops_reading_the_moment_it_is_left() async {
        var reads = 0
        let live = LiveRefresh(pause: { _ in })
        let read: @MainActor () async -> Void = {
            reads += 1
            live.update(appeared: false, windowVisible: true) {}
        }
        live.update(appeared: true, windowVisible: true, refresh: read)
        await live.ended()
        XCTAssertEqual(reads, 1)
        XCTAssertFalse(live.running)
    }

    func test_nfr3_the_memory_page_is_kept_live_by_its_own_visibility_events() throws {
        let sources = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Sources/DsaSettings")
        let pages = try String(contentsOf: sources.appendingPathComponent("SystemPages.swift"), encoding: .utf8)
        let memory = try XCTUnwrap(pages.range(of: "struct MemoryPage: View")).lowerBound
        let rest = pages[memory...]
        let end = rest.range(of: "struct DisplayPage: View")?.lowerBound ?? rest.endIndex
        let page = String(rest[..<end])
        for event in [".background(WindowVisibility", ".onAppear", ".onDisappear"] {
            XCTAssertTrue(page.contains(event), "the memory page does not follow \(event)")
        }
        let window = try String(contentsOf: sources.appendingPathComponent("WindowVisibility.swift"), encoding: .utf8)
        XCTAssertTrue(window.contains("NSWindow.didChangeOcclusionStateNotification"))
        XCTAssertTrue(window.contains("occlusionState.contains(.visible)"))
    }
}
