import Foundation

/// One choice of render GPU: what the list shows and the value the setting keeps.
public struct GpuChoice: Equatable, Hashable, Sendable {
    public var label: String
    public var value: String
}

/// One choice of memory limit: what the list shows and the size in MiB (0 is automatic).
public struct MemoryLimitChoice: Equatable, Hashable, Sendable {
    public var label: String
    public var mb: Int
}

/// The settings the Memory, Display, Updates, Network, Advanced and About pages show and
/// change.
@MainActor
public final class SettingsViewModel: ObservableObject {
    /// The smallest limit the service takes, in MiB. Android does not start in less.
    public static let smallestMemoryLimitMb = 2048
    static let offeredLimitsMb = [2048, 3072, 4096, 6144, 8192, 12288, 16384]
    /// The dsa commands the Advanced page's command line card shows, each on its own row with
    /// a copy button that copies only that command. They are separate commands, not a pipeline.
    public static let commandLineCommands = ["dsa status", "dsa settings", "dsa memory"]

    private let service: DsaService
    private let text: TextSource

    @Published public private(set) var settings: SettingsInfo?
    @Published public private(set) var arm: ArmTranslationInfo?
    @Published public private(set) var gpus: [GpuInfo] = []
    @Published public private(set) var error: String?
    @Published public private(set) var isBusy = false
    @Published public private(set) var isResetting = false
    /// Whether Google's ARM translator is being downloaded and installed now.
    @Published public private(set) var isFetchingGoogleArm = false
    /// Whether the last reset finished, so the page can say the data is gone.
    @Published public private(set) var resetDone = false
    /// Whether the app runs as an administrator (root). The settings that apply to every
    /// user are taken only from one; the pages offer to change them as an administrator.
    @Published public var isAdministrator = false
    /// Root elevation as the app first read it, to tell when a change waits for the next start
    /// of Android.
    private var rootElevationAtStart: Bool?

    public init(service: DsaService, text: TextSource) {
        self.service = service
        self.text = text
    }

    public var loaded: Bool { settings != nil }
    public var hasError: Bool { error != nil }
    public var canChange: Bool { loaded && !isBusy }

    public var freeze: Bool { settings?.freeze ?? false }
    /// Whether web links apps in Android open go to Android apps instead of the default browser.
    public var linksInAndroid: Bool { settings?.linksInAndroid ?? false }
    /// Whether text copied on the Mac can be pasted in Android, and the reverse.
    public var clipboard: Bool { settings?.clipboard ?? true }
    /// Whether the chosen folders show in Android's shared storage.
    public var fileSharing: Bool { settings?.fileSharing ?? true }
    /// Whether the folder choices can be changed: only while sharing is on.
    public var canChooseFolders: Bool { canChange && fileSharing }
    public func isFolderShared(_ folder: String) -> Bool {
        (settings?.folders ?? SettingsInfo.allFolders).contains(folder)
    }

    /// The page of System Settings where the user allows a program into their folders.
    public static let folderPrivacyLink =
        "x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders"

    /// Says which shared folders macOS keeps from Android, when it keeps any.
    public var refusedFoldersTitle: String? { foldersTitle("SharedFolderRefused.Title", .refused) }
    /// Says which shared folders wait to be opened, when any does.
    public var waitingFoldersTitle: String? { foldersTitle("SharedFolderWaiting.Title", .waiting) }

    private func foldersTitle(_ key: String, _ state: SharedFolderState) -> String? {
        guard let settings, settings.fileSharing else { return nil }
        let folders = SettingsInfo.allFolders.filter { settings.sharedFolderStates[$0] == state }
        guard !folders.isEmpty else { return nil }
        return text.format(key, folders.map { text.get("Folder_\($0)") }.joined(separator: ", "))
    }

    public var developerMode: Bool { settings?.developerMode ?? false }
    /// Developer mode, auto-connect and the adb port change only while the organization's
    /// policy does not decide developer mode.
    public var canChangeDeveloperMode: Bool { canChange && !developerModeManaged }
    public var adbPort: Int { settings?.adbPort ?? SettingsInfo.defaultAdbPort }
    public var adbConnect: String { settings?.adbConnect ?? "adb connect 127.0.0.1:\(SettingsInfo.defaultAdbPort)" }
    /// Whether developer mode's port is attached to this Mac's adb server by itself, so adb and
    /// Android Studio list Android without adb connect.
    public var adbAutoConnect: Bool { settings?.adbAutoConnect ?? true }
    /// Where auto-connect stands, as the service last reported it.
    public var adbAutoConnectState: AdbAutoConnectState { settings?.adbAutoConnectState ?? .off }
    /// Where auto-connect stands, in the user's language.
    public var adbAutoConnectStateText: String { text.get(adbAutoConnectState.textKey) }

