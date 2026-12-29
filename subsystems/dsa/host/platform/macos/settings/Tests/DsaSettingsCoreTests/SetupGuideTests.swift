import XCTest
@testable import DsaSettingsCore

/// The first setup, as `dsa first-setup` describes it: the way through its steps, what is passed on
/// to be done, how each part went, and that closing it changes nothing else.
@MainActor
final class SetupGuideTests: XCTestCase {
    private let status = """
        {"due":true,"steps":[{"id":"welcome","single":false,"choices":[]},
        {"id":"google","single":true,"choices":[
        {"id":"google-play","name":"Google Play","recommended":true,"unless":null,"chosen":false,"can":"choose"},
        {"id":"microg","name":"microG","recommended":false,"unless":null,"chosen":false,"can":"choose"}]},
        {"id":"stores","single":false,"choices":[
        {"id":"aurora","name":"Aurora Store","recommended":true,"unless":"google-play","chosen":false,"can":"choose"},
        {"id":"fdroid","name":"F-Droid","recommended":true,"unless":"google-play","chosen":true,"can":"installed"},
        {"id":"epic","name":"Epic Games Store","recommended":false,"unless":null,"chosen":false,"can":"managed"}]},
        {"id":"computer","single":false,"choices":[
        {"id":"folder-Documents","name":null,"recommended":false,"unless":null,"chosen":true,"can":"choose"}]},
        {"id":"check","single":false,"choices":[]}]}
        """

    /// A dsa that prints these lines, and keeps what it was asked.
    private final class FakeWork: GuideWork {
        var runs: [[String]] = []
        var calls: [String] = []
        var stopped = false

        func work(_ args: [String]) -> GuideRun {
            calls.append(args.joined(separator: " "))
            let lines = runs.removeFirst()
            return GuideRun(lines: AsyncThrowingStream { continuation in
                lines.forEach { continuation.yield($0) }
                continuation.finish()
            }, stop: { [weak self] in self?.stopped = true })
        }
    }

