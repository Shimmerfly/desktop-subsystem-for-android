import AppKit
import DsaSettingsCore
import SwiftUI

/// Presses the status card's first button: starts a stopped Android, or restarts a running
/// one once the user agrees that its app windows close. The page and the menu bar both use it.
@MainActor
func pressStart(_ vm: GeneralViewModel) {
    if vm.startConfirms {
        guard Shell.confirm(T("AndroidRestartConfirm.Title"), T("RestartConfirm.Body"),
                            T("RestartButton.Content"), destructive: false) else {
            return
        }
    }
    Task { await vm.pressStart() }
}

/// General: Android's state, starting, stopping and freezing it, and the log folders.
struct GeneralPage: View {
    @ObservedObject var vm: GeneralViewModel
    @ObservedObject var settings: SettingsViewModel
    let status: StatusFollower

    var body: some View {
        Form {
            BannerSection(shown: vm.error != nil, kind: .error, title: T("GeneralErrorBar.Title"), message: vm.error ?? "")
            Section {
                HStack {
                    RowLabel(title: T("GeneralStateCard.Header"), detail: T("GeneralStateCard.Description"))
                    Spacer()
                    if vm.showsProgress {
                        ProgressView().controlSize(.small)
                            .accessibilityLabel(T("GeneralStateCard.Header"))
                    }
                    Text(vm.stateText).foregroundStyle(.secondary)
                    Button(vm.startButtonText) { pressStart(vm) }.disabled(!vm.canPressStart)
                    Button(T("StopButton.Content")) { Task { await vm.stop() } }.disabled(!vm.canStop)
                }
                if vm.hasProblem {
                    Banner(kind: .warning, title: T("ProblemBar.Title"), message: vm.problem)
                }
                if vm.hasLastReason {
                    Banner(kind: .info, title: T("LastReasonBar.Title"), message: vm.lastReason)
                }
                if vm.hasUpdateNotice {
                    Banner(kind: .info, title: T("UpdateNoticeBar.Title"), message: vm.updateNotice)
                }
            }
            Section {
                ButtonRow(title: T("FreezeNowCard.Header"), detail: T("FreezeNowCard.Description"),
                          action: T("FreezeNowButton.Content"), enabled: vm.canFreeze) {
                    Task { await vm.freeze() }
                }
            }
            Section(heading: T("GeneralMoreHeader.Text")) {
                LinkRow(title: T("OpenLogsCard.Header"), detail: T("OpenLogsCard.Description")) {
                    Shell.open(folder: Shell.userLogFolder)
                }
                LinkRow(title: T("ServiceLogsCard.Header"), detail: T("ServiceLogsCard.Description")) {
                    Shell.open(folder: Shell.serviceLogFolder(settings.logDir))
                }
                LinkRow(title: T("RefreshCard.Header"), detail: T("RefreshCard.Description")) {
                    Task { await vm.refresh() }
                }
            }
        }
        .settingsPage()
        .task {
            await vm.refresh()
            // The state as the watch says it, at each change; the task ends with the page.
            for await news in status.news() {
                vm.follow(news)
            }
        }
    }
}

/// One line of the memory page.
struct MemoryRowView: View {
    let row: MemoryRow

    var body: some View {
        LabeledContent {
            Text(row.size).monospacedDigit()
        } label: {
            RowLabel(title: row.label, detail: row.detail)
        }
    }
}

/// Memory: the limit, the VM's size, the host processes, and Android's breakdown.
struct MemoryPage: View {
    @ObservedObject var vm: MemoryViewModel
    @ObservedObject var settings: SettingsViewModel
    @State private var live = LiveFollow()
    @State private var appeared = false
    @State private var windowVisible = false

