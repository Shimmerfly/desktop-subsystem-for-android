import DsaSettingsCore
import XCTest

/// The app's String Catalog: every text the app asks for is there in each of the fourteen
/// languages the app is shown in.
final class StringCatalogTests: XCTestCase {
    private var package: URL {
        URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    }

    private func catalog() throws -> [String: [String: String]] {
        let data = try Data(contentsOf: package.appendingPathComponent("Resources/Localizable.xcstrings"))
        let root = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(root["sourceLanguage"] as? String, "en")
        let strings = try XCTUnwrap(root["strings"] as? [String: Any])
        var texts: [String: [String: String]] = [:]
        for (key, entry) in strings {
            let localizations = (entry as? [String: Any])?["localizations"] as? [String: Any] ?? [:]
            var values: [String: String] = [:]
            for (language, unit) in localizations {
                values[language] = ((unit as? [String: Any])?["stringUnit"] as? [String: Any])?["value"] as? String
            }
            texts[key] = values
        }
        return texts
    }

    /// The literal keys the sources ask for: `get("...")`, `format("...")` and `T("...")`.
    private func keysInSources() throws -> Set<String> {
        let sources = package.appendingPathComponent("Sources")
        let files = FileManager.default.enumerator(at: sources, includingPropertiesForKeys: nil)?
            .compactMap { $0 as? URL }.filter { $0.pathExtension == "swift" } ?? []
        let pattern = try NSRegularExpression(pattern: #"\b(?:get|format|T)\("([A-Za-z0-9_.\-]+)""#)
        var keys = Set<String>()
        for file in files {
            let text = try String(contentsOf: file, encoding: .utf8)
            for match in pattern.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
                if let range = Range(match.range(at: 1), in: text) {
                    keys.insert(String(text[range]))
                }
            }
        }
        return keys
    }

