// HiIme 設定 App 的畫面與資料（SwiftUI）。
// 設定 App 是獨立行程：輸入法沒辦法在自己的視窗裡打字，獨立出來才能用 HiIme 輸入中文。
// 讀寫設定檔直接做；要動到輸入法狀態的（套用設定、學習紀錄、API key、測試 profile）透過私有通道交給輸入法。
// 只在主執行緒使用。

import Cocoa
import SwiftUI
import UniformTypeIdentifiers

// MARK: 資料

struct ProfileDraft: Identifiable {
    let id = UUID()
    var profile: ProfileSettings
    /// 使用者新輸入的 API key；按「儲存」才寫入 Keychain，取消就不留下任何東西。
    var newKey = ""
}

final class SettingsModel: ObservableObject {
    /// 設定檔格式錯誤時的訊息；有值時不顯示表單，也不能儲存，避免覆寫原檔。
    let loadError: String?
    @Published var settings: Settings
    @Published var drafts: [ProfileDraft]
    @Published var selection: UUID?
    /// 正在編輯的學到的修正與新內容（「錯的→對的」），按「儲存」才改。
    @Published var learnedEdits: [LearnedFix: String] = [:]
    @Published var cinStatus = ""
    @Published var saveError = ""
    let close: () -> Void

    init(close: @escaping () -> Void) {
        self.close = close
        let settings: Settings
        do {
            settings = try loadSettings(path: hiimeConfigPath)
            loadError = nil
        } catch {
            // 只是佔位：有 loadError 時不顯示表單、不能儲存。
            settings = Settings(cinTables: [],
                                privacy: PrivacySettings(contextTtlSecs: 0, contextMaxChars: 0, appBlocklist: [],
                                                         allowCloud: false, cloudDisabledApps: [],
                                                         learning: false, learningToCloud: false,
                                                         learningMaxEntries: 0, learningRetentionDays: 0),
                                profiles: [], ime: [], apps: [],
                                correction: CorrectionSettings(enabled: false, useAi: true,
                                                               autoLearned: false, autoRules: []),
                                inlineApps: [], suggestAfterBackspace: true,
                                words: WordSettings(includeBuiltin: true, file: ""))
            loadError = "設定檔無法讀取，請先修正 \(hiimeConfigPath)：\n\(errorMessage(error))"
        }
        let drafts = settings.profiles.map { ProfileDraft(profile: $0) }
        // 編輯期間綁定記的是 profile 的 id 而不是名稱，改名時不必搬綁定（逐字輸入的中途名稱
        // 可能撞到別的 profile）；存檔時才換回名稱。找不到的名稱保持原樣，交給存檔驗證報錯。
        var editing = settings
        for j in editing.ime.indices {
            editing.ime[j].profile = Self.id(of: editing.ime[j].profile, in: drafts)
        }
        for j in editing.apps.indices {
            editing.apps[j].profile = Self.id(of: editing.apps[j].profile, in: drafts)
        }
        self.drafts = drafts
        self.settings = editing
        selection = drafts.first?.id
    }

    private static func id(of name: String, in drafts: [ProfileDraft]) -> String {
        drafts.first { $0.profile.name == name }?.id.uuidString ?? name
    }

    /// 驗證並複製到 tables/，加進清單；按「儲存」才寫進設定檔（取消時複本在下次存檔時清掉）。
    func importCinTableDraft() {
        chooseCinTable { [weak self] path in
            guard let self else { return }
            do {
                let table = try importCinTable(configPath: hiimeConfigPath, srcPath: path)
                settings.cinTables.append(table)
                cinStatus = "已匯入「\(table.name)」，共 \(try checkCinTable(path: path)) 筆字根"
            } catch {
                cinStatus = errorMessage(error)
            }
        }
    }

    /// 移除字根表時一併移除它的個別 AI 綁定，否則存檔驗證會失敗。
    func removeCinTable(_ id: String) {
        settings.cinTables.removeAll { $0.id == id }
        settings.ime.removeAll { $0.key == "cin:\(id)" }
        cinStatus = ""
    }

    func addProfile() {
        var profile = defaultProfileSettings(provider: .ollama)
        var n = drafts.count + 1
        while drafts.contains(where: { $0.profile.name == "profile\(n)" }) { n += 1 }
        profile.name = "profile\(n)"
        let draft = ProfileDraft(profile: profile)
        drafts.append(draft)
        selection = draft.id
    }

    /// 刪除 profile 時一併移除指向它的綁定，否則存檔驗證會失敗。Keychain 項目不刪。
    func removeProfile(_ id: UUID) {
        guard let i = drafts.firstIndex(where: { $0.id == id }) else { return }
        drafts.remove(at: i)
        settings.ime.removeAll { $0.profile == id.uuidString }
        settings.apps.removeAll { $0.profile == id.uuidString }
        selection = drafts.first?.id
    }

    /// 輸入法綁定（`bopomofo`、`cin`、`cin:<字根表 id>`），值為 profile 的 id；空字串表示沒有綁定
    /// （`bopomofo`、`cin` 不使用 AI，`cin:<id>` 改用 `cin` 的綁定）。
    func imeBinding(_ key: String) -> Binding<String> {
        Binding(get: { self.settings.ime.first { $0.key == key }?.profile ?? "" },
                set: { value in
                    self.settings.ime.removeAll { $0.key == key }
                    if !value.isEmpty {
                        self.settings.ime.append(AppBinding(key: key, profile: value))
                    }
                })
    }