    var body: some View {
        Form {
            BannerSection(shown: vm.error != nil, kind: .error, title: T("MemoryErrorBar.Title"), message: vm.error ?? "")
            BannerSection(shown: settings.error != nil, kind: .error, title: T("SettingsErrorBar.Title"), message: settings.error ?? "")
            Section {
                Picker(selection: Binding(get: { settings.memoryLimitMb },
                                          set: { mb in Task { await settings.setMemoryLimit(mb) } })) {
                    ForEach(settings.memoryLimitChoices, id: \.mb) { choice in
                        Text(choice.label).tag(choice.mb)
                    }
                } label: {
                    RowLabel(title: T("MemoryLimitCard.Header"), detail: T("MemoryLimitCard.Description"))
                }
                .disabled(!settings.canChange)
                .accessibilityLabel(T("MemoryLimitCard.Header"))
                .accessibilityHint(T("MemoryLimitCard.Description"))
                if vm.hasVmSize {
                    ValueRow(title: T("MemoryVmSizeCard.Header"), detail: T("MemoryVmSizeCard.Description"), value: vm.vmSize)
                    if vm.guestReported {
                        LabeledContent(T("MemoryGuestUsedLabel.Text"), value: vm.guestUsed)
                    }
                    if vm.hasVmBeyondGuest {
                        LabeledContent(T("MemoryBeyondGuestLabel.Text"), value: vm.vmBeyondGuest)
                    }
                }
            }
            Section(heading: T("MemoryHostHeader.Text")) {
                ValueRow(title: T("MemoryHostTotalCard.Header"), detail: T("MemoryHostTotalCard.Description"), value: vm.hostTotal)
                ForEach(Array(vm.hostRows.enumerated()), id: \.offset) { MemoryRowView(row: $0.element) }
                if vm.hostNotRunning {
                    Text(T("MemoryHostNone.Text")).foregroundStyle(.secondary)
                }
            }
            Section(heading: T("MemoryGuestHeader.Text")) {
                if vm.guestReported {
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text(T("MemoryGuestTotalCard.Header"))
                            Spacer()
                            Text("\(vm.guestAvailable) \(T("MemoryAvailableOf.Text")) \(vm.guestTotal)").monospacedDigit()
                        }
                        ProgressView(value: vm.guestUsedFraction)
                            .accessibilityLabel(T("MemoryGuestTotalCard.Header"))
                        Note(text: vm.guestAge)
                    }
                    ForEach(Array(vm.guestRows.enumerated()), id: \.offset) { MemoryRowView(row: $0.element) }
                } else {
                    Banner(kind: .info, title: T("MemoryGuestNoneBar.Title"), message: T("MemoryGuestNoneBar.Message"),
                           announces: false)
                }
            }
            if vm.kernelReported {
                Section(heading: T("MemoryKernelHeader.Text")) {
                    ForEach(Array(vm.kernelRows.enumerated()), id: \.offset) { MemoryRowView(row: $0.element) }
                }
            }
            if vm.guestReported {
                Section(heading: T("MemoryTopHeader.Text")) {
                    ForEach(Array(vm.guestProcessRows.enumerated()), id: \.offset) { MemoryRowView(row: $0.element) }
                }
            }
        }
        .settingsPage()
        .toolbar {
            Button { Task { await vm.refresh() } } label: { Label(T("MemoryRefreshButton.Content"), systemImage: "arrow.clockwise") }
        }
        // The numbers are live: one `dsa memory --watch` process runs while the page is seen,
        // reads the report once a second over one connection and says it when it changed, and
        // ends the moment the page is left or its window is minimised, hidden or covered.
        // Nothing tells how much memory a VM uses as it changes.
        .background(WindowVisibility { visible in
            windowVisible = visible
            live.update(appeared: appeared, windowVisible: visible) { await vm.follow() }
        })
        .onAppear {
            appeared = true
            live.update(appeared: true, windowVisible: windowVisible) { await vm.follow() }
        }
        .onDisappear {
            appeared = false
            live.update(appeared: false, windowVisible: windowVisible) {}
        }
        .task { await settings.load() }
    }
}

/// Display and GPU: the render GPU, the main display's GPU, and restarting the window manager.
struct DisplayPage: View {
    @ObservedObject var vm: SettingsViewModel