    // MARK: ARM translation

    public var armTranslation: Bool { settings?.armTranslation ?? true }
    public var armSupported: Bool { arm?.supported ?? false }
    public var hasArmPackage: Bool { arm?.package != nil }
    public var canRemoveArmTranslation: Bool { canChange && hasArmPackage }
    public var armRestartNeeded: Bool { arm?.restartNeeded ?? false }
    /// Whether the image carries a default translator. Only an x86_64 image does; an arm64
    /// one, which every Apple silicon Mac runs, runs ARM apps itself.
    public var hasArmDefault: Bool { arm?.defaultPackage != nil }
    /// The remove row shows only where there is no default translator: where there is one,
    /// removing the package is going back to it, which its own row does.
    public var showsArmRemove: Bool { !hasArmDefault }
    /// Whether the default translator can be chosen again: a package is installed in its place.
    public var canUseDefaultArmTranslator: Bool { canChange && hasArmDefault && hasArmPackage }
    /// What the default translator is, and what going back to it does.
    public var armDefaultDescription: String {
        guard let d = arm?.defaultPackage else { return "" }
        return text.format("Arm_DefaultDescription", d.name, d.version, d.license.isEmpty ? text.get("Arm_NoLicense") : d.license)
    }

    /// One line on whether ARM apps run, and with what.
    public var armStatus: String {
        guard let arm else {
            return text.get("Arm_NotSupported")
        }
        if let translator = arm.translator {
            let license = translator.license.isEmpty ? text.get("Arm_NoLicense") : translator.license
            if translator.source == .builtIn {
                return text.format("Arm_SupportedDefault", translator.name, translator.version, license)
            }
            return text.format("Arm_Supported", translator.name, translator.version, license)
        }
        if !arm.enabled, let package = arm.package {
            return text.format("Arm_TurnedOff", package.name, package.version)
        }
        if !arm.enabled, let builtIn = arm.defaultPackage {
            return text.format("Arm_DefaultTurnedOff", builtIn.name, builtIn.version)
        }
        return text.get("Arm_NotSupported")
    }

    /// The ABIs the running Android installs apps for, or that it is not running.
    public var armAbis: String {
        guard let android = arm?.android else {
            return text.get("Arm_NotRunning")
        }
        return text.format("Arm_Abis", android.abilist.isEmpty ? "?" : android.abilist)
    }

    /// Whether the section offers Google's ARM translator. On an ARM64 Mac Android runs ARM
    /// apps itself, so dsa says it is not offered, and a service that cannot say offers nothing.
    public var showsGoogleArm: Bool { arm?.googleFetchAvailable ?? false }
    public var canFetchGoogleArm: Bool { canChange && showsGoogleArm }
    public var googleArmTermsUrl: String { DsaService.googleArmTermsUrl }

    /// What the confirmation says before anything is downloaded: where it comes from, and the
    /// terms the user accepts.
    public var googleArmNotice: String {
        text.format("ArmGoogle_Notice", DsaService.googleArmSource, DsaService.googleArmTermsUrl)
    }

    // MARK: Updates

