// 原生設定視窗（SwiftUI，以 NSWindow 承載）與選單共用的小工具：選字根表、錯誤訊息、Keychain 寫入。
// 只在主執行緒使用。

import Cocoa
import Security
import SwiftUI
import UniformTypeIdentifiers

// MARK: 共用工具

/// 取出核心錯誤的訊息（產生的 errorDescription 會帶型別名稱，不適合直接顯示）。
func errorMessage(_ error: Error) -> String {
    switch error {
    case HiImeError.Load(let message), HiImeError.Settings(let message):
        return message
    default:
        return "\(error)"
    }
}

/// 輸入法行程是 LSBackgroundOnly（activation policy 為 prohibited），要先改成 accessory
/// 才能把視窗帶到前景並取得焦點；accessory 不會出現在 Dock。
func bringHiImeToFront() {
    if let front = NSWorkspace.shared.frontmostApplication, front != .current {
        previousApp = front
    }
    NSApp.setActivationPolicy(.accessory)
    NSApp.activate(ignoringOtherApps: true)
}

/// 叫出 HiIme 視窗前在前景的 App。
private var previousApp: NSRunningApplication?

/// 面板、提示或設定視窗都關掉後把前景交還原本的 App，否則接著打的字送不到那個 App。
/// 不用 NSApp.hide：它會連候選窗一起藏起來。
func returnToPreviousApp() {
    guard !SettingsWindow.isOpen, let app = previousApp else { return }
    previousApp = nil
    app.activate(options: [])
}

func showAlert(_ message: String) {
    bringHiImeToFront()
    let alert = NSAlert()
    alert.messageText = "HiIme"
    alert.informativeText = message
    alert.runModal()
    returnToPreviousApp()
}

/// 問過使用者後清除學習紀錄（所有輸入模式共用，立即存檔），再丟掉各 session 進行中的回合與
/// 建議（可能是清除前學到的本機候選），否則回合結束時會把清除前的內容寫回去。
func confirmClearLearning() {
    bringHiImeToFront()
    let alert = NSAlert()
    alert.messageText = "清除學習紀錄？"
    alert.informativeText = "從選取與自行輸入的內容學到的紀錄會全部刪除，無法復原。"
    alert.addButton(withTitle: "清除")
    alert.addButton(withTitle: "取消")
    let confirmed = alert.runModal() == .alertFirstButtonReturn
    returnToPreviousApp()
    guard confirmed else { return }
    do {
        try clearLearning(configPath: Sessions.configPath)
    } catch {
        showAlert(errorMessage(error))
        return
    }
    Sessions.all.forEach { $0.discardLearning() }
    InputController.active?.hideSuggestions()
}

/// 開檔案面板選 .cin，選好後把路徑交給 `done`。
func chooseCinTable(_ done: @escaping (String) -> Void) {
    bringHiImeToFront()
    let panel = NSOpenPanel()
    panel.title = "匯入 .cin 字根表"
    panel.canChooseDirectories = false
    panel.allowsMultipleSelection = false
    if let cin = UTType(filenameExtension: "cin") {
        panel.allowedContentTypes = [cin]
    }
    panel.begin { response in
        if response == .OK, let url = panel.url {
            done((url.path as NSString).abbreviatingWithTildeInPath)
        }
        returnToPreviousApp()
    }
}

/// 核心以服務名稱 + 帳號 `hiime` 讀一般密碼（檔案型 login keychain），這裡寫同一個位置。
/// 不設 kSecUseDataProtectionKeychain，否則核心讀不到。
enum Keychain {
    static let account = "hiime"

    static func hasKey(service: String) -> Bool {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        return SecItemCopyMatching(query as CFDictionary, nil) == errSecSuccess
    }

    static func save(service: String, key: String) throws {
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ]
        let data = Data(key.utf8)
        var status = SecItemUpdate(query as CFDictionary, [kSecValueData as String: data] as CFDictionary)
        if status == errSecItemNotFound {
            var item = query
            item[kSecValueData as String] = data
            status = SecItemAdd(item as CFDictionary, nil)
        }
        guard status == errSecSuccess else {
            let reason = SecCopyErrorMessageString(status, nil) as String? ?? "\(status)"
            throw HiImeError.Settings(message: "無法寫入 Keychain（\(service)）：\(reason)")
        }
    }
}

// MARK: 視窗

