// IMK controller：把按鍵轉給 Rust 核心（hiime_ffi），依回應更新組字與候選窗（含關聯字詞的下拉清單）。
// IMK 一律在主執行緒呼叫這裡；ImeSession 也只在主執行緒使用。

import Carbon
import Cocoa
import InputMethodKit
import os

/// 診斷 log（debug 等級，平常不寫入磁碟）。只記按鍵種類、字數與狀態，不記使用者打的字。
/// 查看：log stream --level debug --predicate 'subsystem == "org.hiime.inputmethod.HiIme"'
let log = Logger(subsystem: "org.hiime.inputmethod.HiIme", category: "input")

/// 輸入模式，對應 Info.plist 的 ComponentInputModeDict。
enum Mode {
    case bopomofo, cin

    static let cinModeID = "org.hiime.inputmethod.HiIme.Cin"
}

/// AI 結果通知：Rust 在 tokio 工作執行緒呼叫，這裡轉回主執行緒交給目前啟用的 controller。
final class Listener: SuggestionListener {
    let mode: Mode

    init(mode: Mode) {
        self.mode = mode
    }

    func suggestionsReady() {
        let mode = self.mode
        DispatchQueue.main.async {
            InputController.active?.showAiResult(from: mode)
        }
    }
}

/// 每個輸入模式一個 session，所有 controller（每個 client 一個）共用：詞庫只載入一次，
/// 上下文快取依 App 分桶、不依 client 分開，選單的清除與暫停也對整個行程生效。只在主執行緒使用。
enum Sessions {
    /// 「暫停 AI」在行程結束前有效。
    static var aiPaused = false
    /// 每個模式最後一次對 session 呼叫 setApp 的 controller。session 共用，核心記錄上下文時用的是
    /// 最後一次 setApp 的 App 與安全輸入狀態；controller 動用 session 前若擁有者不是自己，要先重設。
    static var appOwner: [Mode: ObjectIdentifier] = [:]
    /// 設定檔不存在時核心停用 AI，打字照常。
    static let configPath = hiimeConfigPath
    private static var cache: [Mode: ImeSession] = [:]
    /// 建立失敗的原因（例如沒設定字根表）。失敗也要記住，否則每個按鍵都會重讀設定檔與字根表；
    /// 設定存檔後（reloadAll）清掉，下次再試。
    private(set) static var failures: [Mode: String] = [:]

    static var all: [ImeSession] { Array(cache.values) }

    static func get(_ mode: Mode) -> ImeSession? {
        if let cached = cache[mode] {
            return cached
        }
        if failures[mode] != nil {
            return nil
        }
        do {
            let session = try create(mode)
            session.setAiPaused(paused: aiPaused)
            // 新 session 還沒有 App 狀態：清掉擁有者，讓下一個動用它的 controller 先 setApp。
            appOwner[mode] = nil
            cache[mode] = session
            saveActiveTable()
            return session
        } catch {
            NSLog("HiIme：無法建立 \(mode) 輸入法：\(error)")
            failures[mode] = errorMessage(error)
            return nil
        }
    }

    /// 注音詞庫；字根表也用它取關聯字詞與錯字修正的詞語。
    private static let dictPath = Bundle.main.path(forResource: "mcbopomofo-data", ofType: "txt")

    private static func create(_ mode: Mode) throws -> ImeSession {
        let listener = Listener(mode: mode)
        switch mode {
        case .bopomofo:
            guard let dict = dictPath else {
                throw HiImeError.Load(message: "bundle 裡沒有詞庫")
            }
            return try ImeSession.newBopomofo(dictPath: dict, configPath: configPath, listener: listener)
        case .cin:
            // 沒有詞庫時核心只是沒有詞庫的關聯字詞與詞語修正，打字照常。
            return try ImeSession.newCin(configPath: configPath,
                                         dictPath: dictPath ?? "",
                                         tableId: UserDefaults.standard.string(forKey: activeTableKey),
                                         listener: listener)
        }
    }

    /// 設定存檔後套用到現存 session，並清掉失敗記錄讓之前建立失敗的模式重試。
    /// 回傳要顯示的錯誤（設定檔格式錯誤），沒有則為 nil。
    static func reloadAll() -> String? {
        var message: String?
        for (mode, session) in cache {
            do {
                try session.reloadConfig(configPath: configPath)
            } catch HiImeError.Load {
                // 字根表沒設定或載入失敗：新設定已套用但仍是舊表，丟掉這個 session，
                // 下次按鍵重新建立，失敗就走缺表提示。
                cache[mode] = nil
                appOwner[mode] = nil
            } catch {
                message = errorMessage(error)
            }
        }
        failures.removeAll()
        // 目前的表被刪掉時核心改用第一張，記下來。
        saveActiveTable()
        return message
    }

    /// 目前使用的字根表 id 存在 UserDefaults，不寫進設定檔：切表不必重寫設定檔（會洗掉註解）。
    static let activeTableKey = "cinActiveTable"

    /// 目前使用的字根表 id：字根表 session 還沒建立時取 UserDefaults 記的值。
    static var activeTable: String? {
        cache[.cin]?.activeCinTable() ?? UserDefaults.standard.string(forKey: activeTableKey)
    }

    /// 把字根表 session 實際使用的表（id 不存在時核心改用第一張）記到 UserDefaults。
    private static func saveActiveTable() {
        if let id = cache[.cin]?.activeCinTable() {
            UserDefaults.standard.set(id, forKey: activeTableKey)
        }
    }

