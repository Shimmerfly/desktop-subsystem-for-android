import AppKit
import SwiftUI

/// Says whether the window a view is in can be seen, from AppKit's own event:
/// `NSWindow.didChangeOcclusionStateNotification`, posted when the window's occlusion state
/// changes, and `occlusionState` containing `.visible` while any part of the window is on
/// screen. A minimised window, one on another space, a hidden app's window and a fully covered
/// one are not visible.
struct WindowVisibility: NSViewRepresentable {
    let changed: (Bool) -> Void

    func makeNSView(context: Context) -> Watcher {
        Watcher(changed: changed)
    }

    func updateNSView(_ view: Watcher, context: Context) {
        view.changed = changed
    }

    static func dismantleNSView(_ view: Watcher, coordinator: ()) {
        view.stop()
    }

    final class Watcher: NSView {
        var changed: (Bool) -> Void
        private var observer: NSObjectProtocol?

        init(changed: @escaping (Bool) -> Void) {
            self.changed = changed
            super.init(frame: .zero)
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) {
            fatalError("not made from a coder")
        }

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            stop()
            guard let window else {
                changed(false)
                return
            }
            observer = NotificationCenter.default.addObserver(
                forName: NSWindow.didChangeOcclusionStateNotification, object: window, queue: .main
            ) { [weak self] _ in
                guard let self, let window = self.window else { return }
                self.changed(window.occlusionState.contains(.visible))
            }
            // Told after this pass, so the page's state is not changed while SwiftUI lays it out.
            DispatchQueue.main.async { [weak self] in
                guard let self, let window = self.window else { return }
                self.changed(window.occlusionState.contains(.visible))
            }
        }

        func stop() {
            if let observer {
                NotificationCenter.default.removeObserver(observer)
            }
            observer = nil
        }
    }
}
