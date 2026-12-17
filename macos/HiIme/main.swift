// HiIme 輸入法行程進入點：建立 IMKServer 後進入事件迴圈。
// IMKServer 依 Info.plist 的 InputMethodServerControllerClass 為每個 client 建立 InputController。

import Cocoa
import InputMethodKit

// Apple 內建模型要在建立任何 session 之前註冊，session 建立 AI provider 時才找得到。
if #available(macOS 26, *) {
    registerHostProvider(model: AppleFMProvider())
}

guard let connectionName = Bundle.main.object(forInfoDictionaryKey: "InputMethodConnectionName") as? String,
      let server = IMKServer(name: connectionName, bundleIdentifier: Bundle.main.bundleIdentifier)
else {
    NSLog("HiIme：無法建立 IMKServer")
    exit(1)
}

// 設定 App（另一個行程）透過這個通道請輸入法套用設定、清除學習紀錄等。
ControlBridge.start()

// server 是頂層常數，整個行程期間都存在。
_ = server
NSApplication.shared.run()