    /// 換字根表並記住。字根表 session 還沒建立（或建立失敗）時只記下 id，清掉失敗記錄，
    /// 下次建立時用它；切換失敗時原表不變、不記。
    static func switchTable(_ id: String) throws {
        if let session = cache[.cin] {
            try session.switchCinTable(id: id)
        } else {
            failures[.cin] = nil
        }
        UserDefaults.standard.set(id, forKey: activeTableKey)
    }
}

@objc(HiImeInputController)
final class InputController: IMKInputController {
    /// 目前啟用中的 controller，AI 結果顯示在它的 client。
    static weak var active: InputController?

    // 同一時間只有一個 client 在打字，面板全行程共用。
    /// 候選窗：上面是錯字修正與候選字，下面是關聯字詞的下拉清單，有內容的部分才顯示。
    private static let candidatePanel = FloatingPanel()
    /// 短暫提示：模式無法使用的原因（例如字根表沒設定）、循環切換後的字根表名稱。
    private static let hintPanel = FloatingPanel()
    private static var hintHide: DispatchWorkItem?
    /// 一般 App 組字中的垂直游標。
    private static let caretOverlay = CaretOverlay()
    /// 稍後重查垂直游標位置的工作。
    private static var caretRecheck: DispatchWorkItem?
    /// 候選窗的選字鍵（字根表是 `%selkey`，注音是 1–9），每頁的數量跟著它。
    private var selectKeys = "123456789"
    private var pageSize: Int { max(selectKeys.count, 1) }

    private var mode = Mode.bopomofo
    private var preedit = ""
    private var candidates: [String] = []
    private var page = 0
    /// 按 Space 會選的候選索引；大於 0 表示常選的字取代了第一個。
    private var defaultCandidate = 0
    /// 關聯字詞清單，第 N 個用 ⌥N 或滑鼠帶入。
    private var suggestions: [ImeSuggestion] = []
    /// 組字區中標示的錯字修正（preedit 的 UTF-16 範圍）。
    private var marks: [ImeMark] = []
    /// Tab 選到的修正（攤開每個修正與它的另一個選擇後的索引），-1 表示還沒選。
    private var fixSelected = -1
    /// 自動改過的字（Esc 復原）。
    private var autoMarks: [ImeAutoMark] = []
    /// preedit 中要特別標示的字（正在改選的字），長度 0 表示沒有。
    private var focus = NSRange(location: 0, length: 0)
    /// preedit 中查不到字的字根（打滿了，或沒打滿就按 Space）或注音音節，長度 0 表示沒有。
    private var deadCode = NSRange(location: 0, length: 0)
    /// preedit 中的游標（UTF-16）。
    private var cursor = 0
    /// 目前的 App 在組字文字的游標處放「|」（終端機，見設定的 inline_apps）。
    private var inline = false
    /// 目前交給 App 的組字文字（含游標標示「|」）；空表示沒有。
    private var shownMarked = ""
    /// 上次告訴核心的安全輸入狀態。
    private var secure = false
    /// 切到這個模式後還沒按過鍵：模式無法使用時，第一個按鍵要顯示提示。
    private var hintPending = false

    private var session: ImeSession? { Sessions.get(mode) }

    override func recognizedEvents(_ sender: Any!) -> Int {
        Int(NSEvent.EventTypeMask.keyDown.rawValue)
    }

    // MARK: 按鍵

    override func handle(_ event: NSEvent!, client sender: Any!) -> Bool {
        // HiIme 自己在前景（設定視窗、檔案面板）：直接放行。避免對自己的行程做同步 IMK 呼叫，
        // 也避免把設定視窗裡打的字（例如 API key）記進上下文或送給 AI。
        if NSApp.isActive {
            log.debug("key 放行：HiIme 自己在前景")
            return false
        }
        guard let event, event.type == .keyDown, let client = sender as? IMKTextInput else {
            log.debug("key 放行：不是 keyDown 或 sender 不是 IMKTextInput")
            return false
        }
        // Control+Shift+Space 循環切換字根表。放在 session 檢查之前：記住的表載入失敗時也要能換到
        // 別張；也要在下面的 Control 放行之前判斷。
        if mode == .cin, Int(event.keyCode) == kVK_Space,
           event.modifierFlags.intersection([.command, .control, .option, .shift]) == [.control, .shift] {
            let tables = listCinTables(configPath: Sessions.configPath)
            if tables.count >= 2 {
                cycleTable(tables, client: client)
                return true
            }
        }
        guard let session else {
            log.debug("key 放行：模式 \(String(describing: self.mode), privacy: .public) 沒有 session")
            // 模式無法使用：按鍵照樣交給 App，切換後第一個按鍵提示原因，之後的按鍵收起提示。
            if hintPending {
                hintPending = false
                showUnavailableHint(client)
            } else {
                Self.hintPanel.hide()
            }
            return false
        }
        let flags = event.modifierFlags
        // Command／Control 組合是 App 的快捷鍵，一律不吃。
        if flags.contains(.command) || flags.contains(.control) {
            log.debug("key 放行：Command／Control 組合 keyCode=\(event.keyCode, privacy: .public)")
            return false
        }
        ensureAppOwner(client)
        let shift = flags.contains(.shift)
        // 有些 App 把 ⌥ 當 Alt，交給輸入法前就從事件拿掉（例如 Ghostty 系終端機），
        // 所以也看實際按著的修飾鍵；一般 App 兩者相同。
        let option = flags.contains(.option) || NSEvent.modifierFlags.contains(.option)
        if !option, turnPage(event.keyCode) {
            showPanel(client)
            return true
        }
        guard var key = imeKey(event, option: option) else {
            log.debug("key 放行：無法對應的鍵 keyCode=\(event.keyCode, privacy: .public)")
            return false
        }
        // 引擎把選字鍵對應到候選清單開頭；翻頁後要換成絕對索引。只換數字，避免搶走同時是字根鍵的選字鍵。
        if page > 0, !option, !candidates.isEmpty, case .char(let text) = key,
           text.count == 1, let c = text.first, c.isNumber,
           let n = selectKeys.firstIndex(of: c) {
            key = .select(index: UInt32(page * pageSize + selectKeys.distance(from: selectKeys.startIndex, to: n)))
        }
        return send(key, shift: shift, option: option, session: session, client: client)
    }