    public var programUpdates: Bool { settings?.programUpdates ?? false }
    public var imageUpdates: Bool { settings?.imageUpdates ?? false }
    public var programUpdatesAvailable: Bool { settings?.programUpdatesAvailable ?? false }
    public var imageUpdatesAvailable: Bool { settings?.imageUpdatesAvailable ?? false }
    public var prereleaseUpdates: Bool { settings?.prereleaseUpdates ?? false }
    public var updateChannelAvailable: Bool { settings?.updateChannelAvailable ?? false }
    public var canChangePrereleaseUpdates: Bool { canChange && updateChannelAvailable && isAdministrator }
    public var prereleaseUpdatesNeedAdministrator: Bool { canChange && updateChannelAvailable && !isAdministrator }
    public var canChangeProgramUpdates: Bool { canChange && programUpdatesAvailable && isAdministrator }
    public var canChangeImageUpdates: Bool { canChange && imageUpdatesAvailable && isAdministrator }
    /// Whether a switch can be changed only by running dsa as an administrator.
    public var programUpdatesNeedAdministrator: Bool { canChange && programUpdatesAvailable && !isAdministrator }
    public var imageUpdatesNeedAdministrator: Bool { canChange && imageUpdatesAvailable && !isAdministrator }
    public var needsAdministrator: Bool {
        loaded && !isAdministrator && (programUpdatesAvailable || imageUpdatesAvailable || updateChannelAvailable)
    }
    /// Whether the newest version can be installed now; any user may ask.
    public var canUpdateNow: Bool { canChange && programUpdatesAvailable }

    // MARK: About

    public var serviceVersion: String { settings?.version ?? "" }
    public var androidVersion: String { settings?.androidVersion ?? "" }
    public var hasAndroidVersion: Bool { !(settings?.androidVersion ?? "").isEmpty }
    public var logDir: String { settings?.logDir ?? "" }
    public var hasLogDir: Bool { !(settings?.logDir ?? "").isEmpty }

    // MARK: Display

    public var renderGpu: String { settings?.renderGpu ?? "display" }

    /// The GPU that drives the main display, when it is known.
    public var displayGpuName: String { gpus.first(where: \.primaryDisplay)?.name ?? "" }

    /// The three kinds, then each GPU of this machine by name.
    public var gpuChoices: [GpuChoice] {
        var choices = [
            GpuChoice(label: text.get("Gpu_Display"), value: "display"),
            GpuChoice(label: text.get("Gpu_Integrated"), value: "integrated"),
            GpuChoice(label: text.get("Gpu_Discrete"), value: "discrete"),
        ]
        for gpu in gpus where !choices.contains(where: { $0.value == gpu.name }) {
            choices.append(GpuChoice(label: gpu.name, value: gpu.name))
        }
        // A name chosen before that matches no GPU found now still shows as chosen.
        if !choices.contains(where: { $0.value.caseInsensitiveCompare(renderGpu) == .orderedSame }) {
            choices.append(GpuChoice(label: renderGpu, value: renderGpu))
        }
        return choices
    }

    /// The choice the setting names, as the list spells it.
    public var selectedGpu: String {
        gpuChoices.first(where: { $0.value.caseInsensitiveCompare(renderGpu) == .orderedSame })?.value ?? "display"
    }

    // MARK: Memory limit and traces

    /// The most memory the user's Android may grow to, in MiB; 0 is automatic.
    public var memoryLimitMb: Int { settings?.memoryLimitMb ?? 0 }

    public var memoryLimitText: String {
        memoryLimitMb == 0 ? text.get("MemoryLimit_Auto") : SettingsViewModel.limitSize(memoryLimitMb)
    }

    static func limitSize(_ mb: Int) -> String {
        mb % 1024 == 0 ? "\(mb / 1024) GB" : "\(mb) MB"
    }

    /// Automatic, then the sizes on offer, then a size set elsewhere (with `dsa settings set
    /// memory-limit`) that is none of them.
    public var memoryLimitChoices: [MemoryLimitChoice] {
        var sizes = SettingsViewModel.offeredLimitsMb
        if memoryLimitMb != 0 && !sizes.contains(memoryLimitMb) {
            sizes.append(memoryLimitMb)
            sizes.sort()
        }
        return [MemoryLimitChoice(label: text.get("MemoryLimit_Auto"), mb: 0)]
            + sizes.map { MemoryLimitChoice(label: SettingsViewModel.limitSize($0), mb: $0) }
    }

    /// Whether every DSA process writes the input trace to its log.
    public var inputTrace: Bool { settings?.inputTrace ?? false }
    /// Whether every DSA process writes each stage of each resize to its log.
    public var resizeTrace: Bool { settings?.resizeTrace ?? false }
    /// The traces are the computer's settings, so only an administrator changes them.
    public var canChangeTraces: Bool { canChange && isAdministrator }
    public var tracesNeedAdministrator: Bool { canChange && !isAdministrator }

    // MARK: Root access

