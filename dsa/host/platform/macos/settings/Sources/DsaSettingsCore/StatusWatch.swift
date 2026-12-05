import Foundation

/// What one line of `dsa status --watch` says.
public enum StatusNews {
    /// The status as it is: when a watch begins, and at each change.
    case status(StatusInfo)
    /// Settings were saved, or where adb auto-connect stands moved.
    case settings
    /// What `dsa android version` answers changed.
    case androidVersions
    /// The service cannot be reached until it starts listening again.
    case unreachable(String)
}

extension DsaService {
    static let statusWatchArgs = ["status", "--watch"]

    /// The news in one line of `dsa status --watch`, or nil for a line that is not one.
    public static func parseStatusLine(_ line: String) -> StatusNews? {
        guard let json = try? Json.parse(line), json.isObject, let event = json["event"].string else {
            return nil
        }
        switch event {
        case "status": return .status(readStatus(json))
        case "settings": return .settings
        case "android_versions": return .androidVersions
        case "unreachable": return .unreachable(json["reason"].string ?? "")
        default: return nil
        }
    }
}

/// Runs `watchOnce` until the task is cancelled, and again each time it ends once `news` says
/// a status: the page keeps what it shows meanwhile. The first status `news` gives may be the
/// last one said before; it starts one more try at once, after which only new statuses do.
@MainActor
public func watchAgainOnStatus(_ news: AsyncStream<StatusNews>, _ watchOnce: () async throws -> Void) async {
    var said = news.makeAsyncIterator()
    while !Task.isCancelled {
        do {
            try await watchOnce()
        } catch {
            // The service is away or Android stopped: watched again on the next status.
        }
        while true {
            guard let next = await said.next() else {
                return
            }
            if case .status = next {
                break
            }
        }
    }
}

/// Follows the DSA service for the whole app through one `dsa status --watch` process, which
/// says the status at once and again at each change, and when settings or the Android versions
/// change, and waits for the service between watches. The menu bar item and the pages listen to
/// it; none starts a `dsa` process to look, and nothing runs on a timer.
@MainActor
public final class StatusFollower {
    private let stream: LogStream
    private var listeners: [UUID: AsyncStream<StatusNews>.Continuation] = [:]
    private var following: Task<Void, Never>?
    /// The last status said, for a listener that comes after it.
    private var last: StatusNews?

    public init(stream: LogStream) {
        self.stream = stream
    }

    /// What the watch says from now on, starting with the last status it said. The stream ends
    /// when the listening task is cancelled.
    public func news() -> AsyncStream<StatusNews> {
        let id = UUID()
        let (news, continuation) = AsyncStream<StatusNews>.makeStream()
        listeners[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor in self?.listeners[id] = nil }
        }
        if let last {
            continuation.yield(last)
        }
        start()
        return news
    }

    private func start() {
        if following != nil {
            return
        }
        following = Task { @MainActor [weak self] in
            guard let self else { return }
            do {
                for try await line in self.stream.lines(DsaService.statusWatchArgs) {
                    if let said = DsaService.parseStatusLine(line) {
                        self.tell(said)
                    }
                }
                self.tell(.unreachable("dsa status --watch ended"))
            } catch {
                self.tell(.unreachable(String(describing: error)))
            }
            // Ended on its own (dsa missing or ended from outside): the next listener starts it
            // again, not a timer.
            self.following = nil
        }
    }

    private func tell(_ news: StatusNews) {
        if case .status = news {
            last = news
        }
        for continuation in listeners.values {
            continuation.yield(news)
        }
    }
}