    /// 先存設定檔，成功後才寫 Keychain，最後 reload（核心重新載入時才讀得到新 key）。
    /// 改名時已設定的 apiKeyKeychain 不動（舊服務名稱照樣可讀，不搬 Keychain 項目）；
    /// 重新輸入 key 才會寫到「HiIme <新名稱>」。
    func save() {
        // 數字欄位要結束編輯才會寫回；直接按「儲存」時先結束編輯，免得最後一個改動沒存到。
        NSApp.keyWindow?.makeFirstResponder(nil)
        saveError = ""
        // 核心會 trim 名稱與服務名稱；這裡先 trim，Keychain 服務名稱才會和設定檔一致。
        for i in drafts.indices {
            drafts[i].profile.name = drafts[i].profile.name.trimmingCharacters(in: .whitespacesAndNewlines)
        }
        var keys: [(index: Int, service: String)] = []
        for i in drafts.indices where drafts[i].profile.provider == .claude && !drafts[i].newKey.isEmpty {
            keys.append((i, "HiIme \(drafts[i].profile.name)"))
        }
        var out = settings
        out.profiles = drafts.map(\.profile)
        for key in keys {
            out.profiles[key.index].apiKeyKeychain = key.service
        }
        let names = Dictionary(uniqueKeysWithValues: drafts.map { ($0.id.uuidString, $0.profile.name) })
        for j in out.ime.indices {
            out.ime[j].profile = names[out.ime[j].profile] ?? out.ime[j].profile
        }
        for j in out.apps.indices {
            out.apps[j].profile = names[out.apps[j].profile] ?? out.apps[j].profile
        }
        // 多行清單編輯時會留下空行與前後空白；bundle id 空白的 App 覆寫列也不存。
        out.privacy.appBlocklist = trimmedLines(out.privacy.appBlocklist)
        out.privacy.cloudDisabledApps = trimmedLines(out.privacy.cloudDisabledApps)
        out.inlineApps = trimmedLines(out.inlineApps)
        out.correction.autoRules = trimmedLines(out.correction.autoRules)
        out.apps.removeAll { $0.key.trimmingCharacters(in: .whitespaces).isEmpty }
        do {
            try saveSettings(path: hiimeConfigPath, settings: out)
        } catch {
            saveError = errorMessage(error)
            return
        }
        var errors: [String] = []
        for key in keys {
            do {
                // Keychain 由輸入法寫入：核心在輸入法行程讀 key，由它寫才不會多跳一次授權。
                try remoteSaveApiKey(configPath: hiimeConfigPath, service: key.service, key: drafts[key.index].newKey)
                drafts[key.index].profile.apiKeyKeychain = key.service
                drafts[key.index].newKey = ""
            } catch {
                errors.append("設定已儲存，但 API key 沒有存進 Keychain，請再按一次儲存：\(errorMessage(error))")
            }
        }
        do {
            if let error = try remoteReload(configPath: hiimeConfigPath) {
                errors.append("已儲存，但套用時發生錯誤：\(error)")
            }
        } catch {
            errors.append("已儲存，但沒辦法通知輸入法套用：\(errorMessage(error))")
        }
        for (fix, line) in learnedEdits {
            let (from, to) = splitRule(line)
            do {
                try remoteEditLearnedFix(configPath: hiimeConfigPath, from: fix.from, to: fix.to,
                                         newFrom: from, newTo: to)
                learnedEdits[fix] = nil
            } catch {
                errors.append("設定已儲存，但學到的詞沒有改成：\(errorMessage(error))")
            }
        }
        if errors.isEmpty {
            close()
        } else {
            saveError = errors.joined(separator: "\n")
        }
    }
}

private func trimmedLines(_ lines: [String]) -> [String] {
    lines.map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
}

// MARK: 畫面

/// 左側欄的頁面。
enum SettingsPage: String, CaseIterable, Identifiable {
    case general, correction, words, ai, bindings, privacy, learning, display

    var id: String { rawValue }

    var title: String {
        switch self {
        case .general: return "字根表"
        case .correction: return "錯字修正"
        case .words: return "詞語"
        case .ai: return "AI Profile"
        case .bindings: return "AI 綁定"
        case .privacy: return "隱私"
        case .learning: return "學習"
        case .display: return "顯示"
        }
    }

    var symbol: String {
        switch self {
        case .general: return "character.book.closed"
        case .correction: return "text.badge.checkmark"
        case .words: return "text.book.closed"
        case .ai: return "sparkles"
        case .bindings: return "link"
        case .privacy: return "hand.raised"
        case .learning: return "brain"
        case .display: return "character.cursor.ibeam"
        }
    }
}

struct SettingsView: View {
    @ObservedObject var model: SettingsModel
    @State private var page: SettingsPage? = .general

    var body: some View {
        VStack(spacing: 0) {
            if let loadError = model.loadError {
                Text(loadError)
                    .foregroundColor(.red)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .padding()
            } else {
                NavigationSplitView {
                    List(SettingsPage.allCases, selection: $page) { page in
                        Label(page.title, systemImage: page.symbol).tag(page)
                    }
                    .navigationSplitViewColumnWidth(min: 160, ideal: 180, max: 220)
                } detail: {
                    detail(page ?? .general)
                        .navigationTitle((page ?? .general).title)
                }
            }
            Divider()
            HStack {
                Text(model.saveError).foregroundColor(.red).lineLimit(3)
                Spacer()
                Button("取消") { model.close() }
                    .keyboardShortcut(.cancelAction)
                Button("儲存") { model.save() }
                    .keyboardShortcut(.defaultAction)
                    .disabled(model.loadError != nil)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 12)
        }
        .frame(minWidth: 820, minHeight: 600)
    }

    @ViewBuilder
    private func detail(_ page: SettingsPage) -> some View {
        switch page {
        case .general: GeneralPage(model: model)
        case .correction: CorrectionPage(model: model)
        case .words: WordsPage(model: model)
        case .ai: AiPage(model: model)
        case .bindings: BindingsPage(model: model)
        case .privacy: PrivacyPage(model: model)
        case .learning: LearningPage(model: model)
        case .display: DisplayPage(model: model)
        }
    }
}

