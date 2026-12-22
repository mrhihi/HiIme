//! Claude（Messages API，raw HTTP；Rust 沒有官方 SDK）。
//!
//! - 使用 API 版本 `2026-10-21`：這個版本不接受 `temperature`，所以 profile 的溫度不送出。
//! - 新模型的 thinking 無法關閉，回應可能先有 `thinking` block，只取 `type == "text"` 的內容。
//! - 不能用 assistant prefill 逼出 JSON，格式靠 system prompt 要求，解析再容錯。

use serde_json::{Value, json};

use super::{
    AiError, AiProvider, BoxFuture, CompletionRequest, CorrectionRequest, Suggestion,
    correction_prompt, parse_candidates, parse_fixes, system_prompt, user_prompt,
};
use crate::config::AiProfile;
use crate::engine::Fix;

const DEFAULT_ENDPOINT: &str = "https://api.anthropic.com";
const API_VERSION: &str = "2026-10-21";
const DEFAULT_KEY_ENV: &str = "ANTHROPIC_API_KEY";

pub struct Claude {
    client: reqwest::Client,
    url: String,
    api_key: String,
    model: String,
    max_tokens: u32,
    effort: Option<String>,
}

impl Claude {
    /// API key 取自 `api_key_keychain` 指定的 Keychain 項目；沒設定時取自 `api_key_env`
    /// 指定的環境變數（預設 `ANTHROPIC_API_KEY`）。
    pub fn new(profile: &AiProfile) -> Result<Self, AiError> {
        let api_key = match &profile.api_key_keychain {
            Some(service) => keychain_password(service)?,
            None => {
                let env = profile.api_key_env.as_deref().unwrap_or(DEFAULT_KEY_ENV);
                std::env::var(env)
                    .ok()
                    .filter(|k| !k.is_empty())
                    .ok_or_else(|| AiError::Config(format!("環境變數 {env} 沒有 API key")))?
            }
        };
        let endpoint = profile.endpoint.as_deref().unwrap_or(DEFAULT_ENDPOINT);
        Ok(Self {
            client: reqwest::Client::new(),
            url: format!("{}/v1/messages", endpoint.trim_end_matches('/')),
            api_key,
            model: profile.model.clone(),
            max_tokens: profile.max_tokens,
            effort: profile.effort.clone(),
        })
    }

    fn body(&self, req: &CompletionRequest) -> Value {
        self.body_for(system_prompt(req.n, req.length), user_prompt(req))
    }

    fn body_for(&self, system: String, user: String) -> Value {
        let mut body = json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "system": system,
            "messages": [{ "role": "user", "content": user }],
        });
        if let Some(effort) = &self.effort {
            body["output_config"] = json!({ "effort": effort });
        }
        body
    }

    /// 送出請求，回傳 HTTP 狀態與回應內容。
    fn send(&self, body: Value) -> BoxFuture<Result<(u16, String), AiError>> {
        let request = self
            .client
            .post(&self.url)
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .json(&body);
        let url = self.url.clone();
        Box::pin(async move {
            let resp = request
                .send()
                .await
                .map_err(|e| AiError::Http(format!("{url}：{e}")))?;
            let status = resp.status();
            let text = resp
                .text()
                .await
                .map_err(|e| AiError::Http(e.to_string()))?;
            Ok((status.as_u16(), text))
        })
    }
}

impl AiProvider for Claude {
    fn complete(&self, req: CompletionRequest) -> BoxFuture<Result<Vec<Suggestion>, AiError>> {
        let sent = self.send(self.body(&req));
        Box::pin(async move {
            let (status, text) = sent.await?;
            parse_response(status, &text, &req)
        })
    }

    fn correct(&self, req: CorrectionRequest) -> BoxFuture<Result<Vec<Fix>, AiError>> {
        let (system, user) = correction_prompt(&req);
        let sent = self.send(self.body_for(system, user));
        Box::pin(async move {
            let (status, text) = sent.await?;
            Ok(parse_fixes(&response_text(status, &text)?, &req.slots))
        })
    }
}

/// 解析 Messages API 回應成續寫。
fn parse_response(
    status: u16,
    body: &str,
    req: &CompletionRequest,
) -> Result<Vec<Suggestion>, AiError> {
    Ok(parse_candidates(
        &response_text(status, body)?,
        &format!("{}{}", req.context, req.preedit),
        &req.preedit,
    ))
}

/// Messages API 回應中模型輸出的文字：錯誤讀 `error.message`；拒答（`stop_reason == "refusal"`）
/// 視為錯誤；成功時串起所有 text block。
fn response_text(status: u16, body: &str) -> Result<String, AiError> {
    let v: Value =
        serde_json::from_str(body).map_err(|_| AiError::Parse(format!("HTTP {status}：{body}")))?;
    if v["type"] == "error" || !(200..300).contains(&status) {
        let msg = v["error"]["message"].as_str().unwrap_or(body);
        return Err(AiError::Api(format!("HTTP {status}：{msg}")));
    }
    if v["stop_reason"] == "refusal" {
        return Err(AiError::Api("模型拒絕回答（refusal）".into()));
    }
    let text: String = v["content"]
        .as_array()
        .ok_or_else(|| AiError::Parse("缺少 content 欄位".into()))?
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect();
    if text.is_empty() && v["stop_reason"] == "max_tokens" {
        return Err(AiError::Api(
            "max_tokens 用完但沒有任何輸出（可能被 thinking 用掉），請調高 profile 的 max_tokens"
                .into(),
        ));
    }
    Ok(text)
}

/// Keychain 一般密碼項目的帳號名稱（服務名稱由設定指定）。
const KEYCHAIN_ACCOUNT: &str = "hiime";

