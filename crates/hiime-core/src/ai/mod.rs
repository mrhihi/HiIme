//! AI 續寫與錯字修正：provider 介面、prompt 與回應解析、分段、排序、排程。
//!
//! 設計文件中的 `transform`（翻譯、改寫）與 streaming 不在 MVP 範圍，這裡只做續寫與組字區的錯字修正。
//!
//! 錯字修正：把組字區中可修正的位置與候選依編號列給模型（[`correction_prompt`]），模型只回
//! `[{"i":編號,"to":"候選"}]`；[`parse_fixes`] 丟掉候選清單以外的修正與沒有改變的位置。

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
use crate::correct::Habit;
use crate::engine::{Fix, FixSlot, FixSource};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// 一次續寫請求。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompletionRequest {
    /// 稍早的前文（目前這段之前的段落，以換行分隔）。
    pub background: String,
    /// 目前這段：游標所在這一段中、組字區之前的文字。
    pub context: String,
    /// 目前組字中的文字。
    pub preedit: String,
    /// 要幾個不同的續寫。
    pub n: usize,
    pub length: LengthPref,
    /// 學習紀錄中類似情境的寫法 `(已輸入的結尾, 接下去的內容)`：只取和已輸入結尾至少
    /// [`MIN_EXAMPLE_COMMON`] 字相同的紀錄，本機 profile 最多 [`MAX_LOCAL_EXAMPLES`] 筆、
    /// 雲端 profile 最多 [`MAX_EXAMPLES`] 筆；雲端 profile 只有 `privacy.learning_to_cloud` 開啟時才帶。
    pub examples: Vec<(String, String)>,
    /// 可能用到的詞（詞語檔的詞，見 [`crate::words`]）：已輸入結尾可以補完的詞在前，接著是上下文中出現的詞，
    /// 最多 [`MAX_VOCAB`] 個；雲端 profile 只帶內建詞，使用者詞要 `privacy.learning_to_cloud` 開啟。
    pub vocab: Vec<String>,
}

/// 一次錯字修正請求。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CorrectionRequest {
    /// 前文與目前這段以換行接起來的上下文（session 的 `join_context`）；有游標前文時取自它，
    /// 否則取自上下文快取，合計不超過 profile 的 `context_chars`。
    pub context: String,
    /// 組字區中組好的句子。
    pub composed: String,
    /// 可修正的位置（都有候選），依位置排序。
    pub slots: Vec<FixSlot>,
    /// 和這些位置有關的、使用者自己常修正的錯字（原字, 改成的字與情境），最多 [`MAX_HABIT_HINTS`] 個。
    pub habits: Vec<(char, Habit)>,
}

/// [`CorrectionRequest::habits`] 的筆數上限，與每個習慣列出的前後字上限。
pub const MAX_HABIT_HINTS: usize = 10;
const MAX_HABIT_NEIGHBORS: usize = 8;

/// [`CompletionRequest::examples`] 的筆數上限。
pub const MAX_EXAMPLES: usize = 5;
/// 本機 profile 的範例筆數上限：小模型範例一多就容易照抄。
pub const MAX_LOCAL_EXAMPLES: usize = 2;
/// 範例的 prefix 與已輸入結尾至少要有幾個字相同：只同「的」「好」這類短結尾的紀錄
/// 多半是別的情境，放進 prompt 會把模型帶偏。
pub const MIN_EXAMPLE_COMMON: usize = 4;
/// [`CompletionRequest::vocab`] 的詞數上限。
pub const MAX_VOCAB: usize = 8;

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
    /// 錯字修正：prompt 用 [`correction_prompt`]，回應用 [`parse_fixes`] 解析。
    fn correct(&self, req: CorrectionRequest) -> BoxFuture<Result<Vec<Fix>, AiError>>;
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

/// 所有 provider 共用的指示（system prompt）。對象包含裝置上的小模型，句子保持短而明確。
pub(crate) fn system_prompt(n: usize, length: LengthPref) -> String {
    let (lo, hi) = length.range();
    format!(
        "你是中文輸入法的續寫助手，預測使用者接下來要打的字。\n\
         規則：\n\
         1. 續寫接在目前這句的最後一個字之後，先補完目前的詞或句子。\n\
         2. 不要開新話題，不要回覆或評論已輸入的內容。\n\
         3. 不要重複已輸入的文字，開頭不要加省略號。\n\
         4. 使用繁體中文，每個續寫約 {lo} 到 {hi} 個字。\n\
         5. 第 1 個是最可能的接續，第 2 個以後才換說法或換方向。\n\
         只輸出一個 JSON 字串陣列，包含 {n} 個彼此不同的續寫，不要任何說明。"
    )
}

