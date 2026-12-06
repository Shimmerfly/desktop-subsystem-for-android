import Foundation

/// How the About page plays the boot animation: it runs the app window program, which shows the
/// waiting window's animation on its own. That program draws and times it with the same code as
/// when an app opens, starts nothing and asks the service nothing, and ends when the user closes
/// the window, so the settings app does not wait for it.
public enum BootAnimationPreview {
    /// The argument that makes the app window program show only the boot animation.
    public static let argument = "--boot-animation"

    /// The arguments the program is started with.
    public static let arguments = [argument]

    /// Where the app window program is inside DSA.app: in its own helper bundle, as the package
    /// puts it.
    public static let pathInApp = "Contents/Helpers/DSA App Window.app/Contents/MacOS/dsa-app-window"

    /// Where the app window program is: inside the DSA.app this settings app runs from, else in
    /// the usual install place.
    public static func locate(
        appBundle: URL? = Bundle.main.bundleURL,
        exists: (String) -> Bool = { FileManager.default.isExecutableFile(atPath: $0) }
    ) -> String {
        var candidates: [String] = []
        if let bundle = appBundle {
            candidates.append(bundle.appendingPathComponent(pathInApp).path)
        }
        candidates.append("/Applications/DSA.app/" + pathInApp)
        return candidates.first(where: exists) ?? candidates[candidates.count - 1]
    }
}