enum SettingsWindow {
    private static var window: NSWindow?

    static var isOpen: Bool { window?.isVisible ?? false }

    /// 同一時間只開一個；已開著就帶到前面，否則重新讀設定檔建立。
    static func show() {
        bringHiImeToFront()
        if let window, window.isVisible {
            window.makeKeyAndOrderFront(nil)
            return
        }
        let window = EditingWindow(contentRect: NSRect(x: 0, y: 0, width: 640, height: 520),
                                   styleMask: [.titled, .closable, .resizable],
                                   backing: .buffered, defer: false)
        let model = SettingsModel { [weak window] in window?.close() }
        window.title = "HiIme 偏好設定"
        window.isReleasedWhenClosed = false
        window.contentView = NSHostingView(rootView: SettingsView(model: model))
        window.center()
        window.makeKeyAndOrderFront(nil)
        self.window = window
    }
}

/// 背景程式沒有主選單，⌘C／⌘V 等編輯快捷鍵沒有選單項目可觸發，這裡直接轉成對應的動作
/// （貼上 API key 會用到）。
private final class EditingWindow: NSWindow {
    // 取消、儲存、關閉鈕、⌘W 都會經過這裡。
    override func close() {
        super.close()
        returnToPreviousApp()
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        if flags == .command, let key = event.charactersIgnoringModifiers {
            let action: Selector?
            switch key {
            case "x": action = #selector(NSText.cut(_:))
            case "c": action = #selector(NSText.copy(_:))
            case "v": action = #selector(NSText.paste(_:))
            case "a": action = #selector(NSText.selectAll(_:))
            case "z": action = Selector(("undo:"))
            case "w": action = #selector(NSWindow.performClose(_:))
            default: action = nil
            }
            if let action, NSApp.sendAction(action, to: nil, from: self) {
                return true
            }
        }
        return super.performKeyEquivalent(with: event)
    }
}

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
    @Published var cinStatus = ""
    @Published var saveError = ""
    let close: () -> Void

    init(close: @escaping () -> Void) {
        self.close = close
        let settings: Settings
        do {
            settings = try loadSettings(path: Sessions.configPath)
            loadError = nil
        } catch {
            // 只是佔位：有 loadError 時不顯示表單、不能儲存。
            settings = Settings(cinTables: [],
                                privacy: PrivacySettings(contextTtlSecs: 0, contextMaxChars: 0, appBlocklist: [],
                                                         allowCloud: false, cloudDisabledApps: [],
                                                         learning: false, learningToCloud: false,
                                                         learningMaxEntries: 0, learningRetentionDays: 0),
                                profiles: [], ime: [], apps: [])
            loadError = "設定檔無法讀取，請先修正 \(Sessions.configPath)：\n\(errorMessage(error))"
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
                let table = try importCinTable(configPath: Sessions.configPath, srcPath: path)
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
        out.apps.removeAll { $0.key.trimmingCharacters(in: .whitespaces).isEmpty }
        do {
            try saveSettings(path: Sessions.configPath, settings: out)
        } catch {
            saveError = errorMessage(error)
            return
        }
        var errors: [String] = []
        for key in keys {
            do {
                try Keychain.save(service: key.service, key: drafts[key.index].newKey)
                drafts[key.index].profile.apiKeyKeychain = key.service
                drafts[key.index].newKey = ""
            } catch {
                errors.append("設定已儲存，但 API key 沒有存進 Keychain，請再按一次儲存：\(errorMessage(error))")
            }
        }
        if let error = Sessions.reloadAll() {
            errors.append("已儲存，但套用時發生錯誤：\(error)")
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

struct SettingsView: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        VStack(spacing: 0) {
            if let loadError = model.loadError {
                Text(loadError)
                    .foregroundColor(.red)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .padding()
            } else {
                TabView {
                    GeneralPage(model: model).tabItem { Text("一般") }
                    AiPage(model: model).tabItem { Text("AI") }
                    PrivacyPage(model: model).tabItem { Text("隱私") }
                }
                .padding()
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
            .padding()
        }
        .frame(minWidth: 600, minHeight: 480)
    }
}

private struct GeneralPage: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        Form {
            Section("字根表（.cin，依清單順序循環切換）") {
                if model.settings.cinTables.isEmpty {
                    Text("尚未匯入").foregroundColor(.secondary)
                }
                ForEach(model.settings.cinTables, id: \.id) { table in
                    HStack {
                        TextField("名稱", text: tableName(table.id))
                        Text(table.file).foregroundColor(.secondary).textSelection(.enabled)
                        Button("移除") { model.removeCinTable(table.id) }
                    }
                }
                Button("匯入…") { model.importCinTableDraft() }
                if !model.cinStatus.isEmpty {
                    Text(model.cinStatus).foregroundColor(.secondary)
                }
            }
            Section("設定檔") {
                Text(Sessions.configPath).textSelection(.enabled)
                Button("在 Finder 中顯示") {
                    let url = URL(fileURLWithPath: Sessions.configPath)
                    if FileManager.default.fileExists(atPath: url.path) {
                        NSWorkspace.shared.activateFileViewerSelecting([url])
                    } else {
                        NSWorkspace.shared.open(url.deletingLastPathComponent())
                    }
                }
                Text("從這個視窗儲存會重寫設定檔，手寫的註解不會保留。")
                    .foregroundColor(.secondary)
            }
        }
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
}

private struct AiPage: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        VStack(alignment: .leading) {
            HStack(alignment: .top) {
                VStack(alignment: .leading) {
                    List(model.drafts, selection: $model.selection) { draft in
                        Text(draft.profile.name.isEmpty ? "（未命名）" : draft.profile.name)
                    }
                    HStack {
                        Button("＋") { model.addProfile() }
                        Button("－") {
                            if let id = model.selection { model.removeProfile(id) }
                        }
                        .disabled(model.selection == nil)
                    }
                }
                .frame(width: 150)
                if let draft = model.drafts.first(where: { $0.id == model.selection }) {
                    // 依 profile 區分畫面，換 profile 時測試結果不會沿用。
                    ProfileForm(model: model, snapshot: draft).id(draft.id)
                } else {
                    Text("按 ＋ 新增 AI profile").foregroundColor(.secondary)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            BindingsForm(model: model).frame(height: 170)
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
                TextField("Endpoint（空白用預設）", text: optionalText(p.endpoint))
                TextField("Model", text: p.model)
                TextField("Temperature", value: p.temperature, format: .number)
                Toggle("遠端 Ollama，視為雲端", isOn: Binding(get: { p.wrappedValue.cloud ?? false },
                                                       set: { p.wrappedValue.cloud = $0 ? true : nil }))
            case .claude:
                TextField("Endpoint（空白用預設）", text: optionalText(p.endpoint))
                TextField("Model", text: p.model)
                TextField("Effort（low／medium／high，空白用模型預設）", text: optionalText(p.effort))
                SecureField("API key", text: draft.newKey)
                Text(keyStatus(draft.wrappedValue)).foregroundColor(.secondary)
            case .apple:
                TextField("Temperature", value: p.temperature, format: .number)
                Text(appleReason.map { "無法使用：\($0)" } ?? "裝置上的模型，不連網路")
                    .foregroundColor(appleReason == nil ? .secondary : .red)
            }
            TextField("Max tokens", value: p.maxTokens, format: .number)
            TextField("候選數", value: p.candidates, format: .number)
            Picker("長度", selection: p.length) {
                Text("短").tag(Length.short)
                Text("適中").tag(Length.balanced)
                Text("長").tag(Length.long)
            }
            TextField("Debounce（毫秒）", value: p.debounceMs, format: .number)
            TextField("逾時（毫秒）", value: p.timeoutMs, format: .number)
            Section {
                Button(testing ? "測試中…" : "測試（送出範例句子「今天天氣很好，我們」）") {
                    runTest(draft.wrappedValue)
                }
                .disabled(testing)
                if !testResult.isEmpty {
                    Text(testResult).textSelection(.enabled)
                }
            }
        }
    }

    /// 用畫面上目前的內容（可以還沒儲存）送一次範例請求，顯示建議與耗時。
    /// test_profile 會阻塞到有結果（最多 60 秒），放到背景執行緒。
    private func runTest(_ draft: ProfileDraft) {
        NSApp.keyWindow?.makeFirstResponder(nil) // 先結束欄位編輯，數字欄位才會寫回
        let profile = draft.profile
        let unsavedKey = profile.provider == .claude && !draft.newKey.isEmpty
        testing = true
        testResult = ""
        DispatchQueue.global(qos: .userInitiated).async {
            var text: String
            do {
                let r = try testProfile(profile: profile)
                text = String(format: "✓ %.1f 秒：", Double(r.millis) / 1000)
                text += r.suggestions.isEmpty ? "模型有回應，但沒有解析出建議" : r.suggestions.joined(separator: "／")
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

private struct BindingsForm: View {
    @ObservedObject var model: SettingsModel

    var body: some View {
        Form {
            Section("綁定") {
                profilePicker("注音", selection: model.imeBinding("bopomofo"), none: "不使用 AI")
                profilePicker("字根表（預設）", selection: model.imeBinding("cin"), none: "不使用 AI")
                ForEach(model.settings.cinTables, id: \.id) { table in
                    profilePicker(table.name, selection: model.imeBinding("cin:\(table.id)"),
                                  none: "同字根表（預設）")
                }
            }
            Section("App 覆寫（bundle id → profile，優先於上面）") {
                ForEach(model.settings.apps.indices, id: \.self) { i in
                    HStack {
                        TextField("bundle id", text: app(i, \.key))
                        profilePicker("", selection: app(i, \.profile), none: nil)
                        Button("－") {
                            if i < model.settings.apps.count { model.settings.apps.remove(at: i) }
                        }
                    }
                }
                Button("新增 App 覆寫") {
                    model.settings.apps.append(AppBinding(key: "", profile: model.drafts.first?.id.uuidString ?? ""))
                }
                .disabled(model.drafts.isEmpty)
            }
        }
    }

    /// 加上範圍檢查：刪除一列後舊的列可能再算一次，直接用 `$model.settings.apps[i]` 會越界。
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

private struct PrivacyPage: View {
    @ObservedObject var model: SettingsModel
    /// 學習紀錄筆數與統計：打開頁面與清除後重讀。
    @State private var stats: LearningStats?

    var body: some View {
        let privacy = $model.settings.privacy
        Form {
            TextField("上下文保留秒數", value: privacy.contextTtlSecs, format: .number)
            TextField("每個 App 保留字數", value: privacy.contextMaxChars, format: .number)
            Toggle("允許雲端 profile", isOn: privacy.allowCloud)
            Section("不記錄上下文、不觸發 AI 的 App（每行一個 bundle id）") {
                TextEditor(text: lines(privacy.appBlocklist)).frame(height: 80)
            }
            Section("不可使用雲端 profile 的 App（每行一個 bundle id）") {
                TextEditor(text: lines(privacy.cloudDisabledApps)).frame(height: 80)
            }
            Section("學習") {
                Toggle("從選取與自行輸入的內容學習", isOn: privacy.learning)
                Toggle("學習紀錄也送給雲端 profile", isOn: privacy.learningToCloud)
                TextField("保留天數", value: privacy.learningRetentionDays, format: .number)
                TextField("筆數上限", value: privacy.learningMaxEntries, format: .number)
                // 立即清除，不等「儲存」。
                Button("清除學習紀錄（目前 \(stats?.entries ?? 0) 筆）") {
                    confirmClearLearning()
                    stats = learningStats(configPath: Sessions.configPath)
                }
            }
            if let s = stats {
                Section("學習統計（從上次清除起累計）") {
                    Text("學習紀錄 \(s.entries) 筆：選取 \(s.recordedAccepted) 次、自行輸入 \(s.recordedTyped) 次、略過 \(s.recordedRejected) 次")
                    Text("本機候選：出現 \(s.localShown) 次、採用 \(s.localAdopted) 次（採用率 \(rate(s.localAdopted, s.localShown))）")
                    Text("AI 建議：出現 \(s.aiShown) 次、採用 \(s.aiAdopted) 次（採用率 \(rate(s.aiAdopted, s.aiShown))）")
                }
            }
        }
        .onAppear { stats = learningStats(configPath: Sessions.configPath) }
    }

    /// 採用率百分比；出現 0 次時顯示「—」。
    private func rate(_ adopted: UInt64, _ shown: UInt64) -> String {
        shown == 0 ? "—" : "\(adopted * 100 / shown)%"
    }

    private func lines(_ list: Binding<[String]>) -> Binding<String> {
        Binding(get: { list.wrappedValue.joined(separator: "\n") },
                set: { list.wrappedValue = $0.components(separatedBy: "\n") })
    }
}
