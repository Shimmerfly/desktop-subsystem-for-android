import Foundation

/// Keeps a page of live numbers current while someone can see it, through one follow that runs
/// as long as the page is on screen and its window is visible, and not at all otherwise: for
/// the memory page, one `dsa memory --watch` process (`MemoryViewModel.follow`). The page's own
/// events say when it is seen (`update`): the follow starts the moment the page becomes seen
/// and is cancelled, ending its process, the moment it is not. Nothing here runs a timer or
/// starts a process for a refresh.
@MainActor
public final class LiveFollow {
    private var following: Task<Void, Never>?
    /// The last follow, kept after it is stopped so a test can wait for it to end.
    private var last: Task<Void, Never>?
    /// Counts the follows started, so one that ends on its own knows whether it is still the one
    /// that runs.
    private var started = 0

    public init() {}

    /// Whether the follow runs.
    public var running: Bool { following != nil }

    /// The page `appeared` (it is on screen) and its window is `windowVisible` (not minimised,
    /// hidden, on another space or fully covered), or not.
    public func update(appeared: Bool, windowVisible: Bool, follow: @escaping @MainActor () async -> Void) {
        let seen = appeared && windowVisible
        if seen, following == nil {
            started += 1
            let mine = started
            let task = Task { @MainActor [weak self] in
                await follow()
                // A follow that ended on its own starts again the next time the page is seen.
                if let self, self.started == mine {
                    self.following = nil
                }
            }
            following = task
            last = task
        } else if !seen, let running = following {
            running.cancel()
            following = nil
        }
    }

    /// Waits for the last follow to end.
    public func ended() async {
        await last?.value
    }
}