    /// What core calls each thing on the Memory page that it describes, from its own table: the
    /// word, the title and the description.
    private func memoryDescriptions() throws -> [(about: String, title: String, text: String)] {
        let host = package.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let source = try String(contentsOf: host.appendingPathComponent("core/src/memory/breakdown.rs"), encoding: .utf8)
        let start = try XCTUnwrap(source.range(of: "= descriptions! {")).upperBound
        let end = try XCTUnwrap(source.range(of: "\n}", range: start..<source.endIndex)).lowerBound
        let table = String(source[start..<end])
        let row = try NSRegularExpression(pattern: #""([a-z_]+)",\s*"([^"]*)",\s*"([^"]*)";"#)
        return row.matches(in: table, range: NSRange(table.startIndex..., in: table)).map { match in
            let part = { (index: Int) in Range(match.range(at: index), in: table).map { String(table[$0]) } ?? "" }
            return (part(1), part(2), part(3))
        }
    }

    /// Every language the app is shown in, as the catalog names them.
    private static let languages = InterfaceLanguage.all

    /// The `{0}`, `{1}` and so on of a text, sorted, each as often as it appears.
    private static func placeholders(_ text: String) -> [String] {
        let pattern = try! NSRegularExpression(pattern: #"\{[0-9]+\}"#)
        return pattern.matches(in: text, range: NSRange(text.startIndex..., in: text))
            .compactMap { Range($0.range, in: text).map { String(text[$0]) } }
            .sorted()
    }

    func test_fr17_every_text_is_in_english_and_korean() throws {
        // U+2014, which the house style keeps out of every text.
        let emDash = String(Character(Unicode.Scalar(0x2014 as UInt32)!))
        for (key, values) in try catalog() {
            XCTAssertFalse((values["en"] ?? "").isEmpty, "\(key) has no English text")
            XCTAssertFalse((values["ko"] ?? "").isEmpty, "\(key) has no Korean text")
            for language in StringCatalogTests.languages {
                XCTAssertFalse((values[language] ?? "").contains(emDash), "\(key) has an em dash in \(language)")
            }
        }
    }

    func test_fr17_every_text_is_in_all_fourteen_languages() throws {
        XCTAssertEqual(StringCatalogTests.languages.count, 14)
        for (key, values) in try catalog() {
            let english = StringCatalogTests.placeholders(values["en"] ?? "")
            for language in StringCatalogTests.languages {
                let text = values[language] ?? ""
                XCTAssertFalse(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, "\(key) has no \(language) text")
                XCTAssertEqual(
                    StringCatalogTests.placeholders(text), english,
                    "\(key) (\(language)) fills other values than English: \(text)")
            }
        }
    }

    func test_fr17_every_text_the_app_asks_for_is_in_the_catalog() throws {
        let texts = try catalog()
        let used = try keysInSources()
        XCTAssertGreaterThan(used.count, 100)
        for key in used.sorted() {
            XCTAssertNotNil(texts[key], "\(key) is asked for but is not in Localizable.xcstrings")
        }
        // The keys made from a value at run time.
        var built = SessionStateKeys.all
        built += ["apps", "system", "kernel", "programs"].map { "MemoryPart_\($0)" }
        let described = try memoryDescriptions()
        XCTAssertEqual(described.count, 30)
        built += described.flatMap { ["MemoryRow_\($0.about)", "MemoryRow_\($0.about)_Text"] }
        for row in described {
            // dsa memory prints the same words.
            XCTAssertEqual(texts["MemoryRow_\(row.about)"]?["en"], row.title)
            XCTAssertEqual(texts["MemoryRow_\(row.about)_Text"]?["en"], row.text)
        }
        built += ["V", "D", "I", "W", "E", "F"].map { "Logs_Priority_\($0)" }
        built += ["incompatible", "conflicting-signature", "invalid-apk", "insufficient-storage", "downgrade", "blocked", "other"]
            .map { "Install_Reason_\($0)" }
        built += ["not-installed", "system-app", "blocked", "other"].map { "Apps_Refused_\($0)" }
        built += ["Documents", "Downloads", "Pictures", "Music", "Videos", "Desktop"].map { "Folder_\($0)" }
        built += ["Off", "WaitingForServer", "WaitingForAndroid", "Attached", "Detached"].map { "AdbAutoConnect_\($0)" }
        for key in ["manufacturer", "brand", "model", "device", "name", "characteristics", "fingerprint_release",
                    "fingerprint_id", "fingerprint_incremental", "fingerprint_type", "fingerprint_tags", "fingerprint"] {
            built += ["Identity_\(key)", "Identity_\(key)_Description", "Identity_\(key)_Invalid"]
        }
        for key in ["model_name", "device_name", "soc_manufacturer", "soc_model"] {
            built += ["Identity_\(key)", "Identity_\(key)_Description"]
        }
        for key in built {
            XCTAssertNotNil(texts[key], "\(key) is asked for but is not in Localizable.xcstrings")
        }
    }

    /// Texts whose lines are a table of values, one value to a line.
    private static let valueLines: Set<String> = ["GamesControllerTest_Values"]

    /// Tool tips whose first line a setting shows alone under its name.
    private static let firstLineShown: Set<String> = [
        "AppsBelowTitleBar.ToolTip", "AppsTitleBarContract.ToolTip", "AppsDpiScaling.ToolTip",
    ]

    private static func isListItem(_ line: Substring) -> Bool {
        let l = line.drop(while: { $0 == " " })
        if l.hasPrefix("• ") { return true }
        let digits = l.prefix(while: { $0.isASCII && $0.isNumber })
        return !digits.isEmpty && l.dropFirst(digits.count).hasPrefix(". ")
    }

    private static func endsSentence(_ line: Substring) -> Bool {
        var l = line
        while let last = l.last, " \"')\u{FF09}\u{300D}\u{300F}\u{201D}".contains(last) { l = l.dropLast() }
        guard let last = l.last else { return false }
        return ".!?:\u{3002}\u{FF01}\u{FF1F}\u{FF1A}".contains(last)
    }

    /// The line breaks of `text` that only shorten a line: between two lines of one paragraph,
    /// or inside a list item's sentence.
    static func softBreaks(_ key: String, _ text: String) -> [String] {
        if valueLines.contains(key) { return [] }
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false)
        var found: [String] = []
        for i in 0..<max(0, lines.count - 1) {
            let (line, next) = (lines[i], lines[i + 1])
            if line.trimmingCharacters(in: .whitespaces).isEmpty || next.trimmingCharacters(in: .whitespaces).isEmpty
                || isListItem(next) || (i == 0 && firstLineShown.contains(key))
                || (isListItem(line) && endsSentence(line)) {
                continue
            }
            found.append(String(line))
        }
        return found
    }

    func test_fr17_a_soft_break_is_found_and_paragraph_and_list_breaks_are_not() {
        XCTAssertEqual(StringCatalogTests.softBreaks("Any", "Kept.\nIt gets updates.").count, 1)
        XCTAssertEqual(StringCatalogTests.softBreaks("Any", "• Automatic: some;\nfor the rest, App.").count, 1)
        XCTAssertTrue(StringCatalogTests.softBreaks("Any", "Lead.\n\nNext.").isEmpty)
        XCTAssertTrue(StringCatalogTests.softBreaks("Any", "Check:\n1. One.\nMore on one.\n2. Two.").isEmpty)
        XCTAssertTrue(StringCatalogTests.softBreaks("AppsDpiScaling.ToolTip", "Shown alone.\nThe rest.").isEmpty)
    }

    /// A line break in a string stays where it was typed at every window width, so text broken to
    /// fit a column count ends lines early once the window is wider or narrower. Text wraps by its
    /// container instead; a string breaks only between paragraphs and list items.
    func test_fr17_no_text_breaks_a_line_inside_a_paragraph() throws {
        for (key, values) in try catalog() {
            for language in StringCatalogTests.languages {
                for line in StringCatalogTests.softBreaks(key, values[language] ?? "") {
                    XCTFail("\(key) (\(language)) breaks a line inside a paragraph after: \(line)")
                }
            }
        }
    }

    /// What the app looks up, copies, logs or names a control with is plain: only the views that
    /// draw a description add word joiners.
    func test_fr17_the_texts_are_plain_without_word_joiners() throws {
        for (key, values) in try catalog() {
            for (language, value) in values where value.contains("\u{2060}") {
                XCTFail("\(key) (\(language)) has a word joiner")
            }
        }
        // The lookup itself adds none.
        let source = try String(contentsOf: URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Sources/DsaSettingsCore/Text.swift"), encoding: .utf8)
        let lookup = source.components(separatedBy: "public func get(_ key: String) -> String {")[1]
            .components(separatedBy: "\n    }")[0]
        XCTAssertFalse(lookup.contains("KoreanWords"))
    }

    func test_fr17_korean_words_stay_whole_when_a_text_wraps() {
        let kept = KoreanWords.keep("이미지 업데이트")
        XCTAssertEqual(kept, "이\u{2060}미\u{2060}지 업\u{2060}데\u{2060}이\u{2060}트")
        XCTAssertEqual(KoreanWords.strip(kept), "이미지 업데이트")
        XCTAssertEqual(KoreanWords.keep("Android 17"), "Android 17")
    }

    func test_fr17_korean_breaks_its_lines_where_english_does() throws {
        for (key, values) in try catalog() {
            let english = (values["en"] ?? "").filter { $0 == "\n" }.count
            for language in StringCatalogTests.languages where language != "en" {
                let breaks = (values[language] ?? "").filter { $0 == "\n" }.count
                XCTAssertEqual(breaks, english, "\(key) has \(english) line breaks in English but \(breaks) in \(language), so they do not say the same things in the same order")
            }
        }
    }

    func test_fr17_pages_use_the_shared_note_and_leave_row_spacing_to_the_form() throws {
        let folder = package.appendingPathComponent("Sources/DsaSettings")
        // The shared views themselves, and the window around the pages, are not pages.
        let notPages: Set<String> = ["Components", "SettingsWindow", "DsaSettingsApp", "MenuBarIcon", "Shell"]
        // Sheets and the log page are not rows of a grouped form, so they set their own margins.
        let ownMargins: Set<String> = ["SetupGuideSheet", "RecoveryKeySheet", "ImportKeySheet", "AddGameSheet", "LogsPage", "LogRow"]
        let handStyledNote = try NSRegularExpression(pattern: #"\.font\(\.callout\)\s*\.foregroundStyle\(\.secondary\)"#)
        let files = try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "swift" && !notPages.contains($0.deletingPathExtension().lastPathComponent) }
        XCTAssertGreaterThanOrEqual(files.count, 5)
        for file in files {
            let source = try String(contentsOf: file, encoding: .utf8)
            let matches = handStyledNote.numberOfMatches(in: source, range: NSRange(source.startIndex..., in: source))
            XCTAssertEqual(matches, 0, "\(file.lastPathComponent) styles a note itself instead of using Note")
            // Each view in the file, from its struct line to the next one.
            for view in source.components(separatedBy: "\nstruct ").dropFirst() {
                let name = String(view.prefix { $0.isLetter || $0.isNumber })
                if ownMargins.contains(name) {
                    continue
                }
                XCTAssertFalse(view.contains(".padding("),
                               "\(name) in \(file.lastPathComponent) pads its rows itself; the grouped form spaces them")
            }
        }
    }

    func test_fr21_the_log_page_uses_the_app_font() throws {
        let source = try String(contentsOf: package.appendingPathComponent("Sources/DsaSettings/AndroidPages.swift"), encoding: .utf8)
        let page = try XCTUnwrap(source.range(of: "struct LogsPage"))
        XCTAssertFalse(source[page.lowerBound...].contains("monospaced"), "the log page sets a monospaced font instead of the app's own")
    }

    func test_fr32_the_memory_limit_names_no_size_and_says_that_nothing_is_reserved() throws {
        let values = try XCTUnwrap(try catalog()["MemoryLimitCard.Description"])
        XCTAssertTrue(try XCTUnwrap(values["en"]).contains("Nothing is reserved"))
        XCTAssertEqual(try catalog()["MemoryLimit_Auto"]?["en"], "No limit")
        for language in StringCatalogTests.languages {
            let text = try XCTUnwrap(values[language], "MemoryLimitCard.Description has no \(language) text")
            XCTAssertNil(
                text.range(of: #"\d\s*(GB|GiB|ГБ|Go)\b"#, options: [.regularExpression, .caseInsensitive]),
                "\(language) names a size, which reads as a limit: \(text)")
        }
    }

    func test_fr17_the_mac_texts_name_the_mac_and_not_windows() throws {
        // File Explorer and the Start menu as Windows names them in each language.
        let explorer = ["File Explorer", "파일 탐색기", "エクスプローラー", "文件资源管理器", "檔案總管", "Explorador de archivos",
                        "Explorateur de fichiers", "Datei-Explorer", "Explorador de Arquivos", "Проводник", "Esplora file",
                        "Dosya Gezgini"]
        let startMenu = ["Start menu", "시작 메뉴", "スタート メニュー", "スタートメニュー", "开始菜单", "開始功能表", "menú Inicio",
                         "menu Démarrer", "Startmenü", "menu Iniciar", "меню «Пуск»", "menu Start", "menu Bắt đầu",
                         "menu Mulai", "Başlat menüsü"]
        for (key, values) in try catalog() where key != "AboutIndependent.Text" {
            for language in StringCatalogTests.languages {
                let text = values[language] ?? ""
                XCTAssertFalse(text.contains("Windows"), "\(key) (\(language)) names Windows: \(text)")
                for name in explorer where text.range(of: name, options: .caseInsensitive) != nil {
                    XCTFail("\(key) (\(language)) names File Explorer: \(text)")
                }
                for name in startMenu where text.range(of: name, options: .caseInsensitive) != nil {
                    XCTFail("\(key) (\(language)) names the Start menu: \(text)")
                }
            }
        }
    }
}

private enum SessionStateKeys {
    static let all = ["Unknown", "Stopped", "Starting", "Active", "Dozing", "Frozen", "Stopping", "Stalled"].map { "State_\($0)" }
}