    var body: some View {
        Form {
            BannerSection(shown: vm.error != nil, kind: .error, title: T("SettingsErrorBar.Title"), message: vm.error ?? "")
            Section {
                Picker(selection: Binding(get: { vm.selectedGpu },
                                          set: { value in Task { await vm.setRenderGpu(value) } })) {
                    ForEach(vm.gpuChoices, id: \.value) { choice in
                        Text(choice.label).tag(choice.value)
                    }
                } label: {
                    RowLabel(title: T("RenderGpuCard.Header"), detail: T("RenderGpuCard.Description"))
                }
                .disabled(!vm.canChange)
                .accessibilityLabel(T("RenderGpuCard.Header"))
                .accessibilityHint(T("RenderGpuCard.Description"))
                ValueRow(title: T("DisplayGpuCard.Header"), detail: T("DisplayGpuCard.Description"), value: vm.displayGpuName)
                Banner(kind: .info, title: "", message: T("RenderGpuAppliesBar.Message"), announces: false)
            }
            Section {
                ButtonRow(title: T("RestartWindowManagerCard.Header"), detail: T("RestartWindowManagerCard.Description"),
                          action: T("RestartWindowManagerButton.Content")) {
                    guard Shell.confirm(T("RestartWindowManagerTitle"), T("RestartWindowManagerBody"),
                                        T("RestartWindowManagerAction"), destructive: false) else {
                        return
                    }
                    Task {
                        if let problem = await Shell.restartWindowManager() {
                            Shell.tell(T("RestartWindowManagerFailed"), problem)
                        }
                    }
                }
            }
        }
        .settingsPage()
        .task { await vm.load() }
    }
}

/// Changes a setting that applies to every user by running dsa as an administrator, then
/// shows what the service keeps.
@MainActor
func changeAsAdministrator(_ settings: SettingsViewModel, _ args: [String]) async {
    if let problem = await Shell.runDsaElevated(args) {
        Shell.tell(T("SettingsErrorBar.Title"), problem)
    }
    await settings.load()
}

/// A switch that only an administrator changes: the switch itself for one, and for anyone
/// else the button that asks macOS for an administrator's password.
struct AdministratorSwitchRow: View {
    let title: String
    let detail: String
    let isOn: Bool
    let canChange: Bool
    let needsAdministrator: Bool
    let set: (Bool) async -> Void
    let asAdministrator: () -> Void

    var body: some View {
        HStack {
            RowLabel(title: title, detail: detail)
            Image(systemName: "lock.shield").foregroundStyle(.secondary).help(T("AdminShield.ToolTip"))
                .accessibilityLabel(T("AdminShield.ToolTip"))
            Spacer()
            if needsAdministrator {
                Button(T("ChangeAsAdmin.Content"), action: asAdministrator)
                    .accessibilityLabel(AccessibleText.itemName(appText, "ChangeAsAdmin.Content", title))
            }
            // The switch has no label on screen: its row's title is its name, and the shield's
            // words follow it, so VoiceOver does not leave them to a tool tip.
            Toggle("", isOn: Binding(get: { isOn }, set: { value in Task { await set(value) } }))
                .labelsHidden()
                .toggleStyle(.switch)
                .disabled(!canChange)
                .accessibilityLabel(title)
                .accessibilityHint(detail.isEmpty ? T("AdminShield.ToolTip") : detail + "\n" + T("AdminShield.ToolTip"))
        }
    }
}

/// Updates: the Android image (the version that runs, the version it follows, its update with
/// the download's progress, and choosing a supported version), then DSA itself (automatic
/// updates, the release channel, installing now).
struct UpdatesPage: View {
    @ObservedObject var vm: SettingsViewModel
    @ObservedObject var android: AndroidVersionViewModel
    @ObservedObject var general: GeneralViewModel
    @ObservedObject var update: ProgramUpdateViewModel
    let status: StatusFollower

