// HiIme 輸入法行程進入點：建立 IMKServer 後進入事件迴圈。
// IMKServer 依 Info.plist 的 InputMethodServerControllerClass 為每個 client 建立 InputController。

import Cocoa
import InputMethodKit

guard let connectionName = Bundle.main.object(forInfoDictionaryKey: "InputMethodConnectionName") as? String,
      let server = IMKServer(name: connectionName, bundleIdentifier: Bundle.main.bundleIdentifier)
else {
    NSLog("HiIme：無法建立 IMKServer")
    exit(1)
}

// server 是頂層常數，整個行程期間都存在。
_ = server
NSApplication.shared.run()
