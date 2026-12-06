import XCTest
@testable import DsaSettingsCore

/// The Memory page follows one `dsa memory --watch` while it is seen, and runs nothing while it
/// is not.
@MainActor
final class LiveFollowTests: XCTestCase {
    func test_nfr3_the_memory_page_follows_one_watch_only_while_it_is_seen() async {
        var starts = 0
        var cancelled = 0
        let live = LiveFollow()
        let follow: @MainActor () async -> Void = {
            starts += 1
            // Runs until the page stops it.
            while !Task.isCancelled {
                await Task.yield()
            }
            cancelled += 1
        }

        // On screen in a window that is not visible yet: nothing runs.
        live.update(appeared: true, windowVisible: false, follow: follow)
        XCTAssertFalse(live.running)

        live.update(appeared: true, windowVisible: true, follow: follow)
        XCTAssertTrue(live.running)
        // Another event while seen starts no second follow.
        live.update(appeared: true, windowVisible: true, follow: follow)
        await Task.yield()

        // Minimised: the follow, and with it the dsa process, ends at once.
        live.update(appeared: true, windowVisible: false, follow: follow)
        XCTAssertFalse(live.running)
        await live.ended()
        XCTAssertEqual(starts, 1)
        XCTAssertEqual(cancelled, 1)

        // Seen again, then left: one new follow, which ends with the page.
        live.update(appeared: true, windowVisible: true, follow: follow)
        await Task.yield()
        live.update(appeared: false, windowVisible: true, follow: follow)
        await live.ended()
        XCTAssertEqual(starts, 2)
        XCTAssertEqual(cancelled, 2)
        XCTAssertFalse(live.running)
    }

    func test_nfr3_a_watch_that_ended_on_its_own_starts_again_when_the_page_is_seen_again() async {
        var starts = 0
        let live = LiveFollow()
        live.update(appeared: true, windowVisible: true) { starts += 1 }
        await live.ended()
        XCTAssertFalse(live.running)
        live.update(appeared: true, windowVisible: true) { starts += 1 }
        await live.ended()
        XCTAssertEqual(starts, 2)
    }

    func test_nfr3_the_memory_page_reads_each_line_of_one_dsa_memory_watch() async {
        let cli = FakeCli()
        cli.streams["memory --watch"] = [
            #"{"event":"memory","host":[],"guest":null,"memory_page_total_kb":2048}"#,
            "not a line of the watch",
            #"{"event":"unreachable","reason":"the service is not listening"}"#,
            #"{"event":"memory","host":[],"guest":null,"memory_page_total_kb":4096}"#,
        ]
        let memory = MemoryViewModel(service: DsaService(cli: cli), text: KeyText(), stream: cli)
        await memory.follow()
        XCTAssertEqual(cli.calls, [["memory", "--watch"]], "one process, no read of its own")
        XCTAssertEqual(memory.report?.pageTotalKb, 4096)
        // The process ended on its own, which the page says.
        XCTAssertNotNil(memory.error)
        XCTAssertEqual(DsaService.parseMemoryLine(#"{"event":"error","reason":"no Android"}"#), .error("no Android"))
        XCTAssertNil(DsaService.parseMemoryLine("{}"))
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
        XCTAssertTrue(page.contains("await vm.follow()"), "the memory page follows one watch")
        let window = try String(contentsOf: sources.appendingPathComponent("WindowVisibility.swift"), encoding: .utf8)
        XCTAssertTrue(window.contains("NSWindow.didChangeOcclusionStateNotification"))
        XCTAssertTrue(window.contains("occlusionState.contains(.visible)"))
    }
}
