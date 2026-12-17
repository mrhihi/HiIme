//! AI 續寫：provider 介面、prompt 與回應解析、分段、排序、排程。
//!
//! 設計文件中的 `transform`（翻譯、改寫）與 streaming 不在 MVP 範圍，這裡只做續寫。

pub mod apple;
pub mod claude;
pub mod ollama;
pub mod rank;
pub mod scheduler;
pub mod segment;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::config::{AiProfile, LengthPref, ProviderKind};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// 一次續寫請求。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompletionRequest {
    /// 上下文快取中最近送出的文字。
    pub context: String,
    /// 目前組字中的文字。
    pub preedit: String,
    /// 要幾個不同的續寫。
    pub n: usize,
    pub length: LengthPref,
    /// 學習紀錄中類似情境的寫法 `(已輸入的結尾, 接下去的內容)`，最多 [`MAX_EXAMPLES`] 筆；
    /// 雲端 profile 只有 `privacy.learning_to_cloud` 開啟時才帶。
    pub examples: Vec<(String, String)>,
}

/// [`CompletionRequest::examples`] 的筆數上限。
pub const MAX_EXAMPLES: usize = 5;

/// 模型給的一個續寫。
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub text: String,
    /// 每一段的信心（0..=1），順序對應 [`segment::segment`]`(text)` 的分段；provider 不支援時為 `None`。
    pub confidence: Option<Vec<f32>>,
}

impl Suggestion {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            confidence: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AiError {
    /// 連線失敗等傳輸錯誤。
    Http(String),
    /// 服務端回傳錯誤。
    Api(String),
    /// 回應格式無法解析。
    Parse(String),
    /// 設定不完整（例如缺 API key）。
    Config(String),
    Timeout,
}

impl std::fmt::Display for AiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AiError::Http(m) => write!(f, "連線失敗：{m}"),
            AiError::Api(m) => write!(f, "AI 服務回傳錯誤：{m}"),
            AiError::Parse(m) => write!(f, "無法解析 AI 回應：{m}"),
            AiError::Config(m) => write!(f, "設定錯誤：{m}"),
            AiError::Timeout => write!(f, "AI 請求逾時"),
        }
    }
}

impl std::error::Error for AiError {}

/// AI 後端。`complete` 回傳的 future 不借用 `self`，可以直接交給 tokio 執行。
pub trait AiProvider: Send + Sync {
    fn complete(&self, req: CompletionRequest) -> BoxFuture<Result<Vec<Suggestion>, AiError>>;
}

/// 依 profile 建立 provider。Apple 以外的 provider 必須指定 `model`。
pub fn build_provider(profile: &AiProfile) -> Result<Arc<dyn AiProvider>, AiError> {
    if profile.provider != ProviderKind::Apple && profile.model.is_empty() {
        return Err(AiError::Config("profile 沒有指定 model".into()));
    }
    Ok(match profile.provider {
        ProviderKind::Ollama => Arc::new(ollama::Ollama::new(profile)),
        ProviderKind::Claude => Arc::new(claude::Claude::new(profile)?),
        ProviderKind::Apple => Arc::new(apple::Apple::new(profile)?),
    })
}

/// 所有 provider 共用的指示（system prompt）。
pub(crate) fn system_prompt(n: usize, length: LengthPref) -> String {
    let length_hint = match length {
        LengthPref::Short => "每個續寫約 2 到 6 個字",
        LengthPref::Balanced => "每個續寫約 5 到 15 個字",
        LengthPref::Long => "每個續寫約 15 到 40 個字",
    };
    format!(
        "你是中文輸入法的續寫助手。根據使用者已輸入的文字，預測接下來最可能輸入的內容。\
         只輸出接在最後面的續寫部分，不要重複已輸入的文字，使用繁體中文。\
         {length_hint}。請只輸出一個 JSON 字串陣列，包含 {n} 個彼此不同的續寫，不要任何說明。"
    )
}