// MARK: 共用元件

/// 說明文字：小一號、次要顏色、可以換行。
private struct Note: View {
    let text: String
    init(_ text: String) { self.text = text }

    var body: some View {
        Text(text)
            .font(.callout)
            .foregroundColor(.secondary)
            .fixedSize(horizontal: false, vertical: true)
    }
}

/// 依索引存取清單元素：刪除一列後舊的列可能再算一次，直接用 `$list[i]` 會越界。
private func element<T>(_ list: Binding<[T]>, _ i: Int, default value: T) -> Binding<T> {
    Binding(get: { i < list.wrappedValue.count ? list.wrappedValue[i] : value },
            set: { if i < list.wrappedValue.count { list.wrappedValue[i] = $0 } })
}

/// 刪除按鈕（清單每一列右邊）。
private struct RemoveButton: View {
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: "minus.circle.fill").foregroundColor(.secondary)
        }
        .buttonStyle(.borderless)
        .help("移除")
    }
}

/// App 的顯示名稱；找不到（沒安裝）時為 nil。
private func appName(_ bundleId: String) -> String? {
    let id = bundleId.trimmingCharacters(in: .whitespaces)
    guard !id.isEmpty, let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: id) else { return nil }
    return FileManager.default.displayName(atPath: url.path).replacingOccurrences(of: ".app", with: "")
}

/// App 的圖示；找不到時顯示空白框。
private struct AppIcon: View {
    let bundleId: String

    var body: some View {
        let id = bundleId.trimmingCharacters(in: .whitespaces)
        if !id.isEmpty, let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: id) {
            Image(nsImage: NSWorkspace.shared.icon(forFile: url.path))
                .resizable()
                .frame(width: 20, height: 20)
        } else {
            Image(systemName: "app.dashed")
                .foregroundColor(.secondary)
                .frame(width: 20, height: 20)
        }
    }
}

/// 執行中、有視窗的 App（名稱, bundle id），依名稱排序、去掉 HiIme 自己。
private func runningApps() -> [(name: String, id: String)] {
    var seen = Set<String>()
    return NSWorkspace.shared.runningApplications
        .filter { $0.activationPolicy == .regular }
        .compactMap { app -> (String, String)? in
            guard let id = app.bundleIdentifier, id != settingsBundleId, seen.insert(id).inserted else { return nil }
            return (app.localizedName ?? id, id)
        }
        .sorted { $0.0.localizedStandardCompare($1.0) == .orderedAscending }
}

/// 開檔案面板選一個 App，回傳它的 bundle id。
private func chooseApp() -> String? {
    let panel = NSOpenPanel()
    panel.title = "選擇 App"
    panel.directoryURL = URL(fileURLWithPath: "/Applications")
    panel.allowedContentTypes = [.application]
    panel.allowsMultipleSelection = false
    guard panel.runModal() == .OK, let url = panel.url else { return nil }
    return Bundle(url: url)?.bundleIdentifier
}

/// 新增 App 的選單：執行中的 App，或從檔案選。
private struct AddAppMenu: View {
    let title: String
    let add: (String) -> Void

    var body: some View {
        Menu {
            let apps = runningApps()
            if !apps.isEmpty {
                Section("執行中的 App") {
                    ForEach(apps, id: \.id) { app in
                        Button("\(app.name)（\(app.id)）") { add(app.id) }
                    }
                }
            }
            Divider()
            Button("選擇 App…") {
                if let id = chooseApp() { add(id) }
            }
            Button("手動輸入 bundle id") { add("") }
        } label: {
            Label(title, systemImage: "plus")
        }
        .fixedSize()
    }
}

/// bundle id 清單：每列顯示 App 名稱與可編輯的 bundle id，可以新增、移除。
private struct AppList: View {
    @Binding var items: [String]
    var empty = "沒有 App"

    var body: some View {
        if items.isEmpty {
            Text(empty).foregroundColor(.secondary)
        }
        ForEach(items.indices, id: \.self) { i in
            let id = element($items, i, default: "")
            HStack {
                AppIcon(bundleId: id.wrappedValue)
                Text(appName(id.wrappedValue) ?? "（未安裝或未填）")
                    .foregroundColor(appName(id.wrappedValue) == nil ? .secondary : .primary)
                    .frame(width: 160, alignment: .leading)
                    .lineLimit(1)
                TextField("bundle id", text: id, prompt: Text("bundle id"))
                    .textFieldStyle(.roundedBorder)
                    .labelsHidden()
                    .multilineTextAlignment(.leading)
                RemoveButton { if i < items.count { items.remove(at: i) } }
            }
        }
        AddAppMenu(title: "新增 App") { id in
            if id.isEmpty || !items.contains(id) { items.append(id) }
        }
    }
}

// MARK: 字根表

