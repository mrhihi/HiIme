// 輸入法與設定 App 共用的小工具：設定檔路徑、錯誤訊息、Keychain。

import Foundation
import Security

/// 設定檔路徑；檔案不存在時核心停用 AI，打字照常。
let hiimeConfigPath = FileManager.default.homeDirectoryForCurrentUser
    .appendingPathComponent("Library/Application Support/HiIme/config.toml").path

/// 設定 App 的 bundle id。不用輸入法 bundle id 當前綴，避免被系統當成輸入法自己的行程。
let settingsBundleId = "org.hiime.HiImeSettings"

/// 取出核心錯誤的訊息（產生的 errorDescription 會帶型別名稱，不適合直接顯示）。
func errorMessage(_ error: Error) -> String {
    switch error {
    case HiImeError.Load(let message), HiImeError.Settings(let message):
        return message
    default:
        return "\(error)"
    }
}

/// 核心以服務名稱 + 帳號 `hiime` 讀一般密碼（檔案型 login keychain），這裡寫同一個位置。
/// 不設 kSecUseDataProtectionKeychain，否則核心讀不到。
/// 寫入只在輸入法行程做（設定 App 透過通道請輸入法寫）；設定 App 只查有沒有，不讀內容，不會跳授權。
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
