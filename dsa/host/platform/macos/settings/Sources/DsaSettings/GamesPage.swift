import DsaSettingsCore
import SwiftUI

/// Games: game convenience, with "Keep game focus" for the installed games and the apps the
/// user added. An app with it on keeps running while another Android window has the focus, so
/// a game that pauses when it loses the focus plays on. Add app opens a picker of the other
/// installed apps; an added app has a Remove button and a game has none. Select all turns
/// every app of the list on, and pressed again every one off. While the page is shown it
/// follows the list as apps are installed and uninstalled.
struct GamesPage: View {
    @ObservedObject var vm: GamesViewModel
    let status: StatusFollower

    var body: some View {
        Form {
            Section {
                Note(text: T("GamesIntro.Text"))
            }
            BannerSection(shown: vm.error != nil, kind: .error, title: T("GamesErrorBar.Title"), message: vm.error ?? "")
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
                HStack {
                    SectionHeading(text: T("GamesConvenienceHeader.Text"))
                    if vm.isBusy {
                        ProgressView().controlSize(.small)
                            .accessibilityLabel(T("A11y_Loading"))
                    }
                }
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
            // The watch runs dsa as a child process; leaving the page cancels it, which ends dsa.
            await vm.watch(news: status.news())
        }
        // The list, the picker and their icons go when the page is left.
        .onDisappear { vm.release() }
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