private struct GeneralPage: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        Form {
            Section {
                if model.settings.cinTables.isEmpty {
                    Text("尚未匯入").foregroundColor(.secondary)
                }
                ForEach(model.settings.cinTables, id: \.id) { table in
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Image(systemName: "character.book.closed").foregroundColor(.accentColor)
                            TextField("名稱", text: tableName(table.id), prompt: Text("名稱"))
                                .textFieldStyle(.roundedBorder)
                                .labelsHidden()
                                .multilineTextAlignment(.leading)
                                .frame(maxWidth: 220)
                            Spacer()
                            Toggle("整段組字（Enter 送出）", isOn: tableBuffered(table.id))
                            RemoveButton { model.removeCinTable(table.id) }
                        }
                        Text(table.file)
                            .font(.caption)
                            .foregroundColor(.secondary)
                            .textSelection(.enabled)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                    .padding(.vertical, 2)
                }
                HStack {
                    Button {
                        model.importCinTableDraft()
                    } label: {
                        Label("匯入 .cin…", systemImage: "square.and.arrow.down")
                    }
                    if !model.cinStatus.isEmpty {
                        Note(model.cinStatus)
                    }
                }
            } header: {
                Text("字根表")
            } footer: {
                Note("依清單順序在輸入法選單列出，字根表模式按 Control+Shift+Space 循環切換。開啟「整段組字」後，選好的字先留在組字區，按 Enter 才送出，也才能找錯字。")
            }
            Section("設定檔") {
                LabeledContent("位置") {
                    Text(hiimeConfigPath)
                        .textSelection(.enabled)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
                Button("在 Finder 中顯示") {
                    let url = URL(fileURLWithPath: hiimeConfigPath)
                    if FileManager.default.fileExists(atPath: url.path) {
                        NSWorkspace.shared.activateFileViewerSelecting([url])
                    } else {
                        NSWorkspace.shared.open(url.deletingLastPathComponent())
                    }
                }
                Note("從這裡儲存會重寫設定檔，手寫的註解不會保留。")
            }
        }
        .formStyle(.grouped)
    }

    /// 依 id 存取：移除一列後舊的列可能再算一次，固定索引會越界。
    private func tableName(_ id: String) -> Binding<String> {
        Binding(get: { model.settings.cinTables.first { $0.id == id }?.name ?? "" },
                set: { value in
                    if let i = model.settings.cinTables.firstIndex(where: { $0.id == id }) {
                        model.settings.cinTables[i].name = value
                    }
                })
    }

    /// 同 `tableName`，依 id 存取整段組字開關。
    private func tableBuffered(_ id: String) -> Binding<Bool> {
        Binding(get: { model.settings.cinTables.first { $0.id == id }?.buffered ?? false },
                set: { value in
                    if let i = model.settings.cinTables.firstIndex(where: { $0.id == id }) {
                        model.settings.cinTables[i].buffered = value
                    }
                })
    }
}

// MARK: 錯字修正

/// 規則字串（「錯的→對的」，也接受 -> 與 =>）拆成兩邊；沒有分隔符號時全部當左邊。
private func splitRule(_ line: String) -> (String, String) {
    for sep in ["→", "->", "=>"] {
        if let r = line.range(of: sep) {
            return (String(line[..<r.lowerBound]), String(line[r.upperBound...]))
        }
    }
    return (line, "")
}

private struct CorrectionPage: View {
    @ObservedObject var model: SettingsModel
    /// 學到的常修正錯字：打開頁面與刪除後重讀。
    @State private var learned: [LearnedFix] = []
    @State private var learnedNote = ""

    var body: some View {
        let c = $model.settings.correction
        Form {
            Section {
                Toggle("標示組字區中可能打錯的字", isOn: c.enabled)
                Toggle("也用 AI 判斷", isOn: c.useAi)
                    .disabled(!c.wrappedValue.enabled)
            } header: {
                Text("標示")
            } footer: {
                Note("找同音字與近音字（聲調不同、ㄓㄔㄕ↔ㄗㄘㄙ、ㄣ↔ㄥ）；字根表另外找同碼字與差一個字根的字（打錯、多打、少打一鍵或相鄰兩鍵打反），需要開啟該表的「整段組字」。Tab 選擇、Enter 套用、Esc 取消。AI 判斷需要輸入法有綁定 AI profile。學習開啟時會記住你常修正的詞，之後句子裡出現時標「常錯」。")
            }
            Section {
                Toggle("學到的常錯字直接改", isOn: c.autoLearned)
                    .disabled(!c.wrappedValue.enabled)
                if c.wrappedValue.autoRules.isEmpty && learned.isEmpty {
                    Text("還沒有規則").foregroundColor(.secondary)
                }
                ForEach(c.wrappedValue.autoRules.indices, id: \.self) { i in
                    RuleRow(line: element(c.autoRules, i, default: "")) {
                        if i < c.wrappedValue.autoRules.count { c.wrappedValue.autoRules.remove(at: i) }
                    }
                }
                Button {
                    c.wrappedValue.autoRules.append("")
                } label: {
                    Label("新增規則", systemImage: "plus")
                }
                .disabled(!c.wrappedValue.enabled)
                ForEach(learned, id: \.self) { fix in
                    LearnedRow(fix: fix, status: status(fix),
                               edit: $model.learnedEdits[fix], remove: { remove(fix) })
                }
                if !learnedNote.isEmpty {
                    Note(learnedNote)
                }
            } header: {
                Text("自動改字（不用按 Tab）")
            } footer: {
                Note("標「學到的」是你常套用的修正。按鉛筆直接修改，次數會保留，按「儲存」後生效；按移除立即生效，不必按儲存。學到的以詞為單位（例如「再家 → 在家」），由 AI 斷詞，不能用時改用詞庫；同一個詞套用 3 次以上又沒被拒絕過才直接改。修在句尾、後面沒有字的只標示。自己定義的規則：組字區出現左邊這一段就直接換成右邊，兩邊字數要一樣；寫得越長越不會誤改，例如「我再家 → 我在家」只改這個情境，寫「再 → 在」則每個「再」都改。注音只能改成同音、近音字；字根表可以改成表中有的任何字。改過的字有虛線底線，Esc 復原。")
            }
        }
        .formStyle(.grouped)
        .onAppear { refreshLearned() }
        // 儲存後視窗還開著時（其他項目出錯），列出改好的詞。
        .onChange(of: model.learnedEdits.count) { _ in refreshLearned() }
    }

    /// 這個修正現在會怎麼用。
    private func status(_ fix: LearnedFix) -> String {
        let settings = model.settings
        if !settings.correction.enabled || !settings.privacy.learning { return "目前不使用" }
        if fix.rejected > 0 { return "拒絕過 \(fix.rejected) 次，只標示" }
        return fix.autoReady && settings.correction.autoLearned ? "直接改" : "只標示"
    }