    /// Whether apps in Android may ask for root through an administrator's approval. Off by
    /// default.
    public var rootElevation: Bool { settings?.rootElevation ?? false }
    /// The switch moves only for an administrator: it applies to every user of this Mac. It
    /// does not move at all while the organization's policy decides it.
    public var canChangeRootElevation: Bool { canChange && isAdministrator && !rootElevationManaged }
    /// Whether the switch can be changed only as an administrator, so the page says why it
    /// does not move and offers to change it as one.
    public var rootElevationNeedsAdministrator: Bool { canChange && !isAdministrator && !rootElevationManaged }
    /// Whether the switch differs from what it was when the app first read it. The change
    /// applies from the next start of Android, which the page says.
    public var rootElevationRestartNeeded: Bool {
        loaded && rootElevationAtStart.map { $0 != rootElevation } == true
    }
    /// Where each request and its result is recorded: the service log.
    public var rootElevationLog: String {
        if let dir = settings?.logDir, !dir.isEmpty {
            return text.format("RootElevation_LogAt", dir)
        }
        return text.get("RootElevation_LogUnknown")
    }

    public func setRootElevation(_ on: Bool) async {
        if on == rootElevation && loaded {
            return
        }
        await change { try await service.setRootElevation(on) }
    }

    /// The two ways this account's root requests are approved, "admin" first, the default.
    public static let rootApprovals = ["admin", "owner"]
    /// Their words, in the same order.
    public var rootApprovalChoices: [String] { [text.get("RootApproval_Admin"), text.get("RootApproval_Owner")] }
    /// How this account's root requests are approved: "admin" unless it switched.
    public var rootApproval: String { settings?.rootApproval ?? "admin" }
    public var rootApprovalIndex: Int { rootApproval == "owner" ? 1 : 0 }
    /// The mode is this account's own, so any user changes it while root elevation is on.
    public var canChangeRootApproval: Bool { canChange && rootElevation && !rootApprovalManaged }

    /// Switches this account's approval mode to the one at `index`.
    public func setRootApproval(_ index: Int) async {
        guard Self.rootApprovals.indices.contains(index), Self.rootApprovals[index] != rootApproval else {
            return
        }
        let mode = Self.rootApprovals[index]
        await change { try await service.setRootApproval(mode) }
    }

    // MARK: Management

    /// Whether the organization's policy decides the setting `name` (its dsa name, such as
    /// "install-policy"), so the page locks its control and says who decides it.
    public func isManaged(_ name: String) -> Bool { settings?.managed.contains(name) ?? false }

    public var installPolicyManaged: Bool { isManaged("install-policy") }
    public var installAllowlistManaged: Bool { isManaged("install-allowlist") }
    public var rootElevationManaged: Bool { isManaged("root-elevation") }
    public var rootApprovalManaged: Bool { isManaged("root-approval") }
    /// Developer mode and the adb settings under it.
    public var developerModeManaged: Bool { isManaged("developer-mode") }

    /// Whether the organization lets the alternative stores and microG be installed.
    public var alternativeStoresAllowed: Bool { settings?.alternativeStoresAllowed ?? true }
    /// Whether the organization lets Google Play be installed.
    public var googlePlayAllowed: Bool { settings?.googlePlayAllowed ?? true }

    /// The three install modes, from the freest to the strictest, as dsa names them.
    public static let installPolicies = ["open", "no-sideload", "allowlist"]
    /// Their names, in the same order.
    public var installPolicyChoices: [String] {
        [text.get("InstallPolicy_Open"), text.get("InstallPolicy_NoSideload"), text.get("InstallPolicy_Allowlist")]
    }
    /// What each mode lets through, one line each, in the same order.
    public var installPolicyDescriptions: [String] {
        [text.get("InstallPolicy_OpenDescription"), text.get("InstallPolicy_NoSideloadDescription"),
         text.get("InstallPolicy_AllowlistDescription")]
    }
    /// The mode as the service keeps it: "open" unless someone chose otherwise.
    public var installPolicy: String { settings?.installPolicy ?? "open" }
    /// Where the mode is in `installPolicies`; a mode this app does not know reads as open.
    public var installPolicyIndex: Int { SettingsViewModel.installPolicies.firstIndex(of: installPolicy) ?? 0 }
    /// What the chosen mode lets through.
    public var installPolicyDescription: String { installPolicyDescriptions[installPolicyIndex] }