    var body: some View {
        Form {
            BannerSection(shown: vm.error != nil, kind: .error, title: T("SettingsErrorBar.Title"), message: vm.error ?? "")
            BannerSection(shown: android.error != nil, kind: .error, title: T("SettingsErrorBar.Title"), message: android.error ?? "")
            BannerSection(shown: vm.needsAdministrator, kind: .warning, title: T("AdminBar.Title"), message: T("AdminBar.Message"))
            Section(heading: T("UpdatesAndroidHeader.Text")) {
                HStack {
                    Text(android.versionText).font(.title3.weight(.semibold))
                    Spacer()
                    if android.isBusy {
                        ProgressView().controlSize(.small)
                            .accessibilityLabel(T("A11y_Loading"))
                    }
                    Text(android.imageVersion).foregroundStyle(.secondary).textSelection(.enabled)
                }
                // Without an image there is no build or security patch to show.
                if android.hasImage {
                    LabeledContent(T("AndroidBuildCard.Header"), value: android.buildId)
                    LabeledContent(T("AndroidPatchCard.Header"), value: android.securityPatch)
                }
                LabeledContent(T("AndroidFollowsCard.Header"), value: android.channelText)
                HStack(alignment: .firstTextBaseline) {
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(alignment: .firstTextBaseline) {
                            RowLabel(title: T("AndroidUpdateCard.Header"), detail: android.updateStatusText)
                            Image(systemName: "lock.shield").foregroundStyle(.secondary).help(T("AdminShield.ToolTip"))
                                .accessibilityLabel(T("AdminShield.ToolTip"))
                        }
                        if let percent = android.downloadPercent {
                            ProgressView(value: Double(percent), total: 100)
                                .accessibilityLabel(T("AndroidUpdateCard.Header"))
                        }
                    }
                    Spacer()
                    // Shown while a downloaded image waits for this user's Android to restart.
                    if android.isRestartPending {
                        Button(T("AndroidRestartButton.Content")) { restartNow() }
                            .buttonStyle(.borderedProminent)
                            .disabled(!android.canRestartNow)
                    }
                    Button(T("AndroidCheckButton.Content")) { checkNow() }.disabled(!android.canCheckNow)
                        .accessibilityHint(T("AdminShield.ToolTip"))
                }
                SwitchRow(title: T("ImageAutoRestartCard.Header"), detail: T("ImageAutoRestartCard.Description"),
                          isOn: vm.imageAutoRestart, enabled: vm.canChange) { await vm.setImageAutoRestart($0) }
                AdministratorSwitchRow(
                    title: T("ImageUpdatesCard.Header"), detail: T("ImageUpdatesCard.Description"),
                    isOn: vm.imageUpdates, canChange: vm.canChangeImageUpdates,
                    needsAdministrator: vm.imageUpdatesNeedAdministrator, set: { await vm.setImageUpdates($0) }) {
                    Task { await changeAsAdministrator(vm, ["settings", "set", "image-updates", vm.imageUpdates ? "off" : "on"]) }
                }
                HStack {
                    Picker(selection: $android.selectedChannel) {
                        ForEach(android.choices, id: \.channel) { choice in
                            Text(choice.label).tag(Optional(choice.channel))
                        }
                    } label: {
                        HStack(alignment: .firstTextBaseline) {
                            RowLabel(title: T("AndroidChooseCard.Header"),
                                     detail: T("AndroidChooseCard.Description") + "\n" + android.supportedText)
                            Image(systemName: "lock.shield").foregroundStyle(.secondary).help(T("AdminShield.ToolTip"))
                                .accessibilityLabel(T("AdminShield.ToolTip"))
                        }
                    }
                    .accessibilityLabel(T("AndroidChooseCard.Header"))
                    .accessibilityHint(T("AdminShield.ToolTip"))
                    Button(T("AndroidApplyButton.Content")) { apply() }.disabled(!android.canApply)
                        .accessibilityHint(T("AdminShield.ToolTip"))
                }
                Note(text: T("AndroidChooseNote.Text"))
            }
            Section(heading: T("UpdatesProgramHeader.Text")) {
                if general.hasUpdateNotice {
                    Banner(kind: .info, title: T("UpdateNoticeBar.Title"), message: general.updateNotice)
                }
                AdministratorSwitchRow(
                    title: T("ProgramUpdatesCard.Header"), detail: T("ProgramUpdatesCard.Description"),
                    isOn: vm.programUpdates, canChange: vm.canChangeProgramUpdates,
                    needsAdministrator: vm.programUpdatesNeedAdministrator, set: { await vm.setProgramUpdates($0) }) {
                    Task { await changeAsAdministrator(vm, ["settings", "set", "program-updates", vm.programUpdates ? "off" : "on"]) }
                }
                AdministratorSwitchRow(
                    title: T("PrereleaseUpdatesCard.Header"), detail: T("PrereleaseUpdatesCard.Description"),
                    isOn: vm.prereleaseUpdates, canChange: vm.canChangePrereleaseUpdates,
                    needsAdministrator: vm.prereleaseUpdatesNeedAdministrator, set: { await vm.setPrereleaseUpdates($0) }) {
                    Task { await changeAsAdministrator(vm, ["settings", "set", "prerelease-updates", vm.prereleaseUpdates ? "off" : "on"]) }
                }
                // An update of DSA while it runs, across the service's restart, and how it ended.
                if update.inProgress {
                    VStack(alignment: .leading, spacing: 4) {
                        Text(update.phaseText).font(.headline)
                        if update.hasVersion {
                            Text(update.versionText).foregroundStyle(.secondary)
                        }
                        Text(update.keepOpenText).foregroundStyle(.secondary)
                        ProgressView().progressViewStyle(.linear)
                            .accessibilityLabel(T("ProgramUpdateCard.Header"))
                    }
                }
                if update.isApplied {
                    Banner(kind: .success, title: T("ProgramUpdateDone.Title"), message: update.appliedText)
                }
                if update.isFailed {
                    Banner(kind: .error, title: T("UpdateNowFailed"), message: update.failedText)
                }
                ButtonRow(title: T("UpdateNowCard.Header"), detail: T("UpdateNowCard.Description"),
                          action: T("UpdateNowButton.Content"), enabled: vm.canUpdateNow && update.canStartUpdate,
                          busy: update.inProgress) {
                    guard Shell.confirm(T("UpdateNowTitle"), T("UpdateNowBody"), T("UpdateNowAction")) else {
                        return
                    }
                    Task {
                        let answer = await update.updateNow()
                        if let error = update.error {
                            Shell.tell(T("UpdateNowFailed"), error)
                        } else if let answer, answer.installing == nil {
                            // Nothing newer: the service says why.
                            Shell.tell(T("UpdateNowTitle"), answer.detail)
                        }
                    }
                }
                Note(text: T("UpdatesMachineNote.Text"))
            }
        }
        .settingsPage()
        .task {
            await update.poll()
            await vm.load()
            await android.load()
            await general.poll()
            // The version is read again when the watch says the Android versions changed (an
            // image downloaded or put in place, a trial boot ended, a restart that waits); the
            // task ends when the page goes away.
            for await news in status.news() {
                if case .androidVersions = news {
                    await android.refresh()
                }
            }
        }
        .task {
            // An update of DSA is followed more closely, across the service's restart; once the
            // new service answers, the page reads what it says now, its version among it.
            update.cameBack = {
                Task {
                    await vm.load()
                    await android.load()
                    await general.poll()
                }
            }
            // The status the watch says carries where an update stands, so nothing is asked. A
            // service that went away during an update gets one deadline, after which the page
            // says it did not come back.
            var deadline: Task<Void, Never>?
            for await news in status.news() {
                update.follow(news)
                general.follow(news)
                if case .status = news {
                    deadline?.cancel()
                    deadline = nil
                } else if case .unreachable = news, update.away, deadline == nil {
                    deadline = Task { @MainActor in
                        try? await Task.sleep(nanoseconds: UInt64((ProgramUpdateViewModel.restartLimit + 1) * 1_000_000_000))
                        if !Task.isCancelled {
                            update.follow(news)
                        }
                    }
                }
            }
            deadline?.cancel()
        }
    }

    /// Asks the service to look for an Android image now. The image is shared by every user of
    /// this Mac, so an administrator asks; macOS asks for an administrator's password.
    private func checkNow() {
        Task {
            if Shell.isAdministrator {
                await android.checkNow()
                return
            }
            if let problem = await Shell.runDsaElevated(android.checkArguments) {
                Shell.tell(T("SettingsErrorBar.Title"), problem)
            }
            await android.load()
        }
    }

    /// Restarts Android now into the downloaded image, after the user agrees that its app
    /// windows close. The restart is the user's own Android's, so no administrator is asked.
    private func restartNow() {
        guard let version = android.restartPending,
              Shell.confirm(T("AndroidRestartConfirm.Title"), appText.format("AndroidRestartConfirm.Body", version),
                            T("AndroidRestartButton.Content"), destructive: false) else {
            return
        }
        Task { await android.restartNow() }
    }

    private func apply() {
        guard let choice = android.selected else {
            return
        }
        let move = android.moveTo(choice)
        let confirmed: Bool
        switch move {
        case .down:
            // Moving down loses data, so the user reads what goes first.
            confirmed = Shell.confirm(T("AndroidDownConfirm.Title"), android.downWarning(choice), T("AndroidDownConfirm.Action"))
        case .up:
            confirmed = Shell.confirm(T("AndroidUpConfirm.Title"), android.upWarning(choice), T("AndroidApplyButton.Content"), destructive: false)
        case .same:
            confirmed = true
        }
        Task {
            guard confirmed else {
                await android.load()
                return
            }
            let erase = move == .down
            // The image is shared by every user of this Mac, so the service takes the choice
            // from an administrator only; macOS asks for an administrator's password.
            if Shell.isAdministrator {
                await android.use(choice, eraseData: erase)
                return
            }
            if let problem = await Shell.runDsaElevated(AndroidVersionViewModel.useArguments(choice, eraseData: erase)) {
                Shell.tell(T("SettingsErrorBar.Title"), problem)
            }
            await android.load()
        }
    }
}