    /// 學習紀錄在輸入法的記憶體裡，向輸入法取。
    private func refreshLearned() {
        do {
            let fixes = try remoteLearnedFixes(configPath: hiimeConfigPath)
            learned = fixes ?? []
            learnedNote = fixes == nil ? "HiIme 輸入法沒有在執行，切換到 HiIme 打一個字後重新打開這一頁，就會列出學到的修正。" : ""
        } catch {
            learned = []
            learnedNote = errorMessage(error)
        }
    }

    private func remove(_ fix: LearnedFix) {
        do {
            try remoteRemoveLearnedFix(configPath: hiimeConfigPath, from: fix.from, to: fix.to)
            model.learnedEdits[fix] = nil
            refreshLearned()
        } catch {
            showAlert(errorMessage(error))
        }
    }
}

/// 一個學到的常修正錯字：詞組、次數與目前的用法。`edit` 不是 `nil` 時正在編輯，內容是「錯的→對的」。
private struct LearnedRow: View {
    let fix: LearnedFix
    let status: String
    @Binding var edit: String?
    let remove: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                if let line = edit {
                    RuleFields(line: Binding(get: { line }, set: { edit = $0 }))
                } else {
                    Text(fix.from)
                    Image(systemName: "arrow.right").foregroundColor(.secondary)
                    Text(fix.to)
                }
                Text("學到的").font(.caption).foregroundColor(.secondary)
                Spacer()
                Text("套用 \(fix.accepted) 次・\(status)").font(.caption).foregroundColor(.secondary)
                Button {
                    edit = edit == nil ? "\(fix.from)→\(fix.to)" : nil
                } label: {
                    Image(systemName: edit == nil ? "pencil" : "arrow.uturn.backward").foregroundColor(.secondary)
                }
                .buttonStyle(.borderless)
                .help(edit == nil ? "修改這個詞" : "不改了")
                RemoveButton(action: remove)
            }
            if let line = edit, let error = checkLearnedFix(from: splitRule(line).0, to: splitRule(line).1) {
                Text(error).font(.caption).foregroundColor(.red)
            }
        }
    }
}

/// 規則字串「錯的→對的」的左右兩個欄位。
private struct RuleFields: View {
    @Binding var line: String

    var body: some View {
        let from = Binding(get: { splitRule(line).0 }, set: { line = compose($0, splitRule(line).1) })
        let to = Binding(get: { splitRule(line).1 }, set: { line = compose(splitRule(line).0, $0) })
        TextField("錯的", text: from, prompt: Text("錯的，例如：我再家"))
            .textFieldStyle(.roundedBorder)
            .labelsHidden()
            .multilineTextAlignment(.leading)
        Image(systemName: "arrow.right").foregroundColor(.secondary)
        TextField("對的", text: to, prompt: Text("對的，例如：我在家"))
            .textFieldStyle(.roundedBorder)
            .labelsHidden()
            .multilineTextAlignment(.leading)
    }

    /// 兩邊都空時存成空字串（儲存時略過），否則存成「錯的→對的」。
    private func compose(_ from: String, _ to: String) -> String {
        from.isEmpty && to.isEmpty ? "" : "\(from)→\(to)"
    }
}

/// 一條自動改字規則：左右兩個欄位，格式不對時在下面顯示原因。
private struct RuleRow: View {
    @Binding var line: String
    let remove: () -> Void

    var body: some View {
        let parts = splitRule(line)
        let error = line.trimmingCharacters(in: .whitespaces).isEmpty ? nil : checkAutoRules(lines: [line]).first
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                RuleFields(line: $line)
                RemoveButton(action: remove)
            }
            if let error, !(parts.0.isEmpty || parts.1.isEmpty) {
                Text(error.components(separatedBy: "：").last ?? error)
                    .font(.caption)
                    .foregroundColor(.red)
            }
        }
    }
}

// MARK: 詞語

/// 注音詞庫路徑：設定 App 在 HiIme.app/Contents/Applications/ 裡，詞庫在 HiIme.app/Contents/Resources/，
/// 內建詞語與拒收清單在它旁邊的 words/。
private let dictPath = Bundle.main.bundleURL
    .deletingLastPathComponent()
    .deletingLastPathComponent()
    .appendingPathComponent("Resources/mcbopomofo-data.txt").path

/// 略過的詞：「略過 3 個：短信（大陸用語）、软件（含簡體字「软」）…」。
private func skippedText(_ count: UInt64, _ examples: [SkippedWord]) -> String {
    let list = examples.map { "\($0.word)（\($0.reason)）" }.joined(separator: "、")
    return "略過 \(count) 個：\(list)\(UInt64(examples.count) < count ? "…" : "")"
}

private struct WordsPage: View {
    @ObservedObject var model: SettingsModel
    /// 詞數統計：打開頁面、匯入與重新載入後重讀。
    @State private var stats: WordStats?
    @State private var status = ""