    /// 用滑鼠點了清單的第 `index` 列：等同按 ⌥N。
    private func pickSuggestion(_ index: Int) {
        guard let session, let client = client() else { return }
        ensureAppOwner(client)
        _ = send(.char(text: String(index + 1)), shift: false, option: true, session: session, client: client)
    }

    /// 把按鍵交給核心並套用回應，回傳核心是否處理了這個鍵。呼叫前要先 `ensureAppOwner`。
    private func send(_ key: ImeKey, shift: Bool, option: Bool, session: ImeSession, client: IMKTextInput) -> Bool {
        // 組字區是空的（即將開始組字或直接送字）時，讀 App 中游標前的文字當上下文，核心也靠它判斷
        // 游標有沒有移走；組字中不重讀，核心沿用上次的值並接上送出的文字。安全輸入不讀。
        if preedit.isEmpty {
            let text = secure ? nil : textBefore(client)
            log.debug("游標前文：\(text.map { "\(($0 as NSString).length) UTF-16" } ?? "讀不到", privacy: .public)")
            session.setTextBefore(text: text)
        }
        let before = suggestions.count
        let r = session.handleKey(key: key, shift: shift, option: option)
        log.debug("""
            key \(Self.kind(key), privacy: .public) shift=\(shift, privacy: .public) option=\(option, privacy: .public) \
            關聯字詞 \(before, privacy: .public)→\(r.suggestions.count, privacy: .public) \
            consumed=\(r.consumed, privacy: .public) commit=\(r.commit.count, privacy: .public) 字 \
            preedit=\(r.preedit.count, privacy: .public) 字 候選=\(r.candidates.count, privacy: .public)
            """)
        apply(r, client: client)
        return r.consumed
    }

    /// 讀游標前文的上限（UTF-16 單位）。
    private static let textBeforeLimit = 300

    /// App 中游標前（有組字文字時是組字文字前）最多 `textBeforeLimit` 個 UTF-16 單位的文字；
    /// 讀不到（終端機、部分網頁）或是空字串時回傳 nil。
    private func textBefore(_ client: IMKTextInput) -> String? {
        let marked = client.markedRange()
        let end = marked.location != NSNotFound && marked.length > 0
            ? marked.location : client.selectedRange().location
        guard end != NSNotFound, end > 0 else { return nil }
        let start = max(0, end - Self.textBeforeLimit)
        guard let read = client.attributedSubstring(from: NSRange(location: start, length: end - start)) else {
            return nil
        }
        var text = read.string as NSString
        // 開頭切在 surrogate pair 中間時，丟掉落單的後半。
        if text.length > 0, UTF16.isTrailSurrogate(text.character(at: 0)) {
            text = text.substring(from: 1) as NSString
        }
        return text.length > 0 ? text as String : nil
    }

    /// 換到清單中目前那張的下一張（最後一張接回第一張），提示新表名稱。
    private func cycleTable(_ tables: [CinTableInfo], client: IMKTextInput) {
        finishComposition(client)
        let current = tables.firstIndex { $0.id == Sessions.activeTable } ?? -1
        let next = tables[(current + 1) % tables.count]
        do {
            try Sessions.switchTable(next.id)
            // 原本沒有 session 時，新表要到下一個按鍵才載入；載入失敗就照缺表提示顯示原因。
            hintPending = true
            showTableIndicator(client)
        } catch {
            showHint(errorMessage(error), client: client)
        }
    }

    /// 候選超過一頁時，← → 與 PageUp／PageDown 翻頁。回傳是否處理了這個鍵。
    private func turnPage(_ keyCode: UInt16) -> Bool {
        guard candidates.count > pageSize else { return false }
        let delta: Int
        switch Int(keyCode) {
        case kVK_LeftArrow, kVK_PageUp: delta = -1
        case kVK_RightArrow, kVK_PageDown: delta = 1
        default: return false
        }
        let pages = (candidates.count + pageSize - 1) / pageSize
        page = (page + delta + pages) % pages
        return true
    }

    /// log 用的按鍵種類：一般字元只記「字元」，不記內容。
    private static func kind(_ key: ImeKey) -> String {
        if case .char = key { return "字元" }
        if case .select(let i) = key { return "選第 \(i) 個" }
        return String(describing: key)
    }

