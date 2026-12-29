import Foundation

/// A dsa command at work, which is stopped by telling it so.
public struct GuideRun {
    /// The lines it prints, until it ends.
    public var lines: AsyncThrowingStream<String, Error>
    /// Tells it to stop. It puts away what it was doing and ends by itself; it is never killed.
    public var stop: () -> Void

    public init(lines: AsyncThrowingStream<String, Error>, stop: @escaping () -> Void) {
        self.lines = lines
        self.stop = stop
    }
}

/// Runs a dsa command that works through several things and says how each goes.
public protocol GuideWork: AnyObject {
    func work(_ args: [String]) -> GuideRun
}

/// Something that is chosen or not.
public struct GuideChoice: Identifiable, Equatable {
    public let id: String
    public let title: String
    /// What it says of itself; empty for a folder, whose name says it.
    public let text: String
    /// Why it cannot be changed here, or empty.
    public let note: String
    public let canChange: Bool
    public internal(set) var isChosen: Bool
    let recommended: Bool
    /// The choice it is no longer recommended beside.
    let unless: String?

    init(_ json: Json, text source: TextSource) {
        id = json.string("id")
        let name = json.string("name")
        (title, text) = GuideChoice.words(id, name.isEmpty ? json.string("id") : name, source)
        let can = json.string("can")
        canChange = can.isEmpty || can == "choose"
        switch can {
        case "installed": note = source.get("AltStore_Installed")
        case "managed": note = source.get("ManagedByOrganization.Text")
        case "rival": note = source.get("FirstSetup_Rival")
        case "as-app": note = source.get("FirstSetup_MicrogApp")
        default: note = ""
        }
        isChosen = json.bool("chosen")
        recommended = json.bool("recommended")
        let other = json.string("unless")
        unless = other.isEmpty ? nil : other
    }

    /// What a choice is called and what it says of itself. `name` is the proper name of what it
    /// installs or uses.
    private static func words(_ id: String, _ name: String, _ text: TextSource) -> (String, String) {
        let folder = "folder-"
        switch id {
        case "google-play": return (name, text.get("FirstSetup_GooglePlay_Text"))
        case "microg": return (name, text.get("FirstSetup_Microg_Text"))
        case "no-google": return (text.get("FirstSetup_NoGoogle"), text.get("FirstSetup_NoGoogle_Text"))
        case "widevine": return (text.get("FirstSetup_Widevine"), text.get("FirstSetup_Widevine_Text"))
        case "start-at-sign-in":
            return (text.get("FirstSetup_StartAtSignIn"), text.get("FirstSetup_StartAtSignIn_Text"))
        case _ where id.hasPrefix(folder): return (text.get("Folder_\(id.dropFirst(folder.count))"), "")
        default: return (name, text.get("FirstSetup_Store_\(id)"))
        }
    }
}

/// A step: what it is about, and what is chosen there.
public struct GuideStep: Identifiable, Equatable {
    public let id: String
    public let title: String
    public let text: String
    /// One of the choices is made, and not any number of them.
    public let isSingle: Bool
    public internal(set) var choices: [GuideChoice]

    init(_ json: Json, text source: TextSource) {
        id = json.string("id")
        let words: (title: String, text: String)
        switch id {
        case "google": words = ("FirstSetup_Google", "FirstSetup_Google_Text")
        case "stores": words = ("FirstSetup_Stores", "FirstSetup_Stores_Text")
        case "video": words = ("FirstSetup_Video", "FirstSetup_Video_Text")
        case "computer": words = ("FirstSetup_Computer", "FirstSetup_Computer_Text")
        case "check": words = ("Guide_Check", "FirstSetup_Check_Text")
        default: words = ("FirstSetup_Welcome", "FirstSetup_Welcome_Text")
        }
        title = source.get(words.title)
        text = source.get(words.text)
        isSingle = json.bool("single")
        choices = json["choices"].items.map { GuideChoice($0, text: source) }
    }
}

/// What was chosen in a step, in a line.
public struct GuideLine: Identifiable, Equatable {
    public let id: String
    public let title: String
    public let value: String
}

/// Something that is downloaded: from whom and how large, and whose terms apply.
public struct GuideDownload: Identifiable, Equatable {
    public let id: String
    public let title: String
    public let detail: String
    /// Where the terms are, or empty.
    public let termsUrl: String
}

/// Something that is done once all was chosen.
public struct GuideTask: Identifiable, Equatable {
    public enum State: Equatable {
        case waiting
        case working(Int?)
        case done
        case failed(String)
        case canceled
    }

    public let id: String
    public let title: String
    public internal(set) var state: State = .waiting
}