    var body: some View {
        Form {
            Section {
                Toggle("使用內建詞語", isOn: $model.settings.words.includeBuiltin)
                if let s = stats {
                    LabeledContent("詞數", value: "\(s.builtin) 個")
                }
            } header: {
                Text("內建詞語")
            } footer: {
                Note("上市、上櫃、興櫃公司簡稱（證交所、櫃買中心開放資料）與 OpenCC 的台灣用語。內建詞只出現在注音候選中，常選之前不改變預設組字；錯字修正把它們當成認得的詞，關聯字詞也會列出。按「儲存」後生效。")
            }
            Section {
                if let s = stats {
                    LabeledContent("詞數", value: "\(s.user) 個")
                    if s.skipped > 0 {
                        Note(skippedText(s.skipped, s.skippedExamples))
                    }
                    LabeledContent("位置") {
                        Text(s.path)
                            .textSelection(.enabled)
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                }
                HStack {
                    Button {
                        importFile()
                    } label: {
                        Label("匯入檔案…", systemImage: "square.and.arrow.down")
                    }
                    Button("在 Finder 中顯示") { reveal() }
                        .disabled(stats == nil)
                    Button("重新載入") {
                        status = reload() ?? "已通知輸入法重新載入詞語檔。"
                        refresh()
                    }
                }
                if !status.isEmpty {
                    Note(status)
                }
            } header: {
                Text("使用者詞語")
            } footer: {
                Note("文字檔（UTF-8），一行一個詞，# 開頭是註解。詞後面可以空一格接讀音，音節以 - 連接，例如「台泥 ㄊㄞˊ-ㄋㄧˊ」；沒寫讀音時由單字讀音推導。大陸用語與含簡體字的詞會略過。自己的詞會參與注音組字，也用在錯字修正與關聯字詞。直接編輯檔案後按「重新載入」；匯入會自動重新載入。重新載入只套用已儲存的設定。")
            }
        }
        .formStyle(.grouped)
        .onAppear { refresh() }
    }

    private func refresh() {
        do {
            stats = try wordStats(configPath: hiimeConfigPath, dictPath: dictPath)
        } catch {
            stats = nil
            status = errorMessage(error)
        }
    }

    /// 請輸入法重新載入；回傳錯誤訊息，成功（或輸入法沒在執行）時是 nil。
    private func reload() -> String? {
        do {
            return try remoteReload(configPath: hiimeConfigPath).map { "重新載入時發生錯誤：\($0)" }
        } catch {
            return "沒辦法通知輸入法重新載入：\(errorMessage(error))"
        }
    }

    /// 選一個文字檔，過濾後把還沒有的詞加進使用者詞語檔，再請輸入法重新載入。立即生效，不等「儲存」。
    private func importFile() {
        let panel = NSOpenPanel()
        panel.title = "匯入詞語檔"
        panel.canChooseDirectories = false
        panel.allowsMultipleSelection = false
        panel.allowedContentTypes = [.text]
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            let r = try importWords(configPath: hiimeConfigPath, dictPath: dictPath, srcPath: url.path)
            var lines = ["新增 \(r.added) 個、已有 \(r.existing) 個。"]
            if r.skipped > 0 {
                lines.append(skippedText(r.skipped, r.skippedExamples))
            }
            if let error = reload() {
                lines.append(error)
            }
            status = lines.joined(separator: "\n")
        } catch {
            status = errorMessage(error)
        }
        refresh()
    }

    /// 檔案還不存在時先建立空檔，Finder 才選得到。
    private func reveal() {
        guard let path = stats?.path else { return }
        let url = URL(fileURLWithPath: path)
        let fm = FileManager.default
        if !fm.fileExists(atPath: path) {
            try? fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            fm.createFile(atPath: path, contents: nil)
        }
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }
}

// MARK: AI

