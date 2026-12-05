import Foundation

/// One line of the memory page: what it is, a detail, and its size.
public struct MemoryRow: Equatable, Hashable, Sendable {
    public var label: String
    public var detail: String
    public var size: String
}

/// The Memory page: the host processes that run Android, the VM's size, and Android's own
/// breakdown down to its kernel.
@MainActor
public final class MemoryViewModel: ObservableObject {
    private let service: DsaService
    private let text: TextSource
    private let stream: LogStream?

    @Published public private(set) var report: MemoryReport?
    @Published public private(set) var error: String?

    public init(service: DsaService, text: TextSource, stream: LogStream? = nil) {
        self.service = service
        self.text = text
        self.stream = stream
    }

    /// The page's total: the processes it shows as rows, each as its row shows it. dsa adds it
    /// up from the same processes.
    public var hostTotal: String { Format.size(report?.pageTotalKb ?? 0) }
    /// Whether a process of the user's Android runs: the service, which runs for the whole
    /// Mac, does not count.
    public var hostRunning: Bool { (report?.host ?? []).contains { $0.role != .service } }
    /// Whether the report says no host process of the user's Android runs.
    public var hostNotRunning: Bool { report != nil && !hostRunning }
    public var guestReported: Bool { report?.guest != nil }
    public var guestTotal: String { report?.guest.map { Format.size($0.totalKb) } ?? "" }
    public var guestAvailable: String { report?.guest.map { Format.size($0.availableKb) } ?? "" }

    private func used(_ guest: GuestMemoryInfo) -> UInt64 {
        guest.totalKb - min(guest.availableKb, guest.totalKb)
    }

    /// How full the guest's memory is, from 0 to 1.
    public var guestUsedFraction: Double {
        guard let guest = report?.guest, guest.totalKb > 0 else {
            return 0
        }
        return Double(used(guest)) / Double(guest.totalKb)
    }

    public var guestAge: String {
        report?.guest.map { text.format("Memory_ReportAge", $0.ageSeconds) } ?? ""
    }

    /// What the VM holds on the host now, or empty without a VM.
    public var vmSize: String {
        let vm = (report?.host ?? []).filter { $0.role == .vm }
        return vm.isEmpty ? "" : Format.size(vm.reduce(0) { $0 + $1.ownKb })
    }

    public var hasVmSize: Bool { !vmSize.isEmpty }

    /// What Android uses of its memory: all of it but what is free for the taking.
    public var guestUsed: String { report?.guest.map { Format.size(used($0)) } ?? "" }

    /// Free guest memory the VM still holds on the host, which the host has not taken back yet.
    public var vmBeyondGuest: String { report?.vmBeyondGuestKb.map { Format.size($0) } ?? "" }
    public var hasVmBeyondGuest: Bool { report?.vmBeyondGuestKb != nil }
    public var kernelReported: Bool { report?.guest?.kernel != nil }

    /// A row for every process the report puts on the page, so the rows add up to `hostTotal`.
    /// A role this app does not know still gets its row, under a general label.
    public var hostRows: [MemoryRow] {
        (report?.host ?? []).map { p in
            MemoryRow(label: text.get(p.role.map { role in "Role_\(role.rawValue)" } ?? "Role_Other"),
                      detail: text.format(p.role == .service ? "Memory_ServiceDetail" : "Memory_ProcessDetail",
                                          p.pid, Format.size(p.privateKb)),
                      size: Format.size(p.ownKb))
        }
    }

    /// Android's breakdown: the apps and the system, the caches, the kernel's reclaimable
    /// caches, shared memory and compressed swap, and what is free.
    public var guestRows: [MemoryRow] {
        guard let g = report?.guest else {
            return []
        }
        // What the processes cost: in memory, plus their compressed share of zram. A service that
        // does not say counts their PSS as in memory.
        let apps = g.apps ?? MemoryShare(residentKb: g.totalPssKb, compressedKb: 0)
        var rows = [
            MemoryRow(label: text.get("Memory_Apps"), detail: shareDetail(apps), size: Format.size(apps.totalKb)),
            MemoryRow(label: text.get("Memory_Cache"), detail: text.get("Memory_CacheDetail"), size: Format.size(g.cachedKb + g.buffersKb)),
            MemoryRow(label: text.get("Memory_Kernel"), detail: text.get("Memory_KernelDetail"), size: Format.size(g.slabReclaimableKb)),
            MemoryRow(label: text.get("Memory_Shared"), detail: text.get("Memory_SharedDetail"), size: Format.size(g.shmemKb)),
            MemoryRow(label: text.get("Memory_Zram"), detail: text.format("Memory_ZramDetail", Format.size(g.zramOriginalKb)),
                      size: Format.size(g.zramUsedKb)),
            MemoryRow(label: text.get("Memory_Free"), detail: text.get("Memory_FreeDetail"), size: Format.size(g.freeKb)),
        ]
        // Google Play services, which the user chose to install, on a row of its own, so what
        // it costs is not taken for what Android and DSA cost.
        if let play = g.googlePlay {
            rows.insert(MemoryRow(label: text.get("Memory_GooglePlay"),
                                  detail: text.format("Memory_GooglePlayDetail", play.processes, shareDetail(play.cost)),
                                  size: Format.size(play.cost.totalKb)), at: 1)
        }
        return rows
    }