/// The first setup: the recommended first choices, step by step. The last step sums up what was
/// chosen, and then all of it is done, with one start of Android for everything. It opens once by
/// itself after a new installation, can be left at any time, and is opened again from the settings.
/// Which steps there are, what each offers and in which order it is done is what
/// `dsa first-setup` says; the words and the way through it are here.
///
/// Android on a Mac runs ARM apps itself, so there is no step about a translator.
@MainActor
public final class SetupGuide: ObservableObject {
    public enum Phase: Equatable {
        case choosing
        /// What the last step needs is being asked.
        case asking
        case working
        case stopping
        case done
        case failed
        case canceled
    }

    private let service: DsaService
    private let runner: GuideWork
    private let text: TextSource
    private var run: GuideRun?
    private var isLeft = false
    private var furthest = 0

    /// Whether the window is open.
    @Published public var isShown = false
    @Published public private(set) var steps: [GuideStep] = []
    @Published public private(set) var at = 0
    @Published public private(set) var phase: Phase = .choosing
    @Published public private(set) var downloads: [GuideDownload] = []
    @Published public private(set) var tasks: [GuideTask] = []
    /// What went wrong, or empty.
    @Published public private(set) var problem = ""

    public init(service: DsaService, work: GuideWork, text: TextSource) {
        self.service = service
        self.runner = work
        self.text = text
    }

    public var current: GuideStep? { steps.indices.contains(at) ? steps[at] : nil }
    public var isLast: Bool { at + 1 >= steps.count }
    public var isChoosing: Bool { phase == .choosing || phase == .asking }
    public var isWorking: Bool { phase == .working || phase == .stopping }
    public var canGoBack: Bool { isChoosing && at > 0 }
    public var canGoOn: Bool { phase != .asking && !steps.isEmpty }

    /// Whether the step at `index` can be opened from the list: one that was not reached cannot.
    public func canOpen(_ index: Int) -> Bool { isChoosing && index <= furthest }

    /// Opens it, from what the user has now. Returns an error to show, or nil.
    @discardableResult
    public func open() async -> String? {
        guard !isShown else { return nil }
        do {
            open(try await service.firstSetup())
            return nil
        } catch {
            return Format.problem(text, error)
        }
    }

    private func open(_ json: Json) {
        steps = json["steps"].items.map { GuideStep($0, text: text) }
        at = 0
        furthest = 0
        phase = .choosing
        downloads = []
        tasks = []
        problem = ""
        isLeft = false
        isShown = !steps.isEmpty
    }

    private var chosen: [GuideChoice] { steps.flatMap(\.choices).filter(\.isChosen) }

    /// Whether `choice` is recommended beside what was chosen so far.
    public func isRecommended(_ choice: GuideChoice) -> Bool {
        choice.recommended && !chosen.contains { $0.id == choice.unless }
    }

    /// Makes or takes back a choice; in a step with one choice the others go.
    public func choose(_ id: String, _ on: Bool) {
        guard isChoosing, let step = steps.firstIndex(where: { step in
            step.choices.contains { $0.id == id && $0.canChange }
        }) else { return }
        let single = steps[step].isSingle
        for index in steps[step].choices.indices {
            if steps[step].choices[index].id == id {
                steps[step].choices[index].isChosen = on || single
            } else if single {
                steps[step].choices[index].isChosen = false
            }
        }
    }

    /// What was chosen in each step before the last one.
    public var summary: [GuideLine] {
        steps.filter { !$0.choices.isEmpty }.map { step in
            let all = step.choices.filter(\.isChosen).map(\.title)
            return GuideLine(id: step.id, title: step.title,
                             value: all.isEmpty ? text.get("Guide_None") : ListFormatter.localizedString(byJoining: all))
        }
    }

    /// Shows the step at `index`, if it can be opened.
    public func open(step index: Int) async {
        guard canOpen(index), index != at else { return }
        await go(to: index)
    }

    public func back() async {
        if canGoBack {
            await go(to: at - 1)
        }
    }

    /// Goes to the next step, or does what was chosen, or what of it is missing.
    public func next() async {
        switch phase {
        case .asking, .working, .stopping, .done: return
        case .failed, .canceled: await carryOut()
        case .choosing:
            if isLast {
                await carryOut()
            } else {
                furthest = max(furthest, at + 1)
                await go(to: at + 1)
            }
        }
    }

    private func go(to index: Int) async {
        at = index
        problem = ""
        phase = .choosing
        guard isLast else { return }
        downloads = []
        phase = .asking
        do {
            let json = try await service.firstSetupDownloads(chosen.map(\.id))
            // The user may have gone back, or closed it, meanwhile.
            guard phase == .asking else { return }
            downloads = json["downloads"].items.map { download($0) }
        } catch {
            guard phase == .asking else { return }
            problem = Format.problem(text, error)
        }
        phase = .choosing
    }