/// 使用者訊息：有學習範例時先列範例，有可能用到的詞時接著列詞；然後是稍早的內容（沒有就省略整段），最後是目前正在寫的這句
/// （目前這段加上組字中的文字）。分成兩段，是為了讓模型只接在目前這句後面。
pub(crate) fn user_prompt(req: &CompletionRequest) -> String {
    let mut out = String::new();
    if !req.examples.is_empty() {
        out.push_str("使用者在類似情境的寫法（參考用詞與風格）：\n");
        for (prefix, text) in req.examples.iter().take(MAX_EXAMPLES) {
            // 不用「…」表示前面還有字：模型會模仿，讓續寫也以省略號開頭。
            out.push_str(&format!("「{prefix}」之後接「{text}」\n"));
        }
        out.push('\n');
    }
    if !req.vocab.is_empty() {
        out.push_str("可能用到的詞：");
        out.push_str(&req.vocab.join("、"));
        out.push_str("\n\n");
    }
    if !req.background.is_empty() {
        out.push_str("稍早的內容（只供參考主題與語氣，不要接在它後面）：\n");
        out.push_str(&req.background);
        out.push_str("\n\n");
    }
    out.push_str("目前正在寫的這句（續寫要接在最後面）：\n");
    if req.context.is_empty() && req.preedit.is_empty() && !req.background.is_empty() {
        // 游標在新一段的開頭：留空會和「先補完目前的詞或句子」「不要接在它後面」矛盾。
        out.push_str("（新的一段，從頭寫，延續稍早的主題）");
    } else {
        out.push_str(&req.context);
        out.push_str(&req.preedit);
    }
    out
}

/// 解析模型輸出的續寫清單。優先找 JSON 字串陣列；失敗就逐行解析（去掉編號、項目符號與引號）。
/// 模型常把已輸入的文字重寫一次再續寫：開頭和已輸入文字（`typed` = 上下文＋組字中文字）
/// 結尾重疊的部分會去掉，見 [`strip_echo`]；開頭的省略號也去掉，見 [`trim_ellipsis`]。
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
        .map(|t| {
            let text = strip_echo(trim_ellipsis(&t), typed, preedit);
            Suggestion::new(trim_ellipsis(text))
        })
        .filter(|s| !s.text.is_empty())
        .collect()
}

/// 錯字修正的（指示, 使用者訊息）。位置從 1 起編號，每個位置附前後各 3 字，方便模型對照上下文。
pub(crate) fn correction_prompt(req: &CorrectionRequest) -> (String, String) {
    let system = "你是中文輸入法的錯字檢查助手。使用者正在輸入一句話，下面列出可能打錯的位置與可以換成的候選。\
                  依上下文判斷每個位置原本的字是否正確，只有確定打錯時才換成候選中的一個；原本就對的位置不要列出。\
                  另附使用者自己常打錯的字（以前改過）與當時的前後字，只是參考：情境相近時較可能又打錯，\
                  但仍要依句意判斷，句子通順時不要改。\
                  請只輸出一個 JSON 陣列，例如 [{\"i\":1,\"to\":\"在\"}]，i 是位置編號、to 是換成的候選；\
                  沒有錯字時輸出 []，不要任何說明。"
        .to_string();
    let chars: Vec<char> = req.composed.chars().collect();
    let mut user = String::new();
    if !req.context.is_empty() {
        user.push_str(&format!("之前輸入的文字：\n{}\n\n", req.context));
    }
    user.push_str(&format!(
        "正在輸入的句子：\n{}\n\n可能打錯的位置：\n",
        req.composed
    ));
    for (n, slot) in req.slots.iter().enumerate() {
        let end = (slot.start + slot.text.chars().count()).min(chars.len());
        let start = slot.start.min(end);
        let left: String = chars[start.saturating_sub(3)..start].iter().collect();
        let right: String = chars[end..(end + 3).min(chars.len())].iter().collect();
        let alts: Vec<&str> = slot.alts.iter().map(|a| a.text.as_str()).collect();
        user.push_str(&format!(
            "{}. 「{}」（{left}【{}】{right}），候選：{}\n",
            n + 1,
            slot.text,
            slot.text,
            alts.join("、")
        ));
    }
    if !req.habits.is_empty() {
        user.push_str("\n使用者常打錯的字：\n");
        for (from, h) in &req.habits {
            let mut line = format!("- 常把「{}」打成「{from}」", h.to);
            let seen: Vec<String> = h
                .contexts
                .iter()
                .rev()
                .take(MAX_HABIT_NEIGHBORS)
                .map(|(b, a)| {
                    let c = |x: &Option<char>| x.map_or(String::new(), String::from);
                    format!("{}【{from}】{}", c(b), c(a))
                })
                .collect();
            if !seen.is_empty() {
                line.push_str(&format!("，例如：{}", seen.join("、")));
            }
            user.push_str(&line);
            user.push('\n');
        }
    }
    (system, user)
}

