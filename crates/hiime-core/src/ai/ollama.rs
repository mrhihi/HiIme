//! Ollama 本機模型（`POST /api/generate`，非 streaming）。關聯字詞與錯字修正共用同一套請求，只換 prompt。

use serde_json::{Value, json};

use super::{
    AiError, AiProvider, BoxFuture, CORRECTION_TEMPERATURE, CompletionRequest, CorrectionRequest,
    correction_prompt, parse_candidates, parse_fixes, parse_segments, segment_prompt,
    system_prompt, user_prompt,
};
use crate::config::AiProfile;
use crate::engine::Fix;

const DEFAULT_ENDPOINT: &str = "http://localhost:11434";

pub struct Ollama {
    client: reqwest::Client,
    url: String,
    model: String,
    temperature: f32,
    max_tokens: u32,
}

impl Ollama {
    pub fn new(profile: &AiProfile) -> Self {
        let endpoint = profile.endpoint.as_deref().unwrap_or(DEFAULT_ENDPOINT);
        Self {
            client: reqwest::Client::new(),
            url: format!("{}/api/generate", endpoint.trim_end_matches('/')),
            model: profile.model.clone(),
            temperature: profile.temperature,
            max_tokens: profile.max_tokens,
        }
    }
}

impl Ollama {
    /// `think: false`：會先「思考」的模型（例如 gemma4、qwen3）不關掉的話，思考就用掉整個
    /// `num_predict`、花上數十秒，`response` 還是空的。不支援思考的模型接受 `false`，不會報錯。
    fn request_body(&self, req: &CompletionRequest) -> Value {
        self.body(system_prompt(req.n), user_prompt(req), self.temperature)
    }

    fn body(&self, system: String, prompt: String, temperature: f32) -> Value {
        json!({
            "model": self.model,
            "system": system,
            "prompt": prompt,
            "stream": false,
            "think": false,
            "options": { "temperature": temperature, "num_predict": self.max_tokens },
        })
    }

    /// 送出請求，回傳 HTTP 狀態與回應內容。在 future 內才送出，呼叫端不需要在 tokio runtime 中。
    fn send(&self, body: Value) -> BoxFuture<Result<(u16, String), AiError>> {
        let request = self.client.post(&self.url).json(&body);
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

impl AiProvider for Ollama {
    fn complete(&self, req: CompletionRequest) -> BoxFuture<Result<Vec<String>, AiError>> {
        let sent = self.send(self.request_body(&req));
        Box::pin(async move {
            let (status, text) = sent.await?;
            parse_response(status, &text)
        })
    }

    fn correct(&self, req: CorrectionRequest) -> BoxFuture<Result<Vec<Fix>, AiError>> {
        let (system, prompt) = correction_prompt(&req);
        let sent = self.send(self.body(system, prompt, CORRECTION_TEMPERATURE));
        Box::pin(async move {
            let (status, text) = sent.await?;
            Ok(parse_fixes(
                &response_text(status, &text)?,
                &req.composed,
                &req.slots,
            ))
        })
    }

    fn segment(&self, sentence: String) -> BoxFuture<Result<Vec<String>, AiError>> {
        let (system, user) = segment_prompt(&sentence);
        let sent = self.send(self.body(system, user, CORRECTION_TEMPERATURE));
        Box::pin(async move {
            let (status, text) = sent.await?;
            parse_segments(&response_text(status, &text)?, &sentence)
        })
    }
}

/// 解析 `/api/generate` 回應成模型列的詞。
fn parse_response(status: u16, body: &str) -> Result<Vec<String>, AiError> {
    Ok(parse_candidates(&response_text(status, body)?))
}

/// `/api/generate` 回應中模型輸出的文字：成功時讀 `response`，失敗時讀 `error`。
fn response_text(status: u16, body: &str) -> Result<String, AiError> {
    let v: Value =
        serde_json::from_str(body).map_err(|_| AiError::Parse(format!("HTTP {status}：{body}")))?;
    if let Some(err) = v["error"].as_str() {
        return Err(AiError::Api(format!("HTTP {status}：{err}")));
    }
    if !(200..300).contains(&status) {
        return Err(AiError::Api(format!("HTTP {status}：{body}")));
    }
    v["response"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| AiError::Parse("缺少 response 欄位".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderKind;

    #[test]
    fn request_turns_off_thinking() {
        let profile: AiProfile =
            toml::from_str("provider = \"ollama\"\nmodel = \"gemma4:12b\"").unwrap();
        assert_eq!(profile.provider, ProviderKind::Ollama);
        let req = CompletionRequest {
            background: String::new(),
            context: "今天".into(),
            preedit: String::new(),
            n: 3,
            examples: Vec::new(),
        };
        let body = Ollama::new(&profile).request_body(&req);
        assert_eq!(body["think"], Value::Bool(false));
        assert_eq!(body["model"], "gemma4:12b");
    }

    #[test]
    fn parses_success() {
        let body = r#"{"model":"qwen2.5:3b","created_at":"2026-12-16T08:00:00Z",
            "response":"[\"去公園散步\",\"出去玩\"]","done":true,"done_reason":"stop"}"#;
        let r = parse_response(200, body).unwrap();
        assert_eq!(r, vec!["去公園散步".to_string(), "出去玩".to_string()]);
    }

    #[test]
    fn reports_api_error() {
        let body = r#"{"error":"model 'qwen2.5:3b' not found"}"#;
        assert_eq!(
            parse_response(404, body),
            Err(AiError::Api(
                "HTTP 404：model 'qwen2.5:3b' not found".into()
            ))
        );
    }

    #[test]
    fn reports_unparsable_body() {
        assert!(matches!(
            parse_response(502, "Bad Gateway"),
            Err(AiError::Parse(_))
        ));
    }
}
