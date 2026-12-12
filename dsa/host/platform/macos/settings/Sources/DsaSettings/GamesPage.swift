import AppKit
import DsaSettingsCore
import SwiftUI

/// Games, top to bottom: the game controllers, each given to Android or kept away, with its
/// battery and a live input test; the apps' keyboard to touch maps, which are made on the
/// game's window, with import, export, delete and a switch each; and last game convenience,
/// with "Keep game focus" for the installed games and the apps the user added. An app with it
/// on keeps running while another Android window has the focus, so a game that pauses when it
/// loses the focus plays on. Add app opens a picker of the other installed apps; an added app
/// has a Remove button and a game has none. Select all turns every app of the list on, and
/// pressed again every one off. While the page is shown it follows the controllers as they
/// come, go and move, and the list as apps are installed and uninstalled.
struct GamesPage: View {
    @ObservedObject var vm: GamesViewModel
    let status: StatusFollower

    var body: some View {
        Form {
            Section {
                HStack {
                    Note(text: T("GamesIntro.Text"))
                    Spacer()
                    if vm.isBusy {
                        ProgressView().controlSize(.small)
                            .accessibilityLabel(T("A11y_Loading"))
                    }
                }
            }
            BannerSection(shown: vm.error != nil, kind: .error, title: T("GamesErrorBar.Title"), message: vm.error ?? "")
            controllersSection
            keyMapsSection
            Section {
                HStack(alignment: .top) {
                    RowLabel(title: T("GamesKeepFocusCard.Header"), detail: T("GamesKeepFocusCard.Description"))
                    Spacer()
                    Button(T("GamesAddAppButton.Content")) { Task { await vm.openPicker() } }
                        .disabled(vm.isBusy)
                    Button(T("GamesSelectAllButton.Content")) { Task { await vm.selectAll() } }
                        .disabled(vm.isBusy)
                }
                if vm.hasNone {
                    Text(T("GamesNone.Text")).foregroundStyle(.secondary)
                }
                ForEach(vm.apps) { app in
                    HStack(spacing: 10) {
                        PngImage(data: app.icon)
                        Toggle(isOn: Binding(get: { app.keepFocus }, set: { on in Task { await vm.setKeepFocus(app.package, on) } })) {
                            RowLabel(title: app.label, detail: app.detail)
                        }
                        .toggleStyle(.switch)
                        .accessibilityLabel(AccessibleText.itemName(appText, "GamesKeepFocusCard.Header", app.label))
                        if app.removable {
                            Button(T("GamesRemoveButton.Content")) { Task { await vm.remove(app.package) } }
                                .accessibilityLabel(AccessibleText.itemName(appText, "GamesRemoveButton.Content", app.label))
                        }
                    }
                    .disabled(vm.isBusy)
                }
            } header: {
                SectionHeading(text: T("GamesConvenienceHeader.Text"))
            }
        }
        .settingsPage()
        .toolbar {
            Button { Task { await vm.refresh() } } label: { Label(T("GamesRefreshButton.Content"), systemImage: "arrow.clockwise") }
                .disabled(vm.isBusy)
        }
        .sheet(isPresented: Binding(get: { vm.pickerOpen }, set: { shown in if !shown { vm.closePicker() } })) {
            AddGameSheet(vm: vm)
        }
        .task {
            await vm.refresh()
            // Each watch runs dsa as a child process; leaving the page cancels them, which ends
            // dsa.
            await vm.watchPage(appsNews: status.news(), controllersNews: status.news())
        }
        // The list, the picker, the controllers, the key maps and their icons go when the page
        // is left.
        .onDisappear { vm.release() }
    }

    /// Game controllers: every controller this Mac sees, with its switch and input test.
    @ViewBuilder private var controllersSection: some View {
        Section {
            Note(text: T("GamesControllersIntro.Text"))
            if vm.hasNoControllers {
                Note(text: T("GamesControllersNone.Text"))
            }
            if vm.controllersUnwatched {
                Note(text: T("GamesControllersUnwatched.Text"))
            }
            ForEach(vm.controllers) { row in
                ControllerRow(vm: vm, row: row)
            }
        } header: {
            SectionHeading(text: T("GamesControllersHeader.Text"))
        }
    }

