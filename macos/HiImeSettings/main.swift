// HiIme 設定 App 進入點。放在 HiIme.app/Contents/Applications/ 裡，由輸入法選單的「偏好設定…」打開。
// 同一時間只開一個；關掉視窗就結束。

import Cocoa
import SwiftUI
import UniformTypeIdentifiers

/// 開檔案面板選 .cin，選好後把路徑交給 `done`。
func chooseCinTable(_ done: @escaping (String) -> Void) {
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
    }
}

func showAlert(_ message: String) {
    let alert = NSAlert()
    alert.messageText = "HiIme"
    alert.informativeText = message
    alert.runModal()
}

/// 問過使用者後請輸入法清除學習紀錄；回傳是否清除了。
func confirmClearLearning() -> Bool {
    let alert = NSAlert()
    alert.messageText = "清除學習紀錄？"
    alert.informativeText = "從選取與自行輸入的內容學到的紀錄（含常修正的錯字）會全部刪除，無法復原。"
    alert.addButton(withTitle: "清除")
    alert.addButton(withTitle: "取消")
    guard alert.runModal() == .alertFirstButtonReturn else { return false }
    do {
        try remoteClearLearning(configPath: hiimeConfigPath)
        return true
    } catch {
        showAlert(errorMessage(error))
        return false
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    private var window: NSWindow?

    func applicationDidFinishLaunching(_ notification: Notification) {
        NSApp.mainMenu = makeMainMenu()
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 960, height: 700),
                              styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView],
                              backing: .buffered, defer: false)
        let model = SettingsModel { [weak window] in window?.close() }
        window.title = "HiIme 偏好設定"
        window.isReleasedWhenClosed = false
        window.contentView = NSHostingView(rootView: SettingsView(model: model))
        window.center()
        // 記住使用者調整過的大小與位置；第一次用上面的預設大小。
        window.setFrameAutosaveName("HiImeSettings")
        window.makeKeyAndOrderFront(nil)
        // 不要一打開就選取第一個欄位。
        DispatchQueue.main.async { window.makeFirstResponder(nil) }
        self.window = window
        NSApp.activate(ignoringOtherApps: true)
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        true
    }

    /// 已經開著又被打開時帶到前面。
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        window?.makeKeyAndOrderFront(nil)
        return true
    }

    /// 沒有 nib，自己建選單：⌘C／⌘V／⌘Z 等編輯快捷鍵要有選單項目才會作用（貼上 API key 會用到）。
    private func makeMainMenu() -> NSMenu {
        let main = NSMenu()
        let appItem = NSMenuItem()
        let appMenu = NSMenu()
        appMenu.addItem(withTitle: "結束 HiIme 偏好設定", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu
        main.addItem(appItem)

        let editItem = NSMenuItem()
        let edit = NSMenu(title: "編輯")
        edit.addItem(withTitle: "還原", action: Selector(("undo:")), keyEquivalent: "z")
        edit.addItem(withTitle: "重做", action: Selector(("redo:")), keyEquivalent: "Z")
        edit.addItem(.separator())
        edit.addItem(withTitle: "剪下", action: #selector(NSText.cut(_:)), keyEquivalent: "x")
        edit.addItem(withTitle: "拷貝", action: #selector(NSText.copy(_:)), keyEquivalent: "c")
        edit.addItem(withTitle: "貼上", action: #selector(NSText.paste(_:)), keyEquivalent: "v")
        edit.addItem(withTitle: "全選", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a")
        editItem.submenu = edit
        main.addItem(editItem)

        let windowItem = NSMenuItem()
        let windowMenu = NSMenu(title: "視窗")
        windowMenu.addItem(withTitle: "關閉", action: #selector(NSWindow.performClose(_:)), keyEquivalent: "w")
        windowMenu.addItem(withTitle: "縮到最小", action: #selector(NSWindow.performMiniaturize(_:)), keyEquivalent: "m")
        windowItem.submenu = windowMenu
        main.addItem(windowItem)
        return main
    }
}

// 已經有一個在執行就帶到前面，自己結束。
let others = NSRunningApplication.runningApplications(withBundleIdentifier: settingsBundleId)
    .filter { $0 != .current }
if let running = others.first {
    running.activate(options: [])
    exit(0)
}

let delegate = AppDelegate()
NSApplication.shared.delegate = delegate
NSApplication.shared.setActivationPolicy(.regular)
NSApplication.shared.run()
