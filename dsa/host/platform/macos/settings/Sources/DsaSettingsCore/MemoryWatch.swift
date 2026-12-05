import Foundation

/// What one line of `dsa memory --watch` says.
public enum MemoryNews: Equatable {
    /// The report, as it is when the watch begins and each time it changed.
    case memory(MemoryReport)
    /// The service refused to give the report.
    case error(String)
    /// The service cannot be reached until it starts listening again.
    case unreachable(String)
}

extension DsaService {
    /// `dsa memory --watch`: one process that reads the report once a second (Task Manager's
    /// normal update speed) over one connection, and prints a line only when it changed.
    static let memoryWatchArgs = ["memory", "--watch"]

    /// The news in one line of `dsa memory --watch`, or nil for a line that is not one.
    public static func parseMemoryLine(_ line: String) -> MemoryNews? {
        guard let json = try? Json.parse(line), json.isObject, let event = json["event"].string else {
            return nil
        }
        switch event {
        case "memory": return .memory(readMemory(json))
        case "error": return .error(json["reason"].string ?? "")
        case "unreachable": return .unreachable(json["reason"].string ?? "")
        default: return nil
        }
    }
}