    /// "N in memory, M compressed", the compressed part unknown when zram could not measure it.
    private func shareDetail(_ share: MemoryShare) -> String {
        text.format("Memory_AppsDetail", Format.size(share.residentKb),
                    share.compressedKb.map { Format.size($0) } ?? text.get("Memory_Unknown"))
    }

    /// The kernel's own memory, part by part, as `dsa memory` shows it.
    public var kernelRows: [MemoryRow] {
        guard let k = report?.guest?.kernel else {
            return []
        }
        var rows = [
            MemoryRow(label: text.get("Memory_KernelSlab"), detail: text.get("Memory_KernelSlabDetail"), size: Format.size(k.slabUnreclaimableKb)),
            MemoryRow(label: text.get("Memory_KernelStacks"), detail: text.get("Memory_KernelStacksDetail"), size: Format.size(k.kernelStackKb)),
            MemoryRow(label: text.get("Memory_KernelPageTables"), detail: text.get("Memory_KernelPageTablesDetail"), size: Format.size(k.pageTablesKb)),
            MemoryRow(label: text.get("Memory_KernelVmalloc"), detail: text.get("Memory_KernelVmallocDetail"), size: Format.size(k.vmallocUsedKb)),
            MemoryRow(label: text.get("Memory_KernelPercpu"), detail: text.get("Memory_KernelPercpuDetail"), size: Format.size(k.percpuKb)),
            MemoryRow(label: text.get("Memory_KernelUnaccounted"), detail: text.get("Memory_KernelUnaccountedDetail"), size: Format.size(k.unaccountedKb)),
        ]
        if let reserved = k.reservedAtBootKb {
            rows.append(MemoryRow(
                label: text.get("Memory_KernelReserved"),
                detail: text.format("Memory_KernelReservedDetail", Format.size(k.memOnlineKb), Format.size(k.cmaTotalKb)),
                size: Format.size(reserved)))
        }
        return rows
    }

    public var guestProcessRows: [MemoryRow] {
        (report?.guest?.topProcesses ?? []).map {
            MemoryRow(label: $0.name,
                      detail: $0.googlePlay
                          ? text.format("Memory_GuestProcessGooglePlay", $0.pid)
                          : text.format("Memory_GuestProcessDetail", $0.pid),
                      size: Format.size($0.cost?.totalKb ?? $0.pssKb))
        }
    }

    /// Asks for a new report, for the page's Refresh button.
    public func refresh() async {
        do {
            report = try await service.memory()
            error = nil
        } catch {
            self.error = Format.problem(text, error)
        }
    }

    /// Shows each report `dsa memory --watch` says until the task is cancelled, which ends the
    /// process. The page runs it while it is seen (`LiveFollow`); it starts no process for a
    /// refresh and runs no timer of its own.
    public func follow() async {
        guard let stream else {
            return
        }
        do {
            for try await line in stream.lines(DsaService.memoryWatchArgs) {
                switch DsaService.parseMemoryLine(line) {
                case .memory(let now):
                    report = now
                    error = nil
                case .error(let why):
                    error = Format.problem(text, DsaError(.refused, why))
                case .unreachable(let why):
                    error = Format.problem(text, DsaError(.serviceUnreachable, why))
                case nil:
                    break
                }
            }
            if !Task.isCancelled {
                error = Format.problem(text, DsaError(.serviceUnreachable, "dsa memory --watch ended"))
            }
        } catch {
            if !Task.isCancelled {
                self.error = Format.problem(text, error)
            }
        }
    }
}