/// 解析模型回的修正清單：找第一個 `[` 到最後一個 `]` 之間的 JSON 陣列。
/// 編號不存在、`to` 不在該位置的候選中、和原本的字相同，或同一位置的第二個修正都丟掉；
/// 格式錯誤時回傳空的。
pub(crate) fn parse_fixes(raw: &str, slots: &[FixSlot]) -> Vec<Fix> {
    let items = match (raw.find('['), raw.rfind(']')) {
        (Some(s), Some(e)) if s < e => {
            serde_json::from_str::<Vec<serde_json::Value>>(&raw[s..=e]).unwrap_or_default()
        }
        _ => Vec::new(),
    };
    let mut out: Vec<Fix> = Vec::new();
    for item in items {
        let (Some(i), Some(to)) = (item["i"].as_u64(), item["to"].as_str()) else {
            continue;
        };
        let Some(slot) = (i as usize).checked_sub(1).and_then(|i| slots.get(i)) else {
            continue;
        };
        if to == slot.text
            || !slot.alts.iter().any(|a| a.text == to)
            || out.iter().any(|f| f.start == slot.start)
        {
            continue;
        }
        out.push(Fix {
            start: slot.start,
            from: slot.text.clone(),
            to: to.to_string(),
            source: FixSource::Ai,
        });
    }
    out
}