private struct AiPage: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        HStack(spacing: 0) {
            VStack(spacing: 0) {
                List(model.drafts, selection: $model.selection) { draft in
                    Label(draft.profile.name.isEmpty ? "（未命名）" : draft.profile.name,
                          systemImage: symbol(draft.profile.provider))
                }
                Divider()
                HStack(spacing: 4) {
                    Button { model.addProfile() } label: { Image(systemName: "plus") }
                        .help("新增 profile")
                    Button {
                        if let id = model.selection { model.removeProfile(id) }
                    } label: { Image(systemName: "minus") }
                        .help("刪除選取的 profile")
                        .disabled(model.selection == nil)
                    Spacer()
                }
                .buttonStyle(.borderless)
                .padding(8)
            }
            .frame(width: 200)
            Divider()
            if let draft = model.drafts.first(where: { $0.id == model.selection }) {
                // 依 profile 區分畫面，換 profile 時測試結果不會沿用。
                ProfileForm(model: model, snapshot: draft).id(draft.id)
            } else {
                VStack(spacing: 8) {
                    Image(systemName: "sparkles").font(.largeTitle).foregroundColor(.secondary)
                    Text("按 ＋ 新增 AI profile").foregroundColor(.secondary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
    }

    private func symbol(_ provider: Provider) -> String {
        switch provider {
        case .ollama: return "desktopcomputer"
        case .claude: return "cloud"
        case .apple: return "apple.logo"
        }
    }
}

private func optionalText(_ value: Binding<String?>) -> Binding<String> {
    Binding(get: { value.wrappedValue ?? "" }, set: { value.wrappedValue = $0 })
}

private struct ProfileForm: View {
    @ObservedObject var model: SettingsModel
    /// 建立畫面當下的 profile；只在刪除後畫面還沒換掉的瞬間當作讀取的備用值。
    let snapshot: ProfileDraft
    @State private var testing = false
    @State private var testResult = ""

    var body: some View {
        // 依 id 存取而不是固定索引：刪除 profile 後舊畫面可能再算一次，固定索引會越界。
        let id = snapshot.id
        let draft = Binding(get: { model.drafts.first { $0.id == id } ?? snapshot },
                            set: { value in
                                if let i = model.drafts.firstIndex(where: { $0.id == id }) {
                                    model.drafts[i] = value
                                }
                            })
        let p = draft.profile
        let appleReason = appleModelUnavailableReason()
        Form {
            Section("基本") {
                TextField("名稱", text: p.name)
                // 換成 Apple 時清掉 cloud：從 Ollama 帶過來的 cloud = true 會讓 Apple profile 被當成雲端，
                // 而 Apple 的表單沒有這個開關可以清掉。
                Picker("Provider", selection: Binding(get: { p.wrappedValue.provider },
                                                      set: { value in
                                                          p.wrappedValue.provider = value
                                                          if value == .apple { p.wrappedValue.cloud = nil }
                                                      })) {
                    Text("Ollama").tag(Provider.ollama)
                    Text("Claude").tag(Provider.claude)
                    // 不能用時把原因放在選項上：選項變灰選不到，下面的說明就看不到。
                    Text(appleReason.map { "Apple（內建）：\($0)" } ?? "Apple（內建）")
                        .tag(Provider.apple)
                        .disabled(appleReason != nil)
                }
                switch p.wrappedValue.provider {
                case .ollama:
                    TextField("Endpoint", text: optionalText(p.endpoint), prompt: Text("空白用預設"))
                    TextField("Model", text: p.model)
                    Toggle("遠端 Ollama，視為雲端", isOn: Binding(get: { p.wrappedValue.cloud ?? false },
                                                           set: { p.wrappedValue.cloud = $0 ? true : nil }))
                case .claude:
                    TextField("Endpoint", text: optionalText(p.endpoint), prompt: Text("空白用預設"))
                    TextField("Model", text: p.model)
                    TextField("Effort", text: optionalText(p.effort), prompt: Text("low／medium／high，空白用模型預設"))
                    SecureField("API key", text: draft.newKey)
                    Note(keyStatus(draft.wrappedValue))
                case .apple:
                    Text(appleReason.map { "無法使用：\($0)" } ?? "裝置上的模型，不連網路")
                        .foregroundColor(appleReason == nil ? .secondary : .red)
                }
            }
            Section("生成") {
                if p.wrappedValue.provider != .claude {
                    TextField("Temperature", value: p.temperature, format: .number)
                }
                TextField("Max tokens", value: p.maxTokens, format: .number)
                TextField("AI 補充數", value: p.candidates, format: .number)
            }
            Section("時間") {
                TextField("Debounce（毫秒）", value: p.debounceMs, format: .number)
                TextField("逾時（毫秒）", value: p.timeoutMs, format: .number)
            }
            Section {
                HStack {
                    Button {
                        runTest(draft.wrappedValue)
                    } label: {
                        Label(testing ? "測試中…" : "測試", systemImage: "play.circle")
                    }
                    .disabled(testing)
                    if testing { ProgressView().controlSize(.small) }
                }
                if !testResult.isEmpty {
                    Text(testResult).textSelection(.enabled)
                }
            } header: {
                Text("測試")
            } footer: {
                Note("送出範例句子「我們明天去」，顯示 AI 可以接在後面的短詞與耗時。")
            }
        }
        .formStyle(.grouped)
    }

    /// 用畫面上目前的內容（可以還沒儲存）送一次範例請求，顯示 AI 給的詞與耗時。
    /// 由輸入法執行，會阻塞到有結果（最多約 70 秒），放到背景執行緒。
    private func runTest(_ draft: ProfileDraft) {
        NSApp.keyWindow?.makeFirstResponder(nil) // 先結束欄位編輯，數字欄位才會寫回
        let profile = draft.profile
        let unsavedKey = profile.provider == .claude && !draft.newKey.isEmpty
        testing = true
        testResult = ""
        DispatchQueue.global(qos: .userInitiated).async {
            var text: String
            do {
                let r = try remoteTestProfile(configPath: hiimeConfigPath, profile: profile)
                text = String(format: "✓ %.1f 秒：", Double(r.millis) / 1000)
                text += r.suggestions.isEmpty ? "模型有回應，但沒有可以接在後面的短詞" : r.suggestions.joined(separator: "／")
                if r.millis > r.timeoutMs {
                    text += String(format: "\n⚠ 超過逾時設定（%.1f 秒），打字時這個結果會被丟棄；請調高逾時或換較小的模型。",
                                   Double(r.timeoutMs) / 1000)
                }
            } catch {
                text = "✗ " + errorMessage(error)
                if unsavedKey {
                    text += "\n測試用的是 Keychain 裡已存的 key；新輸入的 key 要先按「儲存」。"
                }
            }
            DispatchQueue.main.async {
                testResult = text
                testing = false
            }
        }
    }

    private func keyStatus(_ draft: ProfileDraft) -> String {
        if !draft.newKey.isEmpty {
            return "儲存時寫入 Keychain（HiIme \(draft.profile.name.trimmingCharacters(in: .whitespacesAndNewlines))）"
        }
        if let service = draft.profile.apiKeyKeychain, Keychain.hasKey(service: service) {
            return "Keychain：已設定（\(service)）"
        }
        return "Keychain：未設定"
    }
}

// MARK: AI 綁定

private struct BindingsPage: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        Form {
            Section {
                profilePicker("注音", selection: model.imeBinding("bopomofo"), none: "不使用 AI")
                profilePicker("字根表（預設）", selection: model.imeBinding("cin"), none: "不使用 AI")
                ForEach(model.settings.cinTables, id: \.id) { table in
                    profilePicker("　\(table.name)", selection: model.imeBinding("cin:\(table.id)"),
                                  none: "同字根表（預設）")
                }
            } header: {
                Text("輸入法")
            } footer: {
                Note("每張字根表可以個別綁定，沒有個別綁定時用「字根表（預設）」。")
            }
            Section {
                if model.settings.apps.isEmpty {
                    Text("沒有 App 覆寫").foregroundColor(.secondary)
                }
                ForEach(model.settings.apps.indices, id: \.self) { i in
                    let key = app(i, \.key)
                    HStack {
                        AppIcon(bundleId: key.wrappedValue)
                        Text(appName(key.wrappedValue) ?? "（未安裝或未填）")
                            .foregroundColor(appName(key.wrappedValue) == nil ? .secondary : .primary)
                            .frame(width: 140, alignment: .leading)
                            .lineLimit(1)
                        TextField("bundle id", text: key, prompt: Text("bundle id"))
                            .textFieldStyle(.roundedBorder)
                            .labelsHidden()
                            .multilineTextAlignment(.leading)
                        profilePicker("", selection: app(i, \.profile), none: nil)
                            .labelsHidden()
                            .frame(width: 160)
                        RemoveButton {
                            if i < model.settings.apps.count { model.settings.apps.remove(at: i) }
                        }
                    }
                }
                AddAppMenu(title: "新增 App 覆寫") { id in
                    model.settings.apps.append(AppBinding(key: id, profile: model.drafts.first?.id.uuidString ?? ""))
                }
                .disabled(model.drafts.isEmpty)
            } header: {
                Text("App 覆寫")
            } footer: {
                Note("在這些 App 裡改用指定的 profile，優先於上面的輸入法綁定。")
            }
        }
        .formStyle(.grouped)
    }