/// 使用者訊息：有學習範例時先列範例，最後是已輸入的文字（上下文加上組字中的文字）。
pub(crate) fn user_prompt(req: &CompletionRequest) -> String {
    let mut out = String::new();
    if !req.examples.is_empty() {
        out.push_str("使用者在類似情境的寫法（參考用詞與風格）：\n");
        for (prefix, text) in req.examples.iter().take(MAX_EXAMPLES) {
            out.push_str(&format!("…{prefix} → {text}\n"));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "已輸入的文字（續寫要接在最後面）：\n{}{}",
        req.context, req.preedit
    ));
    out
}

/// 解析模型輸出的續寫清單。優先找 JSON 字串陣列；失敗就逐行解析（去掉編號、項目符號與引號）。
/// 模型常把已輸入的文字重寫一次再續寫：開頭和已輸入文字（`typed` = 上下文＋組字中文字）
/// 結尾重疊的部分會去掉，見 [`strip_echo`]。
pub(crate) fn parse_candidates(raw: &str, typed: &str, preedit: &str) -> Vec<Suggestion> {
    let from_json = match (raw.find('['), raw.rfind(']')) {
        (Some(s), Some(e)) if s < e => serde_json::from_str::<Vec<String>>(&raw[s..=e]).ok(),
        _ => None,
    };
    let items = from_json.unwrap_or_else(|| {
        raw.lines()
            .map(|l| {
                l.trim()
                    .trim_start_matches(|c: char| {
                        c.is_ascii_digit() || matches!(c, '.' | '、' | ')' | '-' | '*' | '•')
                    })
                    .trim()
                    .trim_end_matches(',')
                    .trim_matches(|c| matches!(c, '"' | '「' | '」' | '`'))
                    .to_string()
            })
            .filter(|l| !l.is_empty() && !l.starts_with('[') && !l.starts_with(']'))
            .collect()
    });
    items
        .into_iter()
        .map(|t| Suggestion::new(strip_echo(t.trim(), typed, preedit)))
        .filter(|s| !s.text.is_empty())
        .collect()
}

/// 去掉候選開頭與已輸入文字結尾最長的重疊。至少 2 個字才去掉，避免剛好同字的正常續寫
/// （例如已輸入「好」、續寫「好的」）被切掉；重疊剛好是整段組字中文字時，1 個字也去掉。
fn strip_echo<'a>(text: &'a str, typed: &str, preedit: &str) -> &'a str {
    let overlap = typed
        .char_indices()
        .map(|(i, _)| &typed[i..])
        .find(|suffix| text.starts_with(suffix))
        .unwrap_or("");
    let chars = overlap.chars().count();
    if chars >= 2 || (!preedit.is_empty() && overlap == preedit) {
        &text[overlap.len()..]
    } else {
        text
    }
}

