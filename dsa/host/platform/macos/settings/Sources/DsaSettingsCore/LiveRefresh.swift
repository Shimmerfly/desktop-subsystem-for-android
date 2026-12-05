import Foundation

/// Keeps a page of live numbers current while someone can see it, the way Task Manager does:
/// once a second (its normal update speed) while the page is on screen and its window is
/// visible, and not at all otherwise. Nothing tells the app when a VM's memory changes, so a
/// page that shows it reads it at that rate. The page's own events say when it is seen
/// (`update`): the page is read at once when it becomes seen, and the reads stop the moment it
/// is not. One read runs at a time: the next pause starts only when a read has finished.
@MainActor
public final class LiveRefresh {
    /// Task Manager's normal update speed.
    public static let intervalNanoseconds: UInt64 = 1_000_000_000

    private let pause: @MainActor (UInt64) async throws -> Void
    private var loop: Task<Void, Never>?
    /// The last loop, kept after it is stopped so a test can wait for it to end.
    private var last: Task<Void, Never>?

    public init(pause: @escaping @MainActor (UInt64) async throws -> Void = { try await Task.sleep(nanoseconds: $0) }) {
        self.pause = pause
    }

    /// Whether the page is being read.
    public var running: Bool { loop != nil }

    /// The page `appeared` (it is on screen) and its window is `windowVisible` (not minimised,
    /// hidden, on another space or fully covered), or not.
    public func update(appeared: Bool, windowVisible: Bool, refresh: @escaping @MainActor () async -> Void) {
        let seen = appeared && windowVisible
        if seen, loop == nil {
            let pause = self.pause
            loop = Task { @MainActor in
                while !Task.isCancelled {
                    await refresh()
                    if Task.isCancelled {
                        break
                    }
                    do {
                        try await pause(LiveRefresh.intervalNanoseconds)
                    } catch {
                        break
                    }
                }
            }
            last = loop
        } else if !seen, let running = loop {
            running.cancel()
            loop = nil
        }
    }

    /// Waits for the last loop to end, once it is stopped.
    public func ended() async {
        await last?.value
    }
}