/// 去掉開頭的空白與省略號（`…`、`⋯`、兩個以上的 `.`）。模型有時用省略號表示「接在前面之後」，
/// 帶入後會變成多出來的符號；學習紀錄寫入與讀檔時也用它清理。
pub fn trim_ellipsis(text: &str) -> &str {
    let mut rest = text;
    loop {
        let t = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '…' | '⋯'));
        let dots = t.len() - t.trim_start_matches('.').len();
        rest = if dots >= 2 { &t[dots..] } else { t };
        if rest.len() == t.len() {
            return rest;
        }
    }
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
        /// 錯字修正回傳的結果（預設沒有修正）與收到的請求。
        pub fixes: Result<Vec<Fix>, AiError>,
        pub corrections: Arc<Mutex<Vec<CorrectionRequest>>>,
    }

    impl MockProvider {
        pub fn new(delay_ms: u64, texts: &[&str]) -> Self {
            Self {
                delay: Duration::from_millis(delay_ms),
                result: Ok(texts.iter().map(|t| Suggestion::new(*t)).collect()),
                calls: Arc::default(),
                fixes: Ok(Vec::new()),
                corrections: Arc::default(),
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

        fn correct(&self, req: CorrectionRequest) -> BoxFuture<Result<Vec<Fix>, AiError>> {
            self.corrections.lock().unwrap().push(req);
            let delay = self.delay;
            let result = self.fixes.clone();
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
    fn strips_leading_ellipsis() {
        let raw = r#"["…知識更重要", "...知識更重要要想像力", "⋯ 想像力比知識", "知識。……", "…"]"#;
        assert_eq!(
            texts(parse_candidates(raw, "想像力比", "")),
            ["知識更重要", "知識更重要要想像力", "知識", "知識。……"]
        );
    }

    #[test]
    fn trim_ellipsis_keeps_single_dot_and_inner_ellipsis() {
        assert_eq!(trim_ellipsis(" ..…好的"), "好的");
        assert_eq!(trim_ellipsis(".com"), ".com");
        assert_eq!(trim_ellipsis("好…的"), "好…的");
    }

    #[test]
    fn keeps_single_char_overlap_with_context() {
        // 已輸入「好」，續寫「好的」是正常的，不去掉。
        let raw = r#"["好的，沒問題"]"#;
        assert_eq!(texts(parse_candidates(raw, "你說好", "")), ["好的，沒問題"]);
    }

    fn correction_request() -> CorrectionRequest {
        use crate::engine::{Alt, AltKind};
        let alt = |t: &str| Alt {
            text: t.into(),
            kind: AltKind::Homophone,
        };
        CorrectionRequest {
            context: "昨天".into(),
            composed: "我再家裡".into(),
            slots: vec![
                FixSlot {
                    start: 1,
                    text: "再".into(),
                    alts: vec![alt("在"), alt("載")],
                },
                FixSlot {
                    start: 2,
                    text: "家".into(),
                    alts: vec![alt("加")],
                },
            ],
            habits: Vec::new(),
        }
    }

    #[test]
    fn correction_prompt_lists_habits_with_neighbors() {
        let mut req = correction_request();
        assert!(
            !correction_prompt(&req).1.contains("常打錯"),
            "沒有習慣就不列"
        );
        req.habits = vec![(
            '再',
            Habit {
                to: '在',
                contexts: vec![(Some('我'), Some('家')), (None, Some('說'))],
                accepted: 2,
                rejected: 0,
                cloud_ok: true,
            },
        )];
        let user = correction_prompt(&req).1;
        assert!(
            user.contains("- 常把「在」打成「再」，例如：【再】說、我【再】家"),
            "{user}"
        );
    }

    #[test]
    fn correction_prompt_numbers_slots_with_neighbors() {
        let (system, user) = correction_prompt(&correction_request());
        assert!(system.contains("JSON"), "{system}");
        assert!(user.starts_with("之前輸入的文字：\n昨天"), "{user}");
        assert!(
            user.contains("1. 「再」（我【再】家裡），候選：在、載"),
            "{user}"
        );
        assert!(
            user.contains("2. 「家」（我再【家】裡），候選：加"),
            "{user}"
        );
    }

    #[test]
    fn parse_fixes_keeps_only_listed_candidates() {
        let req = correction_request();
        let raw = r#"好的：```json
[{"i":1,"to":"在"},{"i":1,"to":"載"},{"i":2,"to":"家"},{"i":2,"to":"佳"},{"i":9,"to":"在"},{"x":1}]
```"#;
        let fixes = parse_fixes(raw, &req.slots);
        assert_eq!(
            fixes,
            [Fix {
                start: 1,
                from: "再".into(),
                to: "在".into(),
                source: FixSource::Ai,
            }]
        );
        assert!(parse_fixes("[]", &req.slots).is_empty());
        assert!(parse_fixes("沒有錯字", &req.slots).is_empty());
        assert!(parse_fixes("[{\"i\":1,", &req.slots).is_empty());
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
    fn system_prompt_states_count_order_and_length() {
        assert_eq!(
            system_prompt(3, LengthPref::Balanced),
            "你是中文輸入法的續寫助手，預測使用者接下來要打的字。\n\
             規則：\n\
             1. 續寫接在目前這句的最後一個字之後，先補完目前的詞或句子。\n\
             2. 不要開新話題，不要回覆或評論已輸入的內容。\n\
             3. 不要重複已輸入的文字，開頭不要加省略號。\n\
             4. 使用繁體中文，每個續寫約 3 到 10 個字。\n\
             5. 第 1 個是最可能的接續，第 2 個以後才換說法或換方向。\n\
             只輸出一個 JSON 字串陣列，包含 3 個彼此不同的續寫，不要任何說明。"
        );
        assert!(system_prompt(3, LengthPref::Short).contains("每個續寫約 2 到 6 個字"));
        assert!(system_prompt(3, LengthPref::Long).contains("每個續寫約 15 到 40 個字"));
    }

    #[test]
    fn user_prompt_without_background_has_only_current_sentence() {
        let req = CompletionRequest {
            context: "今天天氣很好，".into(),
            preedit: "我們".into(),
            ..Default::default()
        };
        assert_eq!(
            user_prompt(&req),
            "目前正在寫的這句（續寫要接在最後面）：\n今天天氣很好，我們"
        );
    }

    #[test]
    fn user_prompt_puts_background_in_its_own_section() {
        let req = CompletionRequest {
            background: "昨天下雨\n路很滑".into(),
            context: "今天".into(),
            preedit: "天氣".into(),
            ..Default::default()
        };
        assert_eq!(
            user_prompt(&req),
            "稍早的內容（只供參考主題與語氣，不要接在它後面）：\n昨天下雨\n路很滑\n\n\
             目前正在寫的這句（續寫要接在最後面）：\n今天天氣"
        );
    }

    #[test]
    fn user_prompt_marks_new_paragraph_when_current_sentence_is_empty() {
        let req = CompletionRequest {
            background: "昨天下雨".into(),
            ..Default::default()
        };
        assert_eq!(
            user_prompt(&req),
            "稍早的內容（只供參考主題與語氣，不要接在它後面）：\n昨天下雨\n\n\
             目前正在寫的這句（續寫要接在最後面）：\n（新的一段，從頭寫，延續稍早的主題）"
        );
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
        assert!(p.contains("「天氣很好，」之後接「我們去公園」"), "{p}");
        assert!(!p.contains('…'), "{p}");
        assert!(p.ends_with("天氣很好，"), "{p}");
    }

    #[test]
    fn prompt_lists_vocab_after_examples() {
        let req = CompletionRequest {
            context: "我想買台積".into(),
            examples: vec![("我想買".into(), "股票".into())],
            vocab: vec!["台積電".into(), "台泥".into()],
            ..Default::default()
        };
        assert_eq!(
            user_prompt(&req),
            "使用者在類似情境的寫法（參考用詞與風格）：\n「我想買」之後接「股票」\n\n\
             可能用到的詞：台積電、台泥\n\n\
             目前正在寫的這句（續寫要接在最後面）：\n我想買台積"
        );
    }
}
