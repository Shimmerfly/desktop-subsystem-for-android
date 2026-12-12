import AppKit
import DsaSettingsCore
import SwiftUI

/// Every page's view model, made once for the app, as the Windows app keeps them.
@MainActor
final class AppModel: ObservableObject {
    let cli: ProcessDsaCli
    let service: DsaService
    let general: GeneralViewModel
    let programUpdate: ProgramUpdateViewModel
    let settings: SettingsViewModel
    let gapps: GappsViewModel
    let stores: StoresViewModel
    let widevine: WidevineViewModel
    let backup: BackupViewModel
    let memory: MemoryViewModel
    let install: InstallViewModel
    let apps: AppsViewModel
    let widgets: WidgetsViewModel
    let games: GamesViewModel
    let background: BackgroundViewModel
    let identity: DeviceIdentityViewModel
    let android: AndroidVersionViewModel
    let logs: LogViewModel
    /// The one `dsa status --watch` the menu bar item and the pages follow.
    let status: StatusFollower

    init() {
        cli = ProcessDsaCli(path: ProcessDsaCli.locate())
        service = DsaService(cli: cli)
        general = GeneralViewModel(service: service, text: appText)
        let update = ProgramUpdateViewModel(service: service, text: appText)
        programUpdate = update
        // While an update of DSA runs, the menu bar's poll never starts the service under setup.
        general.updating = { update.inProgress }
        settings = SettingsViewModel(service: service, text: appText)
        settings.isAdministrator = Shell.isAdministrator
        // microG and Google Play take the same package names: installing one turns the other's
        // button off, so each item reads where it stands again after the other changes.
        let gappsItem = GappsViewModel(service: service, text: appText)
        let storesItem = StoresViewModel(service: service, text: appText)
        storesItem.microgChanged = { await gappsItem.load() }
        gappsItem.googlePlayChanged = { await storesItem.load() }
        gapps = gappsItem
        stores = storesItem
        widevine = WidevineViewModel(service: service, text: appText)
        backup = BackupViewModel(service: service, text: appText)
        memory = MemoryViewModel(service: service, text: appText, stream: cli)
        install = InstallViewModel(service: service, text: appText)
        apps = AppsViewModel(service: AppsService(cli: cli), text: appText)
        widgets = WidgetsViewModel(service: service, text: appText, stream: cli)
        games = GamesViewModel(service: service, text: appText, stream: cli)
        background = BackgroundViewModel(service: service, text: appText)
        identity = DeviceIdentityViewModel(service: service, text: appText)
        android = AndroidVersionViewModel(cli: cli, text: appText)
        logs = LogViewModel(stream: cli, service: service, text: appText)
        // The menu bar item shows Android's state while the app runs, as the watch of the
        // status says it at each change; nothing is asked on a timer.
        let status = StatusFollower(stream: cli)
        self.status = status
        let general = self.general
        Task { @MainActor in
            for await news in status.news() {
                general.follow(news)
            }
        }
    }
}

/// DSA.app's own program on macOS: the settings window in the style of System Settings, the
/// menu bar item with Android's state, and the Dock icon. It is a thin client of the DSA
/// service's local API, through the dsa command beside it.
@main
struct DsaSettingsApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @StateObject private var model = AppModel()

    var body: some Scene {
        Window(T("WindowTitle"), id: SettingsWindow.id) {
            SettingsWindow()
                .environmentObject(model)
                .frame(minWidth: 720, minHeight: 480)
        }
        .defaultSize(width: 960, height: 680)
        // A task window's App Info link opens this window, or brings it forward, at the app.
        .handlesExternalEvents(matching: [AppPageLink.scheme])
        .commands {
            CommandGroup(replacing: .appSettings) {
                OpenSettingsButton()
                    .keyboardShortcut(",", modifiers: .command)
            }
            CommandGroup(replacing: .newItem) {}
        }

        MenuBarExtra {
            MenuBarContent()
                .environmentObject(model)
                .environmentObject(model.general)
        } label: {
            Image(nsImage: MenuBarIcon.template)
        }
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    /// The menu bar item keeps the app running after its window closes.
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
}

/// Opens the settings window, or brings it to the front.
struct OpenSettingsButton: View {
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Button(T("MenuBar_OpenSettings")) {
            openWindow(id: SettingsWindow.id)
            NSApp.activate(ignoringOtherApps: true)
        }
    }
}

/// The menu bar item's menu: Android's state, starting and stopping it, the settings window,
/// and quitting the app.
struct MenuBarContent: View {
    @EnvironmentObject private var model: AppModel
    @EnvironmentObject private var general: GeneralViewModel

    var body: some View {
        Text(Format.fill(T("MenuBar_State"), [general.stateText]))
        Divider()
        Button(general.startButtonText) { pressStart(general) }
            .disabled(!general.canPressStart)
        Button(T("StopButton.Content")) { Task { await general.stop() } }
            .disabled(!general.canStop)
        Divider()
        OpenSettingsButton()
        Divider()
        Button(T("MenuBar_Quit")) { NSApp.terminate(nil) }
            .keyboardShortcut("q")
    }
}