    /// The allowlist entries, as the service keeps them.
    public var installAllowlist: [String] { settings?.installAllowlist ?? [] }
    public var hasInstallAllowlist: Bool { !installAllowlist.isEmpty }

    public var canChangeInstallPolicy: Bool { canChange && !installPolicyManaged }
    public var canChangeInstallAllowlist: Bool { canChange && !installAllowlistManaged }

    /// Whether a change of the install mode or the allowlist is under way. A freer mode or a
    /// new entry waits for an administrator's approval, which can take minutes.
    @Published public private(set) var isChangingInstallPolicy = false
    /// Why the last change of the install mode or the allowlist was refused, in dsa's words.
    @Published public private(set) var installPolicyError: String?

    /// Reads an allowlist entry as typed: the certificate's SHA-256 (64 hex digits, with or
    /// without the colons keytool and apksigner print), then optionally a space and the
    /// package. Gives the entry as it is sent (the digits in lower case without colons, then
    /// the package), or nil when it does not read.
    public nonisolated static func allowlistEntry(_ typed: String) -> String? {
        let words = typed.split(whereSeparator: \.isWhitespace).map(String.init)
        guard (1...2).contains(words.count) else {
            return nil
        }
        let digits = words[0].filter { $0 != ":" }.lowercased()
        guard digits.count == 64, digits.allSatisfy(\.isHexDigit), digits.allSatisfy(\.isASCII) else {
            return nil
        }
        // Colons, where there are any, sit between every pair of digits, as the tools print them.
        if words[0].contains(":") {
            let pairs = words[0].split(separator: ":", omittingEmptySubsequences: false)
            guard pairs.count == 32, pairs.allSatisfy({ $0.count == 2 }) else {
                return nil
            }
        }
        guard words.count == 2 else {
            return digits
        }
        let package = words[1]
        let parts = package.split(separator: ".", omittingEmptySubsequences: false)
        guard package.count <= 255,
              parts.allSatisfy({ part in
                  !part.isEmpty && part.allSatisfy { c in c.isASCII && (c.isLetter || c.isNumber || c == "_") }
              }) else {
            return nil
        }
        return "\(digits) \(package)"
    }

    /// Chooses the install mode at `index` in `installPolicies`. A freer mode waits for an
    /// administrator's approval, which the service asks for.
    public func setInstallPolicy(_ index: Int) async {
        guard SettingsViewModel.installPolicies.indices.contains(index), canChangeInstallPolicy else {
            return
        }
        let mode = SettingsViewModel.installPolicies[index]
        if mode == installPolicy {
            return
        }
        await changeInstallPolicy { try await service.setInstallPolicy(mode) }
    }

    /// Adds the typed entry to the allowlist. An entry that does not read is not sent, and
    /// the section says what it takes. Gives whether the entry was added.
    @discardableResult
    public func addAllowlistEntry(_ typed: String) async -> Bool {
        guard canChangeInstallAllowlist else {
            return false
        }
        guard let entry = SettingsViewModel.allowlistEntry(typed) else {
            installPolicyError = text.get("InstallAllowlist_Invalid")
            return false
        }
        if installAllowlist.contains(entry) {
            installPolicyError = nil
            return true
        }
        return await changeInstallPolicy { try await service.addInstallAllowlistEntry(entry) }
    }

    /// Takes `entry`, as the allowlist shows it, off the allowlist.
    public func removeAllowlistEntry(_ entry: String) async {
        guard canChangeInstallAllowlist, installAllowlist.contains(entry) else {
            return
        }
        await changeInstallPolicy { try await service.removeInstallAllowlistEntry(entry) }
    }

    /// Runs a change of the install mode or the allowlist. A refusal (a managed setting, an
    /// approval not given) keeps what the service last reported and shows dsa's reason.
    @discardableResult
    private func changeInstallPolicy(_ work: () async throws -> SettingsInfo) async -> Bool {
        isBusy = true
        isChangingInstallPolicy = true
        installPolicyError = nil
        var changed = false
        do {
            settings = try await work()
            changed = true
        } catch let dsa as DsaError where dsa.problem == .refused {
            // The service's own words: which setting the organization manages, or why the
            // approval was not given.
            installPolicyError = dsa.detail
        } catch {
            installPolicyError = Format.problem(text, error)
        }
        isChangingInstallPolicy = false
        isBusy = false
        return changed
    }

