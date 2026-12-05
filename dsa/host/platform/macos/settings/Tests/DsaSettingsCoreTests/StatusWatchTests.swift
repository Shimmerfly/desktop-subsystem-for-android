import XCTest
@testable import DsaSettingsCore

/// The app follows the service through one `dsa status --watch` and reads each of its lines;
/// the pages act on what it says without asking.
@MainActor
final class StatusWatchTests: XCTestCase {
    func test_nfr3_each_line_of_the_watch_is_read() {
        let line = #"{"event":"status","state":"Active","start_button":"restart","update_notice":"Android 17 waits","program_update":{"phase":"downloading","version":"1.1.0"},"vm_id":"abc"}"#
        guard case .status(let status)? = DsaService.parseStatusLine(line) else {
            return XCTFail("a status line was not read")
        }
        XCTAssertEqual(status.state, .active)
        XCTAssertEqual(status.updateNotice, "Android 17 waits")
        guard case .settings? = DsaService.parseStatusLine(#"{"event":"settings"}"#) else {
            return XCTFail("a settings line was not read")
        }
        guard case .androidVersions? = DsaService.parseStatusLine(#"{"event":"android_versions"}"#) else {
            return XCTFail("a versions line was not read")
        }
        guard case .unreachable(let why)? = DsaService.parseStatusLine(#"{"event":"unreachable","reason":"no socket"}"#) else {
            return XCTFail("an unreachable line was not read")
        }
        XCTAssertEqual(why, "no socket")
        XCTAssertNil(DsaService.parseStatusLine("not json"))
        XCTAssertNil(DsaService.parseStatusLine(#"{"event":"other"}"#))
    }

    func test_nfr3_one_watch_feeds_every_listener_and_no_page_asks() async {
        let cli = FakeCli()
        cli.streams["status --watch"] = [#"{"event":"status","state":"Dozing","start_button":"restart"}"#]
        let follower = StatusFollower(stream: cli)
        let general = GeneralViewModel(service: DsaService(cli: cli), text: KeyText())
        for await news in follower.news() {
            general.follow(news)
            if case .unreachable = news {
                break
            }
        }
        XCTAssertEqual(general.status?.state, .dozing)
        XCTAssertEqual(cli.calls, [["status", "--watch"]], "only the one watch ran")
    }
}

/// The Games and Widgets pages watch again when the status watch says a status, not on a timer.
@MainActor
final class WatchAgainTests: XCTestCase {
    func test_nfr3_a_page_watch_that_ended_starts_again_only_on_a_status() async {
        let (news, said) = AsyncStream<StatusNews>.makeStream()
        var tries = 0
        let status = DsaService.parseStatusLine(#"{"event":"status","state":"Active","start_button":"restart"}"#)!
        said.yield(.settings)
        said.yield(.unreachable("away"))
        said.yield(status)
        said.yield(.androidVersions)
        said.finish()
        await watchAgainOnStatus(news) {
            tries += 1
            throw DsaError(.serviceUnreachable, "away")
        }
        // Once at once, once after the one status; settings, versions and unreachable start none.
        XCTAssertEqual(tries, 2)
    }
}