/// 讀過的 Keychain key（服務名稱 → key）。
#[cfg(target_os = "macos")]
static KEYCHAIN_CACHE: std::sync::Mutex<Option<std::collections::HashMap<String, String>>> =
    std::sync::Mutex::new(None);

/// 清掉行程內的 Keychain key 快取；設定視窗改了 key 之後呼叫，下次建立 provider 時重讀。
pub fn clear_keychain_cache() {
    #[cfg(target_os = "macos")]
    KEYCHAIN_CACHE.lock().unwrap().take();
}

/// 讀取 macOS Keychain 的一般密碼。第一次讀取時系統可能跳出授權視窗，呼叫端會等到使用者回應。
/// 讀到的 key 在行程內快取（只快取成功結果）：切換 App、暫停／恢復 AI 都會重建 provider，
/// 不快取的話每次都在主執行緒重讀 Keychain，可能反覆跳出授權視窗。
#[cfg(target_os = "macos")]
fn keychain_password(service: &str) -> Result<String, AiError> {
    if let Some(key) = KEYCHAIN_CACHE
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|c| c.get(service))
    {
        return Ok(key.clone());
    }
    let bytes = security_framework::passwords::get_generic_password(service, KEYCHAIN_ACCOUNT)
        .map_err(|e| AiError::Config(format!("無法從 Keychain 讀取「{service}」：{e}")))?;
    let key = String::from_utf8(bytes)
        .ok()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .ok_or_else(|| AiError::Config(format!("Keychain「{service}」的 API key 是空的")))?;
    KEYCHAIN_CACHE
        .lock()
        .unwrap()
        .get_or_insert_default()
        .insert(service.to_string(), key.clone());
    Ok(key)
}

#[cfg(not(target_os = "macos"))]
fn keychain_password(service: &str) -> Result<String, AiError> {
    Err(AiError::Config(format!(
        "api_key_keychain（{service}）只支援 macOS"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn parses_text_blocks_after_thinking() {
        let body = r#"{"id":"msg_01","type":"message","role":"assistant","model":"claude-opus-5-5",
            "content":[{"type":"thinking","thinking":"","signature":"abc"},
                       {"type":"text","text":"[\"去公園散步\", \"出去玩\"]"}],
            "stop_reason":"end_turn","stop_details":null,
            "usage":{"input_tokens":50,"output_tokens":20}}"#;
        let r = parse_response(200, body, &CompletionRequest::default()).unwrap();
        assert_eq!(
            r,
            vec![Suggestion::new("去公園散步"), Suggestion::new("出去玩")]
        );
    }

    #[test]
    fn truncated_output_is_tolerated() {
        let body = r#"{"type":"message","content":[{"type":"text","text":"[\n\"去公園散步\",\n\"出"}],
            "stop_reason":"max_tokens"}"#;
        let r = parse_response(200, body, &CompletionRequest::default()).unwrap();
        assert_eq!(
            r,
            vec![Suggestion::new("去公園散步"), Suggestion::new("出")]
        );
    }

    #[test]
    fn max_tokens_without_text_is_error() {
        let body = r#"{"type":"message","content":[{"type":"thinking","thinking":"","signature":"s"}],
            "stop_reason":"max_tokens"}"#;
        assert!(matches!(
            parse_response(200, body, &CompletionRequest::default()),
            Err(AiError::Api(m)) if m.contains("max_tokens")
        ));
    }

    #[test]
    fn reports_api_error() {
        let body = r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#;
        assert_eq!(
            parse_response(401, body, &CompletionRequest::default()),
            Err(AiError::Api("HTTP 401：invalid x-api-key".into()))
        );
    }

    #[test]
    fn refusal_is_error() {
        let body = r#"{"type":"message","content":[],"stop_reason":"refusal",
            "stop_details":{"type":"refusal","category":null,"explanation":null}}"#;
        assert!(matches!(
            parse_response(200, body, &CompletionRequest::default()),
            Err(AiError::Api(_))
        ));
    }

    #[test]
    fn body_omits_temperature_and_sets_effort() {
        let toml = r#"
[profiles.c]
provider = "claude"
model = "claude-opus-5-5"
api_key_env = "HIIME_TEST_UNUSED"
effort = "low"
"#;
        let profile = Config::parse(toml).unwrap().profiles.remove("c").unwrap();
        // 不經環境變數，直接組出 provider 來檢查請求內容。
        let c = Claude {
            client: reqwest::Client::new(),
            url: String::new(),
            api_key: "k".into(),
            model: profile.model.clone(),
            max_tokens: profile.max_tokens,
            effort: profile.effort.clone(),
        };
        let body = c.body(&CompletionRequest {
            background: String::new(),
            context: "今天".into(),
            preedit: String::new(),
            n: 3,
            length: profile.length,
            examples: Vec::new(),
            vocab: Vec::new(),
        });
        assert!(body.get("temperature").is_none());
        assert_eq!(body["output_config"]["effort"], "low");
        assert_eq!(body["model"], "claude-opus-5-5");
    }

    #[test]
    fn missing_api_key_is_config_error() {
        let toml = r#"
[profiles.c]
provider = "claude"
model = "claude-opus-5-5"
api_key_env = "HIIME_TEST_SURELY_UNSET_KEY"
"#;
        let profile = Config::parse(toml).unwrap().profiles.remove("c").unwrap();
        assert!(matches!(Claude::new(&profile), Err(AiError::Config(_))));
    }

    #[test]
    fn missing_keychain_item_is_config_error() {
        let toml = r#"
[profiles.c]
provider = "claude"
model = "claude-opus-5-5"
api_key_keychain = "HiIme test surely missing item"
"#;
        let profile = Config::parse(toml).unwrap().profiles.remove("c").unwrap();
        assert!(matches!(Claude::new(&profile), Err(AiError::Config(_))));
    }
}
