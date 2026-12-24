//! Apple 內建模型（Foundation Models，裝置上的 `SystemLanguageModel`）。
//!
//! 模型只有 Swift API，所以由 macOS 外殼實作 [`HostModel`]，啟動時以 [`register`] 註冊進來
//! （macOS 26 以上才註冊）。prompt 組法與回應解析（關聯字詞、錯字修正）和其他 provider 共用，外殼只回傳原始文字。

use std::sync::{Arc, OnceLock};

use super::{
    AiError, AiProvider, BoxFuture, CORRECTION_TEMPERATURE, CompletionRequest, CorrectionRequest,
    correction_prompt, parse_candidates, parse_fixes, parse_segments, segment_prompt,
    system_prompt, user_prompt,
};
use crate::config::AiProfile;
use crate::engine::Fix;

/// 外殼提供的模型：給指示與使用者訊息，回傳模型輸出的原始文字。
pub trait HostModel: Send + Sync {
    fn respond(
        &self,
        instructions: String,
        prompt: String,
        temperature: f32,
        max_tokens: u32,
    ) -> BoxFuture<Result<String, AiError>>;
}

static HOST: OnceLock<Arc<dyn HostModel>> = OnceLock::new();

/// 註冊外殼的模型；只有第一次有效（外殼啟動時呼叫一次）。
pub fn register(model: Arc<dyn HostModel>) {
    let _ = HOST.set(model);
}

pub struct Apple {
    model: Arc<dyn HostModel>,
    temperature: f32,
    max_tokens: u32,
}

impl Apple {
    /// 外殼沒有註冊模型（macOS 26 以前，或不是 macOS）時回傳設定錯誤。
    pub fn new(profile: &AiProfile) -> Result<Self, AiError> {
        let model = HOST.get().cloned().ok_or_else(|| {
            AiError::Config(
                "此系統不支援 Apple 內建模型（需要 macOS 26 以上與 Apple Intelligence）".into(),
            )
        })?;
        Ok(Self::with_model(profile, model))
    }

    fn with_model(profile: &AiProfile, model: Arc<dyn HostModel>) -> Self {
        Self {
            model,
            temperature: profile.temperature,
            max_tokens: profile.max_tokens,
        }
    }
}

impl AiProvider for Apple {
    fn complete(&self, req: CompletionRequest) -> BoxFuture<Result<Vec<String>, AiError>> {
        let response = self.model.respond(
            system_prompt(req.n),
            user_prompt(&req),
            self.temperature,
            self.max_tokens,
        );
        Box::pin(async move {
            let text = response.await?;
            Ok(parse_candidates(&text))
        })
    }

    fn correct(&self, req: CorrectionRequest) -> BoxFuture<Result<Vec<Fix>, AiError>> {
        let (instructions, prompt) = correction_prompt(&req);
        let response = self.model.respond(
            instructions,
            prompt,
            CORRECTION_TEMPERATURE,
            self.max_tokens,
        );
        Box::pin(async move { Ok(parse_fixes(&response.await?, &req.composed, &req.slots)) })
    }

    fn segment(&self, sentence: String) -> BoxFuture<Result<Vec<String>, AiError>> {
        let (instructions, prompt) = segment_prompt(&sentence);
        let response = self.model.respond(
            instructions,
            prompt,
            CORRECTION_TEMPERATURE,
            self.max_tokens,
        );
        Box::pin(async move { parse_segments(&response.await?, &sentence) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderKind;
    use std::sync::Mutex;

    /// 收到的（指示, 使用者訊息, temperature, max_tokens）。
    type Calls = Arc<Mutex<Vec<(String, String, f32, u32)>>>;

    /// 記錄收到的參數，回傳固定文字。
    struct MockHost {
        reply: Result<String, AiError>,
        calls: Calls,
    }

    impl HostModel for MockHost {
        fn respond(
            &self,
            instructions: String,
            prompt: String,
            temperature: f32,
            max_tokens: u32,
        ) -> BoxFuture<Result<String, AiError>> {
            self.calls
                .lock()
                .unwrap()
                .push((instructions, prompt, temperature, max_tokens));
            let reply = self.reply.clone();
            Box::pin(async move { reply })
        }
    }

    fn profile() -> AiProfile {
        let p: AiProfile =
            toml::from_str("provider = \"apple\"\ntemperature = 0.5\nmax_tokens = 64").unwrap();
        assert_eq!(p.provider, ProviderKind::Apple);
        p
    }

    fn request() -> CompletionRequest {
        CompletionRequest {
            background: String::new(),
            context: "今天天氣很好，".into(),
            preedit: "我們".into(),
            n: 3,
            examples: Vec::new(),
        }
    }

    #[tokio::test]
    async fn sends_shared_prompts_and_parses_reply() {
        let calls = Calls::default();
        let host = MockHost {
            reply: Ok("```json\n[\"去公園\", \"出去玩\"]\n```".into()),
            calls: Arc::clone(&calls),
        };
        let apple = Apple::with_model(&profile(), Arc::new(host));
        let r = apple.complete(request()).await.unwrap();
        assert_eq!(r, ["去公園", "出去玩"]);
        let calls = calls.lock().unwrap();
        let (instructions, prompt, temperature, max_tokens) = &calls[0];
        assert_eq!(instructions, &system_prompt(3));
        assert_eq!(prompt, &user_prompt(&request()));
        assert_eq!((*temperature, *max_tokens), (0.5, 64));
    }

    #[tokio::test]
    async fn passes_host_error_through() {
        let host = MockHost {
            reply: Err(AiError::Api("Apple Intelligence 尚未開啟".into())),
            calls: Arc::default(),
        };
        let apple = Apple::with_model(&profile(), Arc::new(host));
        assert_eq!(
            apple.complete(request()).await,
            Err(AiError::Api("Apple Intelligence 尚未開啟".into()))
        );
    }
}