    private func make() async -> (FakeCli, FakeWork, SetupGuide) {
        let cli = FakeCli()
        cli.answer("first-setup status --json", status)
        cli.answer("first-setup close --json", #"{"due":false}"#)
        cli.answer("first-setup downloads fdroid folder-Documents --json", #"{"downloads":[]}"#)
        let work = FakeWork()
        let guide = SetupGuide(service: DsaService(cli: cli), work: work, text: KeyText())
        await guide.open()
        return (cli, work, guide)
    }

    private func toLast(_ guide: SetupGuide) async {
        for _ in guide.steps where !guide.isLast {
            await guide.next()
        }
    }

    private func choice(_ guide: SetupGuide, _ id: String) -> GuideChoice {
        guide.steps.flatMap(\.choices).first { $0.id == id }!
    }

    func test_fr17_the_first_setup_goes_through_its_steps_and_back() async {
        let (_, _, guide) = await make()
        XCTAssertTrue(guide.isShown)
        XCTAssertEqual(guide.current?.id, "welcome")
        XCTAssertFalse(guide.canGoBack)
        // A step that was not reached cannot be opened from the list.
        await guide.open(step: 3)
        XCTAssertEqual(guide.at, 0)
        await toLast(guide)
        XCTAssertEqual(guide.current?.id, "check")
        XCTAssertEqual(guide.nextText, "FirstSetup_Finish")
        XCTAssertEqual(guide.summary.map(\.value), ["Guide_None", "F-Droid", "Folder_Documents"])
        await guide.open(step: 1)
        XCTAssertEqual(guide.nextText, "Guide_Next")
        await guide.back()
        XCTAssertEqual(guide.at, 0)
    }

    func test_fr17_it_opens_by_itself_only_while_the_service_says_it_is_due() async {
        for (said, due) in [(#","first_setup_due":true"#, true), (#","first_setup_due":false"#, false), ("", false)] {
            let cli = FakeCli()
            cli.answer("settings --json", #"{"render_gpu":"display","version":"2.0.0""# + said + "}")
            let settings = SettingsViewModel(service: DsaService(cli: cli), text: KeyText())
            await settings.load()
            XCTAssertEqual(settings.firstSetupDue, due)
        }
    }

    func test_fr17_a_service_that_is_away_says_so_and_opens_nothing() async {
        let guide = SetupGuide(service: DsaService(cli: FakeCli()), work: FakeWork(), text: KeyText())
        let problem = await guide.open()
        XCTAssertNotNil(problem)
        XCTAssertFalse(guide.isShown)
    }

    func test_fr32_one_of_google_play_and_microg_is_chosen_and_none_beforehand() async {
        let (_, _, guide) = await make()
        XCTAssertTrue(guide.steps[1].choices.allSatisfy { !$0.isChosen })
        XCTAssertTrue(guide.isRecommended(choice(guide, "google-play")))
        XCTAssertTrue(guide.isRecommended(choice(guide, "aurora")))
        guide.choose("microg", true)
        guide.choose("google-play", true)
        XCTAssertEqual(guide.steps[1].choices.filter(\.isChosen).map(\.id), ["google-play"])
        // Aurora Store is recommended to somebody who does not take Google Play.
        XCTAssertFalse(guide.isRecommended(choice(guide, "aurora")))
    }

    func test_fr45_what_is_managed_or_installed_does_not_move() async {
        let (_, _, guide) = await make()
        guide.choose("epic", true)
        guide.choose("fdroid", false)
        XCTAssertFalse(choice(guide, "epic").isChosen)
        XCTAssertEqual(choice(guide, "epic").note, "ManagedByOrganization.Text")
        XCTAssertTrue(choice(guide, "fdroid").isChosen)
    }

    func test_fr17_a_part_that_failed_says_why_and_is_done_when_tried_again() async {
        let (_, work, guide) = await make()
        await toLast(guide)
        work.runs = [
            [#"{"tasks":["computer","aurora","restart"]}"#, #"{"task":"computer","state":"done"}"#,
             #"{"task":"aurora","state":"working","percent":40}"#,
             #"{"task":"aurora","state":"failed","problem":"the server is away"}"#,
             #"{"task":"restart","state":"not-needed"}"#, #"{"finished":true,"failed":1,"canceled":false}"#],
            [#"{"tasks":["aurora"]}"#, #"{"task":"aurora","state":"done"}"#,
             #"{"finished":true,"failed":0,"canceled":false}"#],
        ]
        await guide.next()
        // A start of Android that nothing needed is not shown.
        XCTAssertEqual(guide.tasks.map(\.title), ["FirstSetup_Computer", "Aurora Store"])
        XCTAssertEqual(guide.tasks.map(\.state), [.done, .failed("the server is away")])
        XCTAssertEqual(guide.phase, .failed)
        XCTAssertEqual(guide.nextText, "Guide_Retry")
        await guide.next()
        XCTAssertEqual(work.calls, Array(
            repeating: "first-setup apply fdroid folder-Documents --cancel-with-input --yes --json", count: 2))
        XCTAssertEqual(guide.phase, .done)
        XCTAssertNil(guide.nextText)
    }

    func test_fr17_canceled_work_says_what_stays_and_can_go_on() async {
        let (_, work, guide) = await make()
        await toLast(guide)
        work.runs = [[#"{"tasks":["widevine"]}"#, #"{"finished":true,"failed":0,"canceled":true}"#], ["not json"]]
        await guide.next()
        XCTAssertEqual(guide.result, "FirstSetup_CanceledText")
        await guide.next()
        XCTAssertEqual(guide.phase, .failed, "a dsa that ended without saying how is tried again")
    }

    func test_fr17_closing_it_changes_nothing_but_that_it_does_not_open_by_itself_again() async {
        let (cli, work, guide) = await make()
        guide.choose("google-play", true)
        await guide.next()
        await guide.leave()
        await guide.leave()
        XCTAssertEqual(cli.calls.map { $0.joined(separator: " ") },
                       ["first-setup status --json", "first-setup close --json"])
        XCTAssertTrue(work.calls.isEmpty)
        XCTAssertFalse(guide.isShown)
    }

    func test_fr17_the_last_step_says_what_is_downloaded_and_whose_terms_apply() async throws {
        let cli = FakeCli()
        cli.answer("first-setup status --json", status)
        cli.answer("first-setup downloads google-play fdroid folder-Documents --json",
                   #"{"downloads":[{"id":"google-play","from":"LiteGapps","size":314572800,"terms_url":"https://policies.google.com/terms"}]}"#)
        let guide = SetupGuide(service: DsaService(cli: cli), work: FakeWork(), text: try LanguageText("en"))
        await guide.open()
        guide.choose("google-play", true)
        await toLast(guide)
        XCTAssertEqual(guide.downloads.map(\.title), ["Google Play"])
        XCTAssertEqual(guide.downloads.map(\.detail), ["From LiteGapps, 300 MB"])
        XCTAssertTrue(guide.hasTerms)
        XCTAssertEqual(guide.nextText, "Get and start")
    }

    func test_fr43_every_store_and_word_is_in_every_language() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent()
        let core = root.appendingPathComponent("../../../core/src/alt_stores.rs")
        let code = try String(contentsOf: core, encoding: .utf8)
        let pattern = try NSRegularExpression(pattern: #"StoreId::\w+ => "(\w+)","#)
        let codes = pattern.matches(in: code, range: NSRange(code.startIndex..., in: code))
            .compactMap { Range($0.range(at: 1), in: code).map { String(code[$0]) } }
        XCTAssertTrue(codes.contains("accrescent"))
        var keys = Set(codes.filter { $0 != "microg" }.map { "FirstSetup_Store_\($0)" })
        let word = try NSRegularExpression(pattern: #""((?:FirstSetup|Guide)_\w*[a-z])""#)
        for file in ["Sources/DsaSettingsCore/SetupGuide.swift", "Sources/DsaSettings/SetupGuideSheet.swift"] {
            let source = try String(contentsOf: root.appendingPathComponent(file), encoding: .utf8)
            keys.formUnion(word.matches(in: source, range: NSRange(source.startIndex..., in: source))
                .compactMap { Range($0.range(at: 1), in: source).map { String(source[$0]) } })
        }
        XCTAssertGreaterThan(keys.count, 40)
        for language in InterfaceLanguage.all {
            let text = try LanguageText(language)
            for key in keys {
                XCTAssertNotEqual(text.get(key), key, "\(language) lacks \(key)")
            }
        }
    }
}