/// 測試用 provider：延遲一段時間後回傳固定結果，並記錄收到的請求。
#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    pub struct MockProvider {
        pub delay: Duration,
        pub result: Result<Vec<Suggestion>, AiError>,
        pub calls: Arc<Mutex<Vec<CompletionRequest>>>,
    }

    impl MockProvider {
        pub fn new(delay_ms: u64, texts: &[&str]) -> Self {
            Self {
                delay: Duration::from_millis(delay_ms),
                result: Ok(texts.iter().map(|t| Suggestion::new(*t)).collect()),
                calls: Arc::default(),
            }
        }
    }

    impl AiProvider for MockProvider {
        fn complete(&self, req: CompletionRequest) -> BoxFuture<Result<Vec<Suggestion>, AiError>> {
            self.calls.lock().unwrap().push(req);
            let delay = self.delay;
            let result = self.result.clone();
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                result
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(v: Vec<Suggestion>) -> Vec<String> {
        v.into_iter().map(|s| s.text).collect()
    }

    #[test]
    fn parses_json_array_with_surrounding_text() {
        let raw = "好的：\n```json\n[\"去公園散步\", \"一起出去玩\"]\n```";
        assert_eq!(
            texts(parse_candidates(raw, "", "")),
            ["去公園散步", "一起出去玩"]
        );
    }

    #[test]
    fn falls_back_to_lines() {
        let raw = "1. 「去公園散步」\n2、一起出去玩\n- \"吃飯\",\n\n";
        assert_eq!(
            texts(parse_candidates(raw, "", "")),
            ["去公園散步", "一起出去玩", "吃飯"]
        );
    }

    #[test]
    fn truncated_json_falls_back_to_lines() {
        // max_tokens 截斷時沒有結尾的 ]。
        let raw = "[\n\"去公園散步\",\n\"一起出";
        assert_eq!(
            texts(parse_candidates(raw, "", "")),
            ["去公園散步", "一起出"]
        );
    }

    #[test]
    fn strips_repeated_preedit() {
        let raw = r#"["我們去公園", "出去玩"]"#;
        assert_eq!(
            texts(parse_candidates(raw, "今天我們", "我們")),
            ["去公園", "出去玩"]
        );
        // 1 個字的組字中文字也去掉。
        let raw = r#"["我們去公園"]"#;
        assert_eq!(texts(parse_candidates(raw, "今天我", "我")), ["們去公園"]);
    }

    #[test]
    fn strips_echoed_context() {
        let typed = "這是一個實驗旨在測試功能。也許";
        let raw = r#"["這是一個實驗旨在測試功能。也許這會很有用。", "測試功能。也許結果會令人驚訝。", "我們可以從中獲得數據。", "這是一個實驗旨在測試功能。也許"]"#;
        assert_eq!(
            texts(parse_candidates(raw, typed, "")),
            ["這會很有用。", "結果會令人驚訝。", "我們可以從中獲得數據。"]
        );
    }

    #[test]
    fn keeps_single_char_overlap_with_context() {
        // 已輸入「好」，續寫「好的」是正常的，不去掉。
        let raw = r#"["好的，沒問題"]"#;
        assert_eq!(texts(parse_candidates(raw, "你說好", "")), ["好的，沒問題"]);
    }

    fn profile(toml: &str) -> AiProfile {
        toml::from_str(toml).unwrap()
    }

    #[test]
    fn build_requires_model_except_apple() {
        let Err(e) = build_provider(&profile("provider = \"ollama\"")) else {
            panic!("沒有 model 應該失敗");
        };
        assert_eq!(e, AiError::Config("profile 沒有指定 model".into()));
        assert!(build_provider(&profile("provider = \"ollama\"\nmodel = \"m\"")).is_ok());
    }

    #[test]
    fn apple_without_host_is_config_error() {
        // core 的測試從不註冊外殼模型，所以這裡一定是未註冊。
        let Err(AiError::Config(m)) = build_provider(&profile("provider = \"apple\"")) else {
            panic!("未註冊時應該是設定錯誤");
        };
        assert!(m.contains("macOS 26"), "{m}");
    }

    #[test]
    fn prompt_mentions_count_and_inputs() {
        let req = CompletionRequest {
            context: "今天天氣很好，".into(),
            preedit: "我們".into(),
            n: 3,
            length: LengthPref::Short,
            examples: Vec::new(),
        };
        assert!(system_prompt(3, LengthPref::Short).contains("3 個"));
        assert!(user_prompt(&req).ends_with("今天天氣很好，我們"));
        assert!(!user_prompt(&req).contains("類似情境"));
    }

    #[test]
    fn prompt_lists_examples_before_input() {
        let req = CompletionRequest {
            context: "天氣很好，".into(),
            examples: vec![("天氣很好，".into(), "我們去公園".into())],
            ..Default::default()
        };
        let p = user_prompt(&req);
        assert!(p.contains("類似情境"), "{p}");
        assert!(p.contains("…天氣很好， → 我們去公園"), "{p}");
        assert!(p.ends_with("天氣很好，"), "{p}");
    }
}