    private func imeKey(_ event: NSEvent, option: Bool) -> ImeKey? {
        switch Int(event.keyCode) {
        case kVK_Return, kVK_ANSI_KeypadEnter: return .enter
        case kVK_Tab: return .tab
        case kVK_Space: return .space
        case kVK_Delete: return .backspace
        case kVK_Escape: return .esc
        case kVK_LeftArrow: return .left
        case kVK_RightArrow: return .right
        case kVK_UpArrow: return .up
        case kVK_DownArrow: return .down
        default:
            // Option 會改變字元（Option+1 變成「¡」），所以 Option 組合取未套修飾鍵的字元。
            let text = option ? event.charactersIgnoringModifiers : event.characters
            guard let text, let scalar = text.unicodeScalars.first,
                  !CharacterSet.controlCharacters.contains(scalar),
                  // 功能鍵（F1、Home、Forward Delete…）在 Unicode 私用區 U+F700–U+F8FF。
                  !(0xF700...0xF8FF).contains(scalar.value)
            else { return nil }
            return .char(text: text)
        }
    }

    private func apply(_ r: ImeResponse, client: IMKTextInput) {
        if !r.commit.isEmpty {
            // 送出的文字取代組字文字。
            client.insertText(r.commit, replacementRange: Self.notFound)
            shownMarked = ""
            hideCaret()
        }
        inline = r.inline
        suggestions = r.suggestions
        marks = r.marks
        fixSelected = Int(r.fixSelected)
        autoMarks = r.auto
        selectKeys = r.selectKeys
        // 沒被吃的鍵不改組字狀態（例如組字中按 Tab）。
        if r.consumed {
            focus = NSRange(location: Int(r.focusStartUtf16), length: Int(r.focusLenUtf16))
            deadCode = NSRange(location: Int(r.deadStartUtf16), length: Int(r.deadLenUtf16))
            preedit = r.preedit
            cursor = Int(r.cursorUtf16)
            if r.candidates != candidates {
                candidates = r.candidates
                page = 0
            }
            defaultCandidate = Int(r.defaultCandidate)
            render(client)
        }
        showPanel(client)
    }

    private static let notFound = NSRange(location: NSNotFound, length: 0)

    /// 依目前狀態把組字文字交給 App。標示游標（`inline`）時，用 `inlineText` 的文字；
    /// 否則用 `preedit` 加上樣式。兩者都是空的而 App 也沒有組字文字時不呼叫。
    private func render(_ client: IMKTextInput) {
        defer { updateCaret(client) }
        if inline {
            let (text, at) = inlineText()
            if text.isEmpty, shownMarked.isEmpty { return }
            client.setMarkedText(NSAttributedString(string: text, attributes: [
                .underlineStyle: NSUnderlineStyle.single.rawValue,
            ]), selectionRange: NSRange(location: at, length: 0), replacementRange: Self.notFound)
            shownMarked = text
            return
        }
        if preedit.isEmpty, shownMarked.isEmpty { return }
        setMarkedText(preedit, cursor: cursor, marks: marks, client: client)
        shownMarked = preedit
    }

    /// 終端機不畫組字中的游標：游標不在最後（移動、改字中）時，在游標處放「|」。
    /// 不用製表符號「│」：HiGhostty 的組字文字會把它畫成空白。
    /// 回傳文字與游標位置（UTF-16）；送出的文字不受影響。
    private func inlineText() -> (String, Int) {
        let base = preedit as NSString
        if cursor < base.length {
            return (base.substring(to: cursor) + "|" + base.substring(from: cursor), cursor)
        }
        return (preedit, cursor)
    }

    /// 組字一律用細底線：用粗底線（`.thick`）時，Chrome 等 App 會把那段文字當成選取，整段變成藍底，
    /// 即使 `selectionRange` 的長度是 0。正在改選的字（`focus`）加上選取色背景，底線用強調色；錯字修正標示的範圍底線用紅色；
    /// 查不到字的字根（打滿了，或沒打滿就按 Space）或注音音節用紅字（App 不一定採用字色，候選窗另有一行提示）。
    private func setMarkedText(_ text: String, cursor: Int, marks: [ImeMark] = [], client: IMKTextInput) {
        let marked = NSMutableAttributedString(string: text, attributes: [
            .underlineStyle: NSUnderlineStyle.single.rawValue,
        ])
        let length = (text as NSString).length
        if focus.length > 0, focus.location + focus.length <= length {
            marked.addAttributes([
                .backgroundColor: NSColor.selectedTextBackgroundColor,
                .underlineColor: NSColor.controlAccentColor,
            ], range: focus)
        }
        if deadCode.length > 0, deadCode.location + deadCode.length <= length {
            marked.addAttribute(.foregroundColor, value: NSColor.systemRed, range: deadCode)
        }
        let ranges = marks.flatMap { m -> [(UInt32, UInt32)] in
            m.altTo.isEmpty ? [(m.startUtf16, m.lenUtf16)]
                : [(m.startUtf16, m.lenUtf16), (m.altStartUtf16, m.altLenUtf16)]
        }
        for (start, len) in ranges where Int(start) + Int(len) <= length {
            marked.addAttributes([
                .underlineStyle: NSUnderlineStyle.single.rawValue,
                .underlineColor: NSColor.systemRed,
            ], range: NSRange(location: Int(start), length: Int(len)))
        }
        // 自動改過的字：虛線底線。
        for a in autoMarks where Int(a.startUtf16) + Int(a.lenUtf16) <= length {
            marked.addAttributes([
                .underlineStyle: NSUnderlineStyle.single.rawValue | NSUnderlineStyle.patternDot.rawValue,
                .underlineColor: NSColor.controlAccentColor,
            ], range: NSRange(location: Int(a.startUtf16), length: Int(a.lenUtf16)))
        }
        client.setMarkedText(marked, selectionRange: NSRange(location: cursor, length: 0),
                             replacementRange: Self.notFound)
    }