    private func download(_ json: Json) -> GuideDownload {
        let from = json.string("from")
        let size = json.optionalUInt("size").map { $0 >> 20 }
        let terms = json.string("terms_url")
        return GuideDownload(
            id: json.string("id"), title: title(of: json.string("id")),
            detail: size.map { text.format("FirstSetup_Download_Size", from, String(max(1, $0))) }
                ?? text.format("FirstSetup_Download", from),
            termsUrl: terms.hasPrefix("https://") ? terms : "")
    }

    /// Going on accepts somebody's terms.
    public var hasTerms: Bool { downloads.contains { !$0.termsUrl.isEmpty } }

    /// What a task is called: the choice it carries out, or its own words.
    private func title(of id: String) -> String {
        switch id {
        case "computer": return text.get("FirstSetup_Computer")
        case "restart": return text.get("FirstSetup_Restart")
        default: return steps.flatMap(\.choices).first { $0.id == id }?.title ?? id
        }
    }

    private func carryOut() async {
        isLeft = true
        phase = .working
        problem = ""
        tasks = []
        // The last step showed whose terms apply, and the user went on.
        let run = runner.work(["first-setup", "apply"] + chosen.map(\.id) + ["--cancel-with-input", "--yes", "--json"])
        self.run = run
        do {
            for try await line in run.lines {
                if let json = try? Json.parse(line) {
                    take(json)
                }
            }
        } catch {
            problem = Format.problem(text, error)
        }
        self.run = nil
        if isWorking {
            // It ended without saying how, so it is to be tried again.
            phase = .failed
        }
    }

    /// Reads one line of `dsa first-setup apply --json`.
    private func take(_ json: Json) {
        if json["tasks"].isArray {
            tasks = json.strings("tasks").map { GuideTask(id: $0, title: title(of: $0)) }
            return
        }
        if json.bool("finished") {
            phase = json.bool("canceled") ? .canceled : json.uint("failed") > 0 ? .failed : .done
            return
        }
        guard let index = tasks.firstIndex(where: { $0.id == json.string("task") }) else { return }
        switch json.string("state") {
        case "working": tasks[index].state = .working(json.optionalUInt("percent").map(Int.init))
        case "done": tasks[index].state = .done
        case "failed": tasks[index].state = .failed(json.string("problem"))
        case "canceled": tasks[index].state = .canceled
        // A start of Android that nothing needed is not shown.
        case "not-needed": tasks.remove(at: index)
        default: break
        }
    }

    public func stateText(_ task: GuideTask) -> String {
        switch task.state {
        case .waiting: return text.get("Guide_Waiting")
        case .working(let percent?): return text.format("Guide_Working_Percent", String(percent))
        case .working(nil): return text.get("Guide_Working")
        case .done: return text.get("Guide_Done")
        case .failed(let why): return text.format("FirstSetup_Failed", why)
        case .canceled: return text.get("FirstSetup_Canceled")
        }
    }

    /// How it ended, in a sentence; empty until then.
    public var result: String {
        switch phase {
        case .done: return text.get("FirstSetup_AllDone")
        case .failed: return text.get("FirstSetup_SomeFailed")
        case .canceled: return text.get("FirstSetup_CanceledText")
        default: return ""
        }
    }

    /// What the button that goes on says; nil when there is nothing more to do.
    public var nextText: String? {
        switch phase {
        case .working, .stopping, .done: return nil
        case .failed, .canceled: return text.get("Guide_Retry")
        case .choosing, .asking:
            return text.get(!isLast ? "Guide_Next" : downloads.isEmpty ? "FirstSetup_Finish" : "FirstSetup_Go")
        }
    }

    /// What the button that leaves it says.
    public var leaveText: String {
        switch phase {
        case .choosing, .asking: return text.get("Guide_Later")
        case .working: return text.get("CancelButton")
        case .stopping: return text.get("FirstSetup_Stopping")
        case .done, .failed, .canceled: return text.get("Guide_Close")
        }
    }

    /// Stops what is being done. What is done already stays, and the window shows how it ended.
    public func stop() {
        if phase == .working {
            phase = .stopping
            run?.stop()
        }
    }

    /// The user closed it: what is being done stops, nothing else changes, and it does not open by
    /// itself again.
    public func leave() async {
        stop()
        isShown = false
        guard !isLeft else { return }
        isLeft = true
        // A service that is away has it open once more the next time.
        try? await service.closeFirstSetup()
    }
}

public extension DsaService {
    /// Whether the first setup is due, and its steps with what each offers now.
    func firstSetup() async throws -> Json {
        try await runJson(["first-setup", "status"])
    }

    /// What `choices` would download.
    func firstSetupDownloads(_ choices: [String]) async throws -> Json {
        try await runJson(["first-setup", "downloads"] + choices)
    }

    /// The first setup was closed or put off: it does not open by itself again.
    func closeFirstSetup() async throws {
        _ = try await runJson(["first-setup", "close"])
    }
}
