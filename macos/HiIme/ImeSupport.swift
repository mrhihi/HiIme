// 輸入法行程的小工具：把前景交還原本的 App、提示、選字根表、清除學習紀錄、打開設定 App，
// 以及設定 App 透過私有通道請輸入法做的事（ControlBridge）。
// 只在主執行緒使用（ControlBridge 的方法例外，見該處）。

import Cocoa
import UniformTypeIdentifiers

/// 輸入法行程是 LSBackgroundOnly（activation policy 為 prohibited），要先改成 accessory
/// 才能把提示或檔案面板帶到前景並取得焦點；accessory 不會出現在 Dock。
func bringHiImeToFront() {
    if let front = NSWorkspace.shared.frontmostApplication, front != .current {
        previousApp = front
    }
    NSApp.setActivationPolicy(.accessory)
    NSApp.activate(ignoringOtherApps: true)
}

/// 叫出 HiIme 視窗前在前景的 App。
private var previousApp: NSRunningApplication?

/// 面板或提示關掉後把前景交還原本的 App，否則接著打的字送不到那個 App。
/// 不用 NSApp.hide：它會連候選窗一起藏起來。
func returnToPreviousApp() {
    guard let app = previousApp else { return }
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

/// 問過使用者後清除學習紀錄（所有輸入模式共用，立即存檔），再丟掉進行中的回合並收起清單。
func confirmClearLearning() {
    bringHiImeToFront()
    let alert = NSAlert()
    alert.messageText = "清除學習紀錄？"
    alert.informativeText = "從選取與自行輸入的內容學到的紀錄（含常修正的錯字）會全部刪除，無法復原。"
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
    discardLearning()
}

/// 學習紀錄清除後丟掉各 session 進行中的回合並收起清單（可能有清除前學到的詞），
/// 否則回合結束時會把清除前的內容寫回去。
func discardLearning() {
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

// MARK: 設定 App

enum SettingsApp {
    /// 包在輸入法 bundle 裡的設定 App。
    static var url: URL {
        Bundle.main.bundleURL.appendingPathComponent("Contents/Applications/HiImeSettings.app")
    }

    static var isRunning: Bool {
        !NSRunningApplication.runningApplications(withBundleIdentifier: settingsBundleId).isEmpty
    }

    /// 打開設定 App；已經開著就帶到前面。
    static func open() {
        let config = NSWorkspace.OpenConfiguration()
        config.activates = true
        NSWorkspace.shared.openApplication(at: url, configuration: config) { _, error in
            if let error {
                DispatchQueue.main.async { showAlert("無法打開偏好設定：\(error.localizedDescription)") }
            }
        }
    }
}

/// 設定 App 透過私有通道（見核心 control 模組）請輸入法做的事。在通道的執行緒上被呼叫，
/// Sessions 只能在主執行緒動，所以都轉到主執行緒同步執行；主執行緒不會等通道，不會死鎖。
final class ControlBridge: ControlHandler {
    func reload() -> String? {
        DispatchQueue.main.sync { Sessions.reloadAll() }
    }

    func learningCleared() {
        DispatchQueue.main.sync { discardLearning() }
    }

    func saveApiKey(service: String, key: String) -> String? {
        do {
            try Keychain.save(service: service, key: key)
            return nil
        } catch {
            return errorMessage(error)
        }
    }

    /// 輸入法啟動時呼叫一次；開不了通道只記錄，打字照常（設定 App 存檔後要重新登入才會套用）。
    static func start() {
        do {
            try startControlServer(configPath: Sessions.configPath, handler: ControlBridge())
        } catch {
            NSLog("HiIme：\(errorMessage(error))")
        }
    }
}