    // MARK: Network

    /// What connects this Mac, or why there is nothing to say.
    public var networkConnectionText: String {
        switch settings?.network?.connection ?? .unknown {
        case .wired: return text.get("Network_ConnectionWired")
        case .wifi: return text.get("Network_ConnectionWifi")
        case .cellular: return text.get("Network_ConnectionCellular")
        case .none: return text.get("Network_ConnectionNone")
        case .off: return text.get("Network_ModeOff")
        case .unknown: return loaded ? text.get("Network_ModeUnknown") : ""
        }
    }

    /// Whether the service told a network, so its DNS servers are shown.
    public var hasNetworkDetails: Bool {
        let connection = settings?.network?.connection ?? .unknown
        return connection != .unknown && connection != .off
    }

    private func joinOrNone(_ items: [String]) -> String {
        items.isEmpty ? text.get("Network_None") : items.joined(separator: ", ")
    }

    /// The DNS servers this Mac asks, which answer Android's apps too.
    public var networkDns: String { joinOrNone(settings?.network?.dnsServers ?? []) }
    /// The ports of Android's apps.
    public var networkPorts: [PortInfo] { settings?.network?.ports ?? [] }

    /// Whether the ports are shown: with the network, and while one the user changed is still
    /// listed though Android does not run.
    public var showsNetworkPorts: Bool { hasNetworkDetails || !networkPorts.isEmpty }

    /// The app and the port, such as "Notes, port 8080 (TCP)". Apps that share an Android user are all
    /// named, as the port is open for all of them.
    public func portTitle(_ port: PortInfo) -> String {
        text.format("Network_PortTitle", port.name.isEmpty ? text.get("Network_PortUnknownApp") : port.name,
                    "\(port.port) (\(port.udp ? "UDP" : "TCP"))")
    }

    /// Where the port is reached, or why it is not, and whether the switch is for several apps.
    public func portState(_ port: PortInfo) -> String {
        let state = portReached(port)
        return port.changeable && port.shared ? state + "\n" + text.get("Network_PortShared") : state
    }

    private func portReached(_ port: PortInfo) -> String {
        let at = "localhost:\(port.hostPort)"
        if !port.changeable {
            return port.owner.isEmpty ? text.get("Network_PortNoApp") : text.get("Network_PortElsewhere")
        }
        if !port.open { return text.get("Network_PortClosed") }
        if port.taken { return text.format("Network_PortTaken", at) }
        return port.listening ? text.format("Network_PortOpen", at) : text.format("Network_PortWaiting", at)
    }

    /// Opens or closes a port at localhost.
    public func setPortOpen(_ port: PortInfo, _ open: Bool) async {
        if open == port.open { return }
        await change { try await service.setLocalhostPort(port, open: open, hostPort: port.hostPort) }
    }

    /// Has an open port reached at the typed port of this Mac. Text that is no port changes
    /// nothing.
    public func setHostPort(_ port: PortInfo, _ typed: String) async {
        guard let hostPort = SettingsViewModel.port(typed), hostPort != port.hostPort else { return }
        await change { try await service.setLocalhostPort(port, open: port.open, hostPort: hostPort) }
    }

    /// The port `typed` in a field, if it is one.
    private static func port(_ typed: String) -> Int? {
        let trimmed = typed.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty, trimmed.allSatisfy({ $0.isASCII && $0.isNumber }),
              let port = Int(trimmed), (1...65535).contains(port) else { return nil }
        return port
    }

    // MARK: Trusted certificates

    /// Whether Android trusts the root certificates a user or an administrator added to this
    /// Mac, such as those an internet filter or a company proxy installs. On by default.
    public var hostCertificates: Bool { settings?.hostCertificates ?? true }

    /// The root certificates the service found added to this Mac, in the order it lists them.
    public var importedCertificates: [ImportedCertificate] { settings?.importedCertificates ?? [] }

    /// Whether the service found no added root certificate, so the page says so.
    public var hasNoImportedCertificates: Bool { importedCertificates.isEmpty }