/// About: the versions, the boot animation, the licences, the source code, and the trademark
/// notices.
struct AboutPage: View {
    @ObservedObject var vm: SettingsViewModel

    var body: some View {
        Form {
            Section {
                HStack(spacing: 14) {
                    Image(nsImage: NSApp.applicationIconImage).resizable().frame(width: 64, height: 64)
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(T("AboutProductCard.Header")).font(.title3.weight(.semibold))
                        Text(T("AboutProductCard.Description")).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Text(Shell.appVersion).foregroundStyle(.secondary)
                }
            }
            Section {
                LabeledContent(T("AboutAppVersionCard.Header"), value: Shell.appVersion)
                LabeledContent(T("AboutServiceVersionCard.Header"), value: vm.serviceVersion)
                if vm.hasAndroidVersion {
                    ValueRow(title: T("AboutAndroidVersionCard.Header"), detail: T("AboutAndroidVersionCard.Description"),
                             value: vm.androidVersion)
                }
                LinkRow(title: T("AboutBootAnimationCard.Header"), detail: T("AboutBootAnimationCard.Description")) {
                    if let problem = Shell.playBootAnimation() {
                        Shell.tell(T("AboutBootAnimationCard.Header"), problem)
                    }
                }
                LinkRow(title: T("AboutLicenseCard.Header"), detail: T("AboutLicenseCard.Description")) {
                    Shell.open(folder: Shell.licenseFolder)
                }
                LabeledContent(T("AboutSourceCard.Header")) {
                    Link("github.com/thisisthepy/desktop-subsystem-for-android",
                         destination: URL(string: "https://github.com/thisisthepy/desktop-subsystem-for-android")!)
                }
            }
            Section {
                Note(text: T("AboutIndependent.Text"))
                Note(text: T("AboutTrademark.Text"))
                Note(text: T("AboutRobotAttribution.Text"))
            }
        }
        .settingsPage()
        .task { await vm.load() }
    }
}