    private func app(_ i: Int, _ field: WritableKeyPath<AppBinding, String>) -> Binding<String> {
        Binding(get: { i < model.settings.apps.count ? model.settings.apps[i][keyPath: field] : "" },
                set: { if i < model.settings.apps.count { model.settings.apps[i][keyPath: field] = $0 } })
    }

    /// `none` 是沒有綁定（空字串）那個選項的文字；nil 表示必須選一個 profile。
    private func profilePicker(_ title: String, selection: Binding<String>, none: String?) -> some View {
        Picker(title, selection: selection) {
            if let none {
                Text(none).tag("")
            }
            ForEach(model.drafts) { Text($0.profile.name).tag($0.id.uuidString) }
        }
    }
}

// MARK: 隱私

private struct PrivacyPage: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        let privacy = $model.settings.privacy
        Form {
            Section("上下文") {
                TextField("保留秒數", value: privacy.contextTtlSecs, format: .number)
                TextField("每個 App 保留字數", value: privacy.contextMaxChars, format: .number)
            }
            Section {
                AppList(items: privacy.appBlocklist)
            } header: {
                Text("不記錄上下文、不觸發 AI，也不顯示關聯字詞的 App")
            }
            Section {
                Toggle("允許雲端 profile", isOn: privacy.allowCloud)
                AppList(items: privacy.cloudDisabledApps)
            } header: {
                Text("雲端")
            } footer: {
                Note("清單中的 App 不使用雲端 profile（例如 Claude、遠端 Ollama）。")
            }
        }
        .formStyle(.grouped)
    }
}

// MARK: 學習

private struct LearningPage: View {
    @ObservedObject var model: SettingsModel
    /// 學習紀錄筆數與統計：打開頁面與清除後重讀。
    @State private var stats: LearningStats?
    @State private var statsNote = ""

    var body: some View {
        let privacy = $model.settings.privacy
        Form {
            Section {
                Toggle("從選取與自行輸入的內容學習", isOn: privacy.learning)
                Toggle("學習紀錄也送給雲端 profile", isOn: privacy.learningToCloud)
                TextField("保留天數", value: privacy.learningRetentionDays, format: .number)
                TextField("筆數上限", value: privacy.learningMaxEntries, format: .number)
            } header: {
                Text("設定")
            } footer: {
                Note("學習開啟時也會記住你常選的字：同一個碼或讀音選過 3 次以上、而且比原本的預設常用，就變成預設，候選字的順序不變。")
            }
            Section {
                if let s = stats {
                    LabeledContent("學習紀錄", value: "\(s.entries) 筆")
                    LabeledContent("來源", value: "選取 \(s.recordedAccepted) 次、自行輸入 \(s.recordedTyped) 次")
                    LabeledContent("本機的詞", value: "出現 \(s.localShown) 次、採用 \(s.localAdopted) 次（\(rate(s.localAdopted, s.localShown))）")
                    LabeledContent("AI 的詞", value: "出現 \(s.aiShown) 次、採用 \(s.aiAdopted) 次（\(rate(s.aiAdopted, s.aiShown))）")
                }
                if !statsNote.isEmpty {
                    Note(statsNote)
                }
                // 立即清除，不等「儲存」。
                Button(role: .destructive) {
                    if confirmClearLearning() { refreshStats() }
                } label: {
                    Label("清除學習紀錄…", systemImage: "trash")
                }
            } header: {
                Text("統計（從上次清除起累計）")
            } footer: {
                Note("出現與採用以回合計：從清單出現到打完一句（句末標點、Enter 或滿 30 字等）。用 ⌥數字或滑鼠選了詞才算採用，一回合只算一次。清除立即生效，不必按儲存。")
            }
        }
        .formStyle(.grouped)
        .onAppear { refreshStats() }
    }

    /// 採用率百分比；出現 0 次時顯示「—」。
    private func rate(_ adopted: UInt64, _ shown: UInt64) -> String {
        shown == 0 ? "—" : "\(adopted * 100 / shown)%"
    }

    /// 學習紀錄在輸入法的記憶體裡，向輸入法取；輸入法沒在執行時不顯示統計。
    private func refreshStats() {
        do {
            stats = try remoteLearningStats(configPath: hiimeConfigPath)
            statsNote = stats == nil ? "HiIme 輸入法沒有在執行，切換到 HiIme 打一個字後重新打開這一頁，就會顯示統計。" : ""
        } catch {
            stats = nil
            statsNote = errorMessage(error)
        }
    }
}

// MARK: 顯示

private struct DisplayPage: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        Form {
            Section("關聯字詞") {
                Toggle("組字中按 Backspace 時仍顯示建議", isOn: $model.settings.suggestAfterBackspace)
                Note("關閉後，組字中按 Backspace 就收起建議，再打字才重新列出。沒有待送出的字時，按 Backspace 一律不顯示。")
            }
            Section {
                AppList(items: $model.settings.inlineApps)
            } header: {
                Text("在組字文字中標示游標的 App")
            } footer: {
                Note("終端機不畫組字中的游標；這些 App 在游標不在最後時，於組字文字的游標處放「|」（只顯示，不會送出）。")
            }
        }
        .formStyle(.grouped)
    }
}