    /// Where a certificate was found, in the user's language; a source this app does not know
    /// is shown as the service names it.
    public func certificateSourceText(_ source: String) -> String {
        switch source {
        case "machine": return text.get("HostCertificatesSource_machine")
        case "machine_group_policy": return text.get("HostCertificatesSource_machine_group_policy")
        case "machine_enterprise": return text.get("HostCertificatesSource_machine_enterprise")
        case "user": return text.get("HostCertificatesSource_user")
        case "user_group_policy": return text.get("HostCertificatesSource_user_group_policy")
        case "admin": return text.get("HostCertificatesSource_admin")
        case "system": return text.get("HostCertificatesSource_system")
        default: return source
        }
    }

    /// Who signed a certificate, as the list's second line says it.
    public func certificateIssuerText(_ certificate: ImportedCertificate) -> String {
        text.format("HostCertificatesIssuer.Text", certificate.issuer)
    }

    public func setHostCertificates(_ on: Bool) async {
        if on == hostCertificates && loaded { return }
        await change { try await service.setHostCertificates(on) }
    }

    // MARK: Data reset

    /// What the confirmation of a data reset says is lost, and what stays.
    public var resetWarning: String { text.get("ResetData_Warning") }
    public var canResetData: Bool { !isBusy && !isResetting }

    // MARK: Loading and changing

    private func change(_ work: () async throws -> SettingsInfo) async {
        isBusy = true
        error = nil
        do {
            let read = try await work()
            rootElevationAtStart = rootElevationAtStart ?? read.rootElevation
            settings = read
        } catch {
            // The values stay as the service last reported them, so a switch moves back.
            self.error = Format.problem(text, error)
        }
        isBusy = false
    }

    /// Reads where ARM translation stands. A service that cannot say leaves the section saying
    /// ARM apps are not supported.
    private func loadArmTranslation() async {
        arm = try? await service.armTranslation()
    }

    public func load() async {
        await change { try await service.settings() }
        await loadArmTranslation()
        // The list only helps to choose; the kinds still work without it.
        gpus = (try? await service.gpus()) ?? []
    }

    public func setRenderGpu(_ value: String) async {
        if value.caseInsensitiveCompare(renderGpu) == .orderedSame && loaded {
            return
        }
        await change { try await service.setRenderGpu(value) }
    }

    public func setFreeze(_ on: Bool) async {
        if on == freeze && loaded { return }
        await change { try await service.setFreeze(on) }
    }

    public func setLinksInAndroid(_ on: Bool) async {
        if on == linksInAndroid && loaded { return }
        await change { try await service.setLinksInAndroid(on) }
    }

    public func setClipboard(_ on: Bool) async {
        if on == clipboard && loaded { return }
        await change { try await service.setClipboard(on) }
    }

    public func setFileSharing(_ on: Bool) async {
        if on == fileSharing && loaded { return }
        await change { try await service.setFileSharing(on) }
    }

    /// Shares `folder` or stops sharing it, keeping the other choices. A folder that cannot be
    /// shared changes nothing.
    public func setFolderShared(_ folder: String, _ shared: Bool) async {
        if !SettingsInfo.allFolders.contains(folder) || (shared == isFolderShared(folder) && loaded) {
            return
        }
        let wanted = SettingsInfo.allFolders.filter { $0 == folder ? shared : isFolderShared($0) }
        await change { try await service.setSharedFolders(wanted) }
    }

    /// Opens Android's shared storage in the Finder. A failure shows as the page's error.
    public func openAndroidFiles() async {
        error = nil
        do {
            _ = try await service.openAndroidFiles()
        } catch {
            self.error = Format.problem(text, error)
        }
    }

    public func setDeveloperMode(_ on: Bool) async {
        if on == developerMode && loaded { return }
        await change { try await service.setDeveloperMode(on) }
    }

    public func setAdbAutoConnect(_ on: Bool) async {
        if on == adbAutoConnect && loaded { return }
        await change { try await service.setAdbAutoConnect(on) }
    }

    /// Reads the settings again when the watch of the status says they changed: a save from
    /// another window or the command line, a move of adb auto-connect, or a change of the
    /// organization's policy, which locks or unlocks what it decides. Nothing runs on a timer.
    /// A change under way answers with the settings itself, so this waits for none.
    public func followSettings() async {
        guard !isBusy, loaded else { return }
        guard let now = try? await service.settings() else { return }
        guard !isBusy else { return }
        settings = now
    }