    /// 自動改過的字：「已改：再→在、的→得　Esc 復原」。
    private func autoLine() -> NSAttributedString {
        let text = preedit as NSString
        let changes = autoMarks.map { a -> String in
            let range = NSRange(location: Int(a.startUtf16), length: Int(a.lenUtf16))
            let now = range.location + range.length <= text.length ? text.substring(with: range) : ""
            return "\(a.from)→\(now)"
        }
        let out = NSMutableAttributedString(string: "已改：" + changes.joined(separator: "、"), attributes: [
            .font: NSFont.systemFont(ofSize: 15), .foregroundColor: NSColor.controlAccentColor,
        ])
        out.append(NSAttributedString(string: "　Esc 復原", attributes: [
            .font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.secondaryLabelColor,
        ]))
        return out
    }

    /// 候選窗最上面的一行：所有修正排成一列（每組是修正與它的另一個選擇，以「／」分開，組之間以「｜」分開），
    /// Tab 選到的那個用強調色，使用者常修正的錯字後面以灰色小字標「常錯」，
    /// 例如「修正：到→道／知→直｜再→在 常錯　Tab 選擇　Esc 取消」。
    private func fixLine() -> NSAttributedString {
        let text = preedit as NSString
        func pair(_ start: UInt32, _ len: UInt32, _ to: String) -> String {
            let range = NSRange(location: Int(start), length: Int(len))
            let from = range.location + range.length <= text.length ? text.substring(with: range) : ""
            return "\(from)→\(to)"
        }
        let font = NSFont.systemFont(ofSize: 15)
        let out = NSMutableAttributedString(string: "修正：", attributes: [
            .font: font, .foregroundColor: NSColor.systemRed,
        ])
        var index = 0
        for (g, m) in marks.enumerated() {
            if g > 0 {
                out.append(NSAttributedString(string: "｜", attributes: [
                    .font: font, .foregroundColor: NSColor.tertiaryLabelColor,
                ]))
            }
            var options = [(pair(m.startUtf16, m.lenUtf16, m.to), m.habit)]
            if !m.altTo.isEmpty {
                options.append((pair(m.altStartUtf16, m.altLenUtf16, m.altTo), m.altHabit))
            }
            for (k, (option, habit)) in options.enumerated() {
                if k > 0 {
                    out.append(NSAttributedString(string: "／", attributes: [
                        .font: font, .foregroundColor: NSColor.tertiaryLabelColor,
                    ]))
                }
                let selected = index == fixSelected
                out.append(NSAttributedString(string: option, attributes: selected ? [
                    .font: NSFont.boldSystemFont(ofSize: 15),
                    .foregroundColor: NSColor.selectedMenuItemTextColor,
                    .backgroundColor: NSColor.controlAccentColor,
                ] : [
                    .font: font, .foregroundColor: NSColor.systemRed,
                ]))
                if habit {
                    out.append(NSAttributedString(string: " 常錯", attributes: [
                        .font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.secondaryLabelColor,
                    ]))
                }
                index += 1
            }
        }
        let hint = fixSelected >= 0 ? "　Tab 下一個　Enter 套用　Esc 取消" : "　Tab 選擇　Esc 取消"
        out.append(NSAttributedString(string: hint, attributes: [
            .font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.secondaryLabelColor,
        ]))
        return out
    }

    /// 查不到字的字根（打滿了，或沒打滿就按 Space）或注音音節：「ＩＸＪＪ　沒有這個字」「ㄅㄨㄥ　沒有這個字」。
    private func deadCodeLine() -> NSAttributedString {
        let text = preedit as NSString
        let keys = deadCode.location + deadCode.length <= text.length ? text.substring(with: deadCode) : ""
        return NSAttributedString(string: "\(keys)　沒有這個字", attributes: [
            .font: NSFont.systemFont(ofSize: 15), .foregroundColor: NSColor.systemRed,
        ])
    }

    // MARK: 面板

    /// 組字文字第 `index` 個字（UTF-16）的行高矩形（螢幕座標）。
    private func caretRect(_ client: IMKTextInput, at index: Int = 0) -> NSRect {
        var rect = NSRect.zero
        client.attributes(forCharacterIndex: index, lineHeightRectangle: &rect)
        return rect
    }

