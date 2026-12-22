// Apple 內建模型（Foundation Models 的裝置上模型）：實作核心的 HostLanguageModel。
// prompt 組法與回應解析在 Rust，這裡只把指示與使用者訊息交給模型、回傳原始文字。
// FoundationModels 以 weak framework 連結（macOS 26 才有），只在 #available(macOS 26, *) 時使用。
// 不可以要求主執行緒：設定視窗的「測試」會在背景執行緒阻塞等待結果。

import Foundation
import FoundationModels

/// Apple 內建模型不能用的原因；可以用時為 nil。設定視窗用來決定選項是否變灰。
func appleModelUnavailableReason() -> String? {
    guard #available(macOS 26, *) else { return "需要 macOS 26 以上" }
    return AppleFMProvider.unavailableReason()
}

@available(macOS 26, *)
final class AppleFMProvider: HostLanguageModel {
    static func unavailableReason() -> String? {
        switch SystemLanguageModel.default.availability {
        case .available:
            return nil
        case .unavailable(.deviceNotEligible):
            return "這台 Mac 不支援 Apple Intelligence"
        case .unavailable(.appleIntelligenceNotEnabled):
            return "Apple Intelligence 尚未開啟（系統設定 → Apple Intelligence 與 Siri）"
        case .unavailable(.modelNotReady):
            return "Apple 內建模型還沒準備好（可能正在下載），請稍後再試"
        case .unavailable:
            return "Apple 內建模型目前無法使用"
        }
    }

    /// 每次請求開新的 session，不保留對話紀錄。錯誤只讓這次沒有 AI 的結果，不影響打字。
    func respond(instructions: String, prompt: String, temperature: Float, maxTokens: UInt32) async throws -> String {
        if let reason = Self.unavailableReason() {
            throw HostModelError.Failed(message: reason)
        }
        let session = LanguageModelSession(instructions: instructions)
        let options = GenerationOptions(temperature: Double(temperature), maximumResponseTokens: Int(maxTokens))
        do {
            return try await session.respond(to: prompt, options: options).content
        } catch {
            throw HostModelError.Failed(message: Self.message(error))
        }
    }

    private static func message(_ error: Error) -> String {
        // macOS 27 起丟的是 LanguageModelError，macOS 26 是 GenerationError。
        if #available(macOS 27, *), let error = error as? LanguageModelError {
            switch error {
            case .guardrailViolation:
                return "內容被 Apple 內建模型的安全機制擋下"
            case .unsupportedLanguageOrLocale:
                return "Apple 內建模型不支援目前的語言"
            case .contextSizeExceeded:
                return "輸入太長，超過 Apple 內建模型的上限"
            case .rateLimited:
                return "Apple 內建模型忙碌中，請稍後再試"
            case .refusal:
                return "Apple 內建模型拒絕回答"
            default:
                break
            }
        } else if let error = error as? LanguageModelSession.GenerationError {
            switch error {
            case .guardrailViolation:
                return "內容被 Apple 內建模型的安全機制擋下"
            case .unsupportedLanguageOrLocale:
                return "Apple 內建模型不支援目前的語言"
            case .exceededContextWindowSize:
                return "輸入太長，超過 Apple 內建模型的上限"
            case .assetsUnavailable:
                return "Apple 內建模型目前無法使用（模型資源不可用）"
            case .rateLimited, .concurrentRequests:
                return "Apple 內建模型忙碌中，請稍後再試"
            case .refusal:
                return "Apple 內建模型拒絕回答"
            default:
                break
            }
        }
        let description = (error as? LocalizedError)?.errorDescription ?? "\(error)"
        return "Apple 內建模型發生錯誤：\(description)"
    }
}