    /// Keyboard to touch mapping: every app's key map, with Import for a map file.
    @ViewBuilder private var keyMapsSection: some View {
        Section {
            HStack(alignment: .top) {
                RowLabel(title: T("GamesKeyMapCard.Header"), detail: T("GamesKeyMapCard.Description"))
                Spacer()
                Button(T("GamesKeyMapImportButton.Content")) { importKeyMap() }
                    .disabled(vm.isBusy)
            }
            if let notice = vm.keyMapNotice {
                Note(text: notice)
            }
            if vm.hasNoKeyMaps {
                Note(text: T("GamesKeyMapNone.Text"))
            }
            ForEach(vm.keyMaps) { map in
                HStack(spacing: 10) {
                    PngImage(data: map.icon)
                    RowLabel(title: map.label, detail: map.detail)
                    Spacer()
                    Button(T("GamesKeyMapExportButton.Content")) { exportKeyMap(map) }
                        .accessibilityLabel(AccessibleText.itemName(appText, "GamesKeyMapExportButton.Content", map.label))
                    Button(T("GamesKeyMapDeleteButton.Content")) { Task { await vm.deleteKeyMap(map.package) } }
                        .accessibilityLabel(AccessibleText.itemName(appText, "GamesKeyMapDeleteButton.Content", map.label))
                    Toggle(T("GamesKeyMapCard.Header"), isOn: Binding(get: { map.on }, set: { on in Task { await vm.setKeyMapOn(map.package, on) } }))
                        .toggleStyle(.switch)
                        .labelsHidden()
                        .accessibilityLabel(AccessibleText.itemName(appText, "GamesKeyMapCard.Header", map.label))
                }
                .disabled(vm.isBusy)
            }
        } header: {
            SectionHeading(text: T("GamesKeyMapHeader.Text"))
        }
    }

    /// Import: asks for a key map file and adds the map for the app the file names.
    private func importKeyMap() {
        if let file = Shell.askKeyMapToImport() {
            Task { await vm.importKeyMap(file) }
        }
    }

    /// Export: asks where to write the app's key map, and writes it there.
    private func exportKeyMap(_ map: KeyMapRow) {
        if let file = Shell.askKeyMapExportPath(map.package) {
            Task { await vm.exportKeyMap(map.package, file) }
        }
    }
}

/// One controller: its name, how it is connected and its battery, with its Connect to Android
/// switch, and the input test folded under it. The row stays while the controller stays
/// connected, and its values change in place as the watch reports them.
struct ControllerRow: View {
    @ObservedObject var vm: GamesViewModel
    @ObservedObject var row: GamepadRow

    var body: some View {
        DisclosureGroup {
            VStack(alignment: .leading, spacing: 6) {
                Text(T("GamesControllerTestHeader.Text"))
                Text(row.values)
                    .font(.system(.callout, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityLabel(AccessibleText.itemName(appText, "GamesControllerTestHeader.Text", row.name))
                    .accessibilityValue(row.values)
                if row.rumble {
                    Button(T("GamesControllerRumbleButton.Content")) { Task { await vm.rumble(row.key) } }
                        .disabled(vm.isBusy)
                        .accessibilityLabel(AccessibleText.itemName(appText, "GamesControllerRumbleButton.Content", row.name))
                }
            }
        } label: {
            HStack(spacing: 10) {
                Image(systemName: "gamecontroller")
                    .font(.title2)
                    .foregroundStyle(.secondary)
                    .frame(width: 32)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    RowLabel(title: row.name, detail: row.detail)
                    if row.hasBattery {
                        Note(text: row.battery)
                    }
                }
                Spacer()
                Toggle(T("GamesControllerAndroid.Text"), isOn: Binding(get: { row.android }, set: { on in Task { await vm.setControllerAndroid(row.key, on) } }))
                    .toggleStyle(.switch)
                    .disabled(vm.isBusy)
                    .accessibilityLabel(AccessibleText.itemName(appText, "GamesControllerAndroid.Text", row.name))
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(AccessibleText.itemName(appText, "GamesControllerTestHeader.Text", row.name))
    }
}

/// Add app: the installed apps that are not on the list, with a search, each with a box to
/// pick it. Add puts the ones picked on the list.
struct AddGameSheet: View {
    @ObservedObject var vm: GamesViewModel

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(T("GamesPickerHeader.Text")).font(.headline)
            TextField(T("GamesPickerSearch.PlaceholderText"), text: $vm.pickerSearch)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel(T("GamesPickerSearch.PlaceholderText"))
            if vm.pickerHasNone {
                Text(T("GamesPickerNone.Text")).foregroundStyle(.secondary)
            }
            if vm.pickerHasNoMatches {
                Text(T("GamesPickerNoMatch.Text")).foregroundStyle(.secondary)
            }
            List(vm.pickerApps) { app in
                Toggle(isOn: Binding(get: { app.picked }, set: { vm.setPicked(app.package, $0) })) {
                    HStack(spacing: 10) {
                        PngImage(data: app.icon)
                        RowLabel(title: app.label, detail: app.package)
                    }
                }
                .toggleStyle(.checkbox)
                .accessibilityLabel(app.label)
            }
            .frame(minHeight: 280)
            HStack {
                Spacer()
                Button(T("GamesPickerCancelButton.Content")) { vm.closePicker() }
                    .keyboardShortcut(.cancelAction)
                Button(T("GamesPickerAddButton.Content")) { Task { await vm.addPicked() } }
                    .keyboardShortcut(.defaultAction)
                    .disabled(!vm.canAddPicked)
            }
        }
        .padding(20)
        .frame(width: 480)
    }
}
