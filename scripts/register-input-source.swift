// 請系統重新讀取輸入法 bundle 的登錄資料（模式清單、名稱、圖示），不必登出再登入。
// 只登錄、不啟用：使用者的輸入法清單不變。
// 用法：swift scripts/register-input-source.swift <HiIme.app 路徑>

import Carbon
import Foundation

let args = CommandLine.arguments
guard args.count == 2 else {
    FileHandle.standardError.write("用法：register-input-source.swift <HiIme.app 路徑>\n".data(using: .utf8)!)
    exit(2)
}

let url = URL(fileURLWithPath: args[1]) as CFURL
let status = TISRegisterInputSource(url)
guard status == noErr else {
    FileHandle.standardError.write("TISRegisterInputSource 失敗：\(status)\n".data(using: .utf8)!)
    exit(1)
}