    /// Picks the loopback port adb connects to. Text that is not a port from 1 to 65535
    /// changes nothing.
    public func setAdbPort(_ typed: String) async {
        guard let port = SettingsViewModel.port(typed) else { return }
        if port == adbPort && loaded { return }
        await change { try await service.setAdbPort(port) }
    }

    public func setArmTranslation(_ on: Bool) async {
        if on == armTranslation && loaded { return }
        await change { try await service.setArmTranslation(on) }
        await loadArmTranslation()
    }

    public func removeArmTranslation() async {
        isBusy = true
        error = nil
        do {
            arm = try await service.removeArmTranslation()
        } catch {
            self.error = Format.problem(text, error)
        }
        isBusy = false
    }

    /// Goes back to the image's default translator: the package installed in its place is
    /// removed, from the next start of Android.
    public func useDefaultArmTranslator() async {
        isBusy = true
        error = nil
        do {
            arm = try await service.useDefaultArmTranslator()
        } catch {
            self.error = Format.problem(text, error)
        }
        isBusy = false
    }

    /// Fetches and installs Google's ARM translator, once the user has agreed to Google's terms.
    /// A refusal (a download whose hash differs, no image for this Android) leaves the section
    /// as the service last reported it, with the reason shown.
    public func fetchGoogleArmTranslator() async {
        isBusy = true
        isFetchingGoogleArm = true
        error = nil
        do {
            arm = try await service.fetchGoogleArmTranslator()
        } catch {
            self.error = Format.problem(text, error)
        }
        isFetchingGoogleArm = false
        isBusy = false
    }

    public func setProgramUpdates(_ on: Bool) async {
        if on == programUpdates && loaded { return }
        await change { try await service.setProgramUpdates(on) }
    }

    public func setImageUpdates(_ on: Bool) async {
        if on == imageUpdates && loaded { return }
        await change { try await service.setImageUpdates(on) }
    }

    /// Whether Android restarts by itself into a downloaded image: at once with no app window
    /// open, otherwise after asking or once every window is closed. On by default.
    public var imageAutoRestart: Bool { settings?.imageAutoRestart ?? true }

    public func setImageAutoRestart(_ on: Bool) async {
        if on == imageAutoRestart && loaded { return }
        await change { try await service.setImageAutoRestart(on) }
    }

    /// Whether Android starts when the user signs in. On by default. The menu bar item and
    /// `dsa settings set start-at-sign-in` change the same setting.
    /// Whether the first setup is to be shown by itself now, as the settings read last say.
    public var firstSetupDue: Bool { settings?.firstSetupDue ?? false }

    public var startAtSignIn: Bool { settings?.startAtSignIn ?? true }

    public func setStartAtSignIn(_ on: Bool) async {
        if on == startAtSignIn && loaded { return }
        await change { try await service.setStartAtSignIn(on) }
    }

    public func setPrereleaseUpdates(_ on: Bool) async {
        if on == prereleaseUpdates && loaded { return }
        await change { try await service.setPrereleaseUpdates(on) }
    }

    /// Sets the limit, in MiB (0 for automatic). A size below the smallest the service takes
    /// changes nothing.
    public func setMemoryLimit(_ mb: Int) async {
        if mb < 0 || (mb > 0 && mb < SettingsViewModel.smallestMemoryLimitMb) { return }
        if mb == memoryLimitMb && loaded { return }
        await change { try await service.setMemoryLimit(mb) }
    }

    public func setInputTrace(_ on: Bool) async {
        if on == inputTrace && loaded { return }
        await change { try await service.setInputTrace(on) }
    }

    public func setResizeTrace(_ on: Bool) async {
        if on == resizeTrace && loaded { return }
        await change { try await service.setResizeTrace(on) }
    }

    /// Erases Android's data through the service. The page asks the user first, with
    /// `resetWarning`; this does not ask again.
    public func resetData() async {
        isResetting = true
        resetDone = false
        error = nil
        do {
            try await service.resetData()
            resetDone = true
        } catch {
            self.error = Format.problem(text, error)
        }
        isResetting = false
    }

    /// Shows what failed while changing a setting another way, such as as an administrator.
    public func show(error message: String?) {
        error = message
    }
}