    /// 一般 App 的游標不在組字文字最後時，在游標處畫垂直游標；其他情況收起。
    private func updateCaret(_ client: IMKTextInput) {
        Self.caretRecheck?.cancel()
        guard !inline, cursor < (preedit as NSString).length else {
            hideCaret()
            return
        }
        placeCaret(client)
        // 有些 App 晚一點才排好版，剛交出組字文字時查到的是舊位置，稍後再查一次。
        let recheck = DispatchWorkItem { [weak self] in self?.placeCaret(client) }
        Self.caretRecheck = recheck
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.05, execute: recheck)
    }

    /// App 不回報位置，或每個字都回報同一個位置時不畫，避免畫在錯的地方。
    private func placeCaret(_ client: IMKTextInput) {
        let rect = caretRect(client, at: cursor)
        guard rect.height > 0, cursor == 0 || rect.origin != caretRect(client).origin else {
            log.debug("垂直游標不畫：App 沒有回報逐字位置")
            Self.caretOverlay.hide()
            return
        }
        Self.caretOverlay.show(at: rect)
    }

    private func hideCaret() {
        Self.caretRecheck?.cancel()
        Self.caretOverlay.hide()
    }

    /// 候選窗由上而下：自動改過的字（有時）、錯字修正（有標示時）、候選字（一頁，←→ 翻頁）
    /// 或查不到字的提示、關聯字詞的下拉清單（⌥N 或滑鼠帶入）。沒有內容的部分不顯示，都沒有就收起。
    private func showPanel(_ client: IMKTextInput) {
        var lines: [NSAttributedString] = []
        if !autoMarks.isEmpty {
            lines.append(autoLine())
        }
        if !marks.isEmpty {
            lines.append(fixLine())
        }
        if !candidates.isEmpty {
            lines.append(candidateLine())
        } else if deadCode.length > 0 {
            lines.append(deadCodeLine())
        }
        guard !lines.isEmpty || !suggestions.isEmpty else {
            Self.candidatePanel.hide()
            return
        }
        let text = NSMutableAttributedString()
        for (i, line) in lines.enumerated() {
            if i > 0 {
                text.append(NSAttributedString(string: "\n"))
            }
            text.append(line)
        }
        // 面板全行程共用，每次都改由目前顯示它的 controller 處理點選。
        Self.candidatePanel.show(text, suggestions: suggestions, caret: caretRect(client)) { [weak self] index in
            self?.pickSuggestion(index)
        }
    }

    /// 常選的字取代第一個候選當預設時加底色；它不在這一頁時（不自動翻頁，選字鍵的對應才不會變）在行尾
    /// 寫出 Space 會選的字。
    private func candidateLine() -> NSAttributedString {
        let start = page * pageSize
        let end = min(start + pageSize, candidates.count)
        let text = NSMutableAttributedString()
        let font = NSFont.systemFont(ofSize: 16)
        for (i, c) in candidates[start..<end].enumerated() {
            let label = i < selectKeys.count
                ? String(selectKeys[selectKeys.index(selectKeys.startIndex, offsetBy: i)]) : " "
            text.append(NSAttributedString(string: label, attributes: [
                .font: font, .foregroundColor: NSColor.secondaryLabelColor,
            ]))
            text.append(NSAttributedString(string: " ", attributes: [.font: font]))
            var attributes: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: NSColor.labelColor]
            if defaultCandidate > 0, start + i == defaultCandidate {
                attributes[.backgroundColor] = NSColor.controlAccentColor.withAlphaComponent(0.3)
            }
            text.append(NSAttributedString(string: c, attributes: attributes))
            text.append(NSAttributedString(string: "   ", attributes: [.font: font]))
        }
        let pages = (candidates.count + pageSize - 1) / pageSize
        if pages > 1 {
            text.append(NSAttributedString(string: "\(page + 1)/\(pages) ◀▶", attributes: [
                .font: NSFont.systemFont(ofSize: 12), .foregroundColor: NSColor.secondaryLabelColor,
            ]))
        }
        if defaultCandidate > 0, candidates.indices.contains(defaultCandidate), !(start..<end).contains(defaultCandidate) {
            text.append(NSAttributedString(string: "   Space ", attributes: [
                .font: NSFont.systemFont(ofSize: 12), .foregroundColor: NSColor.secondaryLabelColor,
            ]))
            text.append(NSAttributedString(string: candidates[defaultCandidate], attributes: [
                .font: font, .foregroundColor: NSColor.labelColor,
            ]))
        }
        return text
    }

    /// 核心的清單被外部收掉（清除快取、暫停 AI…）後重畫候選窗。
    private func refreshPanel() {
        if let client = client() {
            showPanel(client)
        } else {
            Self.candidatePanel.hide()
        }
    }

    private func hidePanels() {
        Self.candidatePanel.hide()
        Self.hintPanel.hide()
        hideCaret()
    }

    private func showUnavailableHint(_ client: IMKTextInput) {
        let reason = Sessions.failures[mode] ?? ""
        let message = mode == .cin
            ? "HiIme 字根表無法使用：\(reason)\n請從輸入法選單選擇「匯入字根表…」或「偏好設定…」。"
            : "HiIme 注音無法使用：\(reason)"
        showHint(message, client: client)
    }

    /// 在游標旁短暫顯示一段提示（4 秒後收起）。
    private func showHint(_ message: String, client: IMKTextInput, size: CGFloat = 13, seconds: Double = 4) {
        Self.hintPanel.show(NSAttributedString(string: message, attributes: [
            .font: NSFont.systemFont(ofSize: size), .foregroundColor: NSColor.labelColor,
        ]), caret: caretRect(client))
        Self.hintHide?.cancel()
        let hide = DispatchWorkItem { Self.hintPanel.hide() }
        Self.hintHide = hide
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: hide)
    }

    /// 在游標旁短暫顯示目前字根表名稱的第一個字（選單列圖示固定是「碼」，無法跟著換）。
    private func showTableIndicator(_ client: IMKTextInput?) {
        guard let client else { return }
        let tables = listCinTables(configPath: Sessions.configPath)
        guard let table = tables.first(where: { $0.id == Sessions.activeTable }) ?? tables.first,
              let first = table.name.first else { return }
        showHint(String(first), client: client, size: 24, seconds: 1)
    }

    /// AI 結果（主執行緒）：更新關聯字詞清單與組字區的修正標示，不動組字內容。
    func showAiResult(from resultMode: Mode) {
        guard !NSApp.isActive, resultMode == mode, let session else {
            log.debug("AI 結果略過：HiIme 在前景、模式不同或沒有 session")
            return
        }
        guard let r = session.onSuggestions() else {
            log.debug("AI 結果沒有可顯示的內容：\(session.aiStatus(), privacy: .public)")
            return
        }
        guard let client = client() else {
            log.debug("AI 結果略過：取不到 client")
            return
        }
        log.debug("AI 結果顯示 \(r.suggestions.count, privacy: .public) 個關聯字詞、\(r.marks.count, privacy: .public) 個修正，候選窗 \(self.candidates.count, privacy: .public)")
        let marksChanged = r.marks != marks
        suggestions = r.suggestions
        marks = r.marks
        fixSelected = Int(r.fixSelected)
        autoMarks = r.auto
        inline = r.inline
        // 修正標示變了才重畫組字文字。
        if r.preedit == preedit, marksChanged, !preedit.isEmpty {
            cursor = Int(r.cursorUtf16)
            render(client)
        }
        showPanel(client)
    }

    // MARK: 啟用、切換與組字收尾

    override func activateServer(_ sender: Any!) {
        super.activateServer(sender)
        InputController.active = self
        log.debug("activateServer HiIme 前景=\(NSApp.isActive, privacy: .public)")
        // HiIme 自己的視窗（設定、檔案面板）取得焦點：不對自己的行程做 client 呼叫，也不設提示。
        // 判斷錯了也會恢復：真正的按鍵會經 ensureAppOwner 重設 App。
        if NSApp.isActive { return }
        hintPending = true
        applyApp(sender)
    }

    override func deactivateServer(_ sender: Any!) {
        log.debug("deactivateServer")
        finishComposition(sender)
        hidePanels()
        if InputController.active === self {
            InputController.active = nil
        }
        super.deactivateServer(sender)
    }

    override func commitComposition(_ sender: Any!) {
        finishComposition(sender)
    }

    /// 切換輸入模式（注音／字根表）。
    override func setValue(_ value: Any!, forTag tag: Int, client sender: Any!) {
        guard tag == kTextServiceInputModePropertyTag, let id = value as? String else { return }
        let newMode: Mode = id == Mode.cinModeID ? .cin : .bopomofo
        guard newMode != mode else { return }
        finishComposition(sender)
        mode = newMode
        hintPending = true
        applyApp(sender)
        if mode == .cin, !NSApp.isActive {
            showTableIndicator(sender as? IMKTextInput ?? client())
        }
    }

    /// 告訴核心目前的 App 與是否為安全輸入（密碼欄位等），決定要不要用 AI、記不記錄上下文。
    private func applyApp(_ sender: Any!) {
        // sender 不是 client 時（例如部分收尾呼叫）改用 controller 自己的 client，避免把 App 設成空字串。
        let client: IMKTextInput? = (sender as? IMKTextInput) ?? self.client()
        let app = client?.bundleIdentifier() ?? ""
        secure = IsSecureEventInputEnabled()
        log.debug("setApp（會收起清單）app=\(app, privacy: .public) secure=\(self.secure, privacy: .public)")
        Sessions.appOwner[mode] = ObjectIdentifier(self)
        session?.setApp(app: app, secure: secure)
    }

    /// 動用共用 session 前確認它的 App 狀態是自己的：IMK 可能先啟用新 client 再停用舊的，
    /// 或對非作用中的 client 呼叫 commitComposition，這時不重設會把這個 client 的文字記到別的 App
    /// （甚至是黑名單或安全輸入的文字被記進一般 App 並送 AI）。焦點不變也可能進入安全輸入
    /// （例如 Terminal 跳出 sudo 密碼提示），所以安全輸入狀態變了也要重設。
    private func ensureAppOwner(_ sender: Any!) {
        if Sessions.appOwner[mode] != ObjectIdentifier(self) || IsSecureEventInputEnabled() != secure {
            applyApp(sender)
        }
    }

    /// 焦點離開或 App 要求收尾時：送出已組好的句子（注音組好的句子、字根表整段組字的組字區；
    /// 未完成的注音符號與字根丟棄，沒開整段組字的字根表沒有可送的）。注音選字中清除不送出；
    /// 字根表打字根時候選窗就會開著，不看候選窗，否則組字區的字會被丟掉。
    private func finishComposition(_ sender: Any!) {
        guard let session else { return }
        let client = sender as? IMKTextInput
        if !preedit.isEmpty, mode == .cin || candidates.isEmpty {
            // 只有送出會記錄上下文、需要正確的 App；reset 不需要。只在這裡確認擁有者，
            // 設定視窗自己的欄位失去焦點時就不會對自己的行程做 client 呼叫。
            ensureAppOwner(sender)
            let text = session.flushComposition()
            if !text.isEmpty {
                client?.insertText(text, replacementRange: Self.notFound)
            }
        }
        session.reset()
        if !shownMarked.isEmpty, let client {
            setMarkedText("", cursor: 0, client: client)
        }
        shownMarked = ""
        preedit = ""
        candidates = []
        page = 0
        defaultCandidate = 0
        suggestions = []
        marks = []
        fixSelected = -1
        autoMarks = []
        focus = NSRange(location: 0, length: 0)
        deadCode = NSRange(location: 0, length: 0)
        hidePanels()
    }

    // MARK: 選單

    override func menu() -> NSMenu! {
        let menu = NSMenu()
        // 唯讀的 AI 狀態：使用中的 profile 與最近一次結果，或沒有使用 AI 的原因。
        let status = session?.aiStatus()
            ?? "AI 未使用：\(Sessions.failures[mode] ?? "這個模式目前無法使用")"
        menu.addItem(withTitle: status, action: nil, keyEquivalent: "").isEnabled = false
        menu.addItem(.separator())
        menu.addItem(withTitle: "清除上下文快取", action: #selector(clearContext(_:)), keyEquivalent: "")
        menu.addItem(withTitle: "清除學習紀錄…", action: #selector(clearLearning(_:)), keyEquivalent: "")
        let pause = menu.addItem(withTitle: "暫停 AI（本次工作階段）",
                                 action: #selector(toggleAiPause(_:)), keyEquivalent: "")
        pause.state = Sessions.aiPaused ? .on : .off
        menu.addItem(.separator())
        // 字根表清單（注音模式也列出，方便管理）；目前使用的那張打勾。記住的 id 不在清單時，
        // 建立 session 會用第一張，所以勾第一張。
        let tables = listCinTables(configPath: Sessions.configPath)
        let active = tables.contains { $0.id == Sessions.activeTable } ? Sessions.activeTable : tables.first?.id
        for (i, table) in tables.enumerated() {
            let item = menu.addItem(withTitle: table.name, action: #selector(selectTable(_:)), keyEquivalent: "")
            item.representedObject = table.id
            item.tag = i
            item.state = table.id == active ? .on : .off
        }
        menu.addItem(withTitle: "匯入字根表…", action: #selector(importTable(_:)), keyEquivalent: "")
        menu.addItem(withTitle: "偏好設定…", action: #selector(openSettings(_:)), keyEquivalent: "")
        return menu
    }

    /// IMK 呼叫選單動作時 sender 是字典，選單項目放在 kIMKCommandMenuItemName。選單由系統在別的行程
    /// 顯示，不確定 representedObject 會不會帶回來，帶不回來時改用 tag（清單索引）重讀清單。
    @objc func selectTable(_ sender: Any?) {
        guard let item = (sender as? [String: Any])?[kIMKCommandMenuItemName] as? NSMenuItem
                ?? sender as? NSMenuItem else { return }
        let tables = listCinTables(configPath: Sessions.configPath)
        guard let id = item.representedObject as? String
                ?? (tables.indices.contains(item.tag) ? tables[item.tag].id : nil) else { return }
        // 字根表模式下先收掉組字，避免舊表的字根留在 App 裡。
        if mode == .cin {
            finishComposition(client())
        }
        do {
            try Sessions.switchTable(id)
        } catch {
            showAlert(errorMessage(error))
            return
        }
        if mode == .cin {
            showTableIndicator(client())
        }
    }

    @objc func openSettings(_ sender: Any?) {
        SettingsApp.open()
    }

    /// 選好表就匯入、加進設定檔並切到這張表，不必打開偏好設定。
    /// 設定 App 開著時改成帶到設定 App、在那裡匯入：這裡存檔會清掉設定 App 草稿裡還沒存的匯入複本，
    /// 之後設定 App 存檔又會蓋掉這裡加的那筆。
    @objc func importTable(_ sender: Any?) {
        if SettingsApp.isRunning {
            SettingsApp.open()
            return
        }
        chooseCinTable { path in
            let table: CinTableInfo
            do {
                table = try importCinTable(configPath: Sessions.configPath, srcPath: path)
                // 設定檔格式錯誤時 loadSettings 會 throw，不會拿預設值覆寫原檔。
                var settings = try loadSettings(path: Sessions.configPath)
                settings.cinTables.append(table)
                try saveSettings(path: Sessions.configPath, settings: settings)
            } catch {
                showAlert(errorMessage(error))
                return
            }
            // 先 reload：切表查的是 session 記憶體中的設定，要先讀進新加的這張。
            var errors: [String] = []
            if let error = Sessions.reloadAll() {
                errors.append(error)
            }
            do {
                try Sessions.switchTable(table.id)
            } catch {
                errors.append(errorMessage(error))
            }
            if !errors.isEmpty {
                showAlert(errors.joined(separator: "\n"))
            }
        }
    }

    @objc func clearContext(_ sender: Any?) {
        Sessions.all.forEach { $0.clearContext() }
        suggestions = []
        refreshPanel()
    }

    @objc func clearLearning(_ sender: Any?) {
        confirmClearLearning()
    }

    /// 核心已收起清單（例如清除學習紀錄後）：外殼跟著收掉。
    func hideSuggestions() {
        suggestions = []
        refreshPanel()
    }

    @objc func toggleAiPause(_ sender: Any?) {
        Sessions.aiPaused.toggle()
        Sessions.all.forEach { $0.setAiPaused(paused: Sessions.aiPaused) }
        suggestions = []
        refreshPanel()
    }
}
