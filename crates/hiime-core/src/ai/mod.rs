//! AI 補充關聯字詞與錯字修正：provider 介面、prompt 與回應解析、排程。
//!
//! 關聯字詞：請模型列出可以接在最後一個字後面的短詞（[`system_prompt`]、[`user_prompt`]）。小模型常重複、
//! 把已輸入的字再寫一次、帶標點，或混入簡體字與大陸用語，所以結果一律由 [`clean_candidates`] 過濾後才顯示。
//!
//! 錯字修正：把組字區的整句交給模型校對（[`correction_prompt`]），模型輸出整句，再由 [`parse_fixes`]
//! 比對差異，只收落在可修正位置、而且在該位置候選中的改動。不把候選列給模型看：小模型看到候選就傾向
//! 從中挑一個來換，正確的句子也會被改。

pub mod apple;
pub mod claude;
pub mod ollama;
pub mod scheduler;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use crate::assoc::{AssocIndex, TAIL_CHARS};
use crate::config::{AiProfile, ProviderKind};
use crate::correct::Habit;
use crate::engine::{Fix, FixSlot, FixSource};
use crate::words::{Skip, WordFilter};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// 一次關聯字詞請求。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CompletionRequest {
    /// 稍早的前文（目前這段之前的段落，以換行分隔）。
    pub background: String,
    /// 目前這段：游標所在這一段中、組字區之前的文字。
    pub context: String,
    /// 目前組字中的文字。
    pub preedit: String,
    /// 最多要顯示幾個詞；向模型至少要 [`MIN_REQUESTED`] 個，由呼叫端取前面的。
    pub n: usize,
    /// 學習紀錄中類似情境的寫法 `(已輸入的結尾, 接下去的內容)`：只取和已輸入結尾至少
    /// [`MIN_EXAMPLE_COMMON`] 字相同的紀錄，本機 profile 最多 [`MAX_LOCAL_EXAMPLES`] 筆、
    /// 雲端 profile 最多 [`MAX_EXAMPLES`] 筆；雲端 profile 只有 `privacy.learning_to_cloud` 開啟時才帶。
    pub examples: Vec<(String, String)>,
}

/// 一次錯字修正請求。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CorrectionRequest {
    /// 組字區中組好的句子。不附前文：模型會把前文一起輸出。
    pub composed: String,
    /// 可修正的位置（都有候選），依位置排序。
    pub slots: Vec<FixSlot>,
    /// 和這些位置有關的、使用者自己常修正的詞組，最多 [`MAX_HABIT_HINTS`] 個。
    pub habits: Vec<Habit>,
}

/// [`CorrectionRequest::habits`] 的筆數上限。
pub const MAX_HABIT_HINTS: usize = 10;
/// 校對結果和原句最多可以差幾個字，超過就當成模型在改寫，全部不採用。
const MAX_CHANGED_CHARS: usize = 2;
/// 錯字修正固定用的溫度：校對要穩定的結果，不用 profile 給關聯字詞的溫度。
pub(crate) const CORRECTION_TEMPERATURE: f32 = 0.0;

/// [`CompletionRequest::examples`] 的筆數上限。
pub const MAX_EXAMPLES: usize = 5;
/// 本機 profile 的範例筆數上限：小模型範例一多就容易照抄。
pub const MAX_LOCAL_EXAMPLES: usize = 2;
/// 範例的 prefix 與已輸入結尾至少要有幾個字相同：只同「的」「好」這類短結尾的紀錄
/// 多半是別的情境，放進 prompt 會把模型帶偏。
pub const MIN_EXAMPLE_COMMON: usize = 4;
/// 至少請模型列幾個詞，和指示中的例子一樣多：要得比例子少時，實測小模型會把幾個詞黏成一個（「室記錄」）；
/// 多的也能補上和本機重複而去掉的。
const MIN_REQUESTED: usize = 5;
/// AI 給的詞最多幾個字；prompt 要求 1 到 4 個字，太長的多半是整句。
pub const MAX_WORD_CHARS: usize = 6;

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
    /// 模型列出的詞，還沒過濾（見 [`clean_candidates`]）。
    fn complete(&self, req: CompletionRequest) -> BoxFuture<Result<Vec<String>, AiError>>;
    /// 錯字修正：prompt 用 [`correction_prompt`]，回應用 [`parse_fixes`] 解析。
    fn correct(&self, req: CorrectionRequest) -> BoxFuture<Result<Vec<Fix>, AiError>>;
    /// 把句子斷詞（學習修正時取詞組用）：prompt 用 [`segment_prompt`]，回應用 [`parse_segments`] 解析。
    fn segment(&self, sentence: String) -> BoxFuture<Result<Vec<String>, AiError>>;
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

/// 關聯字詞的指示（system prompt），所有 provider 共用。對象包含裝置上的小模型，句子保持短而明確。
pub(crate) fn system_prompt(n: usize) -> String {
    let n = n.max(MIN_REQUESTED);
    format!(
        "你是中文輸入法的關聯詞助手。使用者的文字還沒打完，列出最可能接在最後一個字後面的短詞。\
         每個 1 到 4 個字，只寫要接上去的部分。使用繁體中文與台灣用語，不要標點。\
         只輸出 {n} 個不同的詞的 JSON 字串陣列。\n\
         例子：\n\
         「今天下午的會議」→ [\"室\",\"記錄\",\"時間\",\"改期\",\"取消\"]\n\
         「麻煩你」→ [\"了\",\"幫我\",\"確認\",\"看一下\",\"處理\"]"
    )
}

/// 使用者訊息：有學習範例時先列範例，再來是稍早的內容（沒有就省略整段），最後是目前正在寫的這句
/// （目前這段加上組字中的文字），格式和指示中的例子相同。
pub(crate) fn user_prompt(req: &CompletionRequest) -> String {
    let mut out = String::new();
    if !req.examples.is_empty() {
        out.push_str("使用者在類似情境接的詞（參考用詞）：\n");
        for (prefix, text) in &req.examples {
            // 不用「…」表示前面還有字：模型會模仿，讓輸出也以省略號開頭。
            out.push_str(&format!("「{prefix}」之後接「{text}」\n"));
        }
        out.push('\n');
    }
    if !req.background.is_empty() {
        out.push_str("稍早的內容（只供參考主題，不要接在它後面）：\n");
        out.push_str(&req.background);
        out.push_str("\n\n");
    }
    out.push_str(&format!("「{}{}」→", req.context, req.preedit));
    out
}

/// 解析模型輸出的清單。優先找 JSON 字串陣列；失敗就逐行解析（去掉編號、項目符號與引號）。
pub(crate) fn parse_candidates(raw: &str) -> Vec<String> {
    let from_json = match (raw.find('['), raw.rfind(']')) {
        (Some(s), Some(e)) if s < e => serde_json::from_str::<Vec<String>>(&raw[s..=e]).ok(),
        _ => None,
    };
    from_json.unwrap_or_else(|| {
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
    })
}

/// 把模型列的詞整理成可以直接接在 `typed`（已輸入的文字）後面的詞，保留順序：
/// 去掉和已輸入結尾重疊的部分（[`strip_echo`]）與前後的標點、空白；中間還有標點、
/// 超過 [`MAX_WORD_CHARS`] 字、空的或重複的丟掉；含簡體字的，以及本身或接在已輸入結尾後是大陸用語的
/// （已輸入「視」、模型回「頻」）也丟掉。
pub fn clean_candidates(
    raw: Vec<String>,
    typed: &str,
    index: &AssocIndex,
    filter: &WordFilter,
) -> Vec<String> {
    let forms_mainland = |text: &str| {
        let tails = typed.char_indices().rev().take(TAIL_CHARS);
        // 只看大陸用語：已輸入的文字本來就有簡體字時，不因此丟掉後面的詞。
        tails
            .map(|(i, _)| format!("{}{text}", &typed[i..]))
            .any(|word| filter.check(&word) == Err(Skip::Mainland))
    };
    let trim = |t: &str| -> String { t.trim_matches(|c: char| !c.is_alphanumeric()).to_string() };
    let mut out: Vec<String> = Vec::new();
    for item in raw {
        let text = trim(strip_echo(&trim(&item), typed, index));
        if !text.is_empty()
            && text.chars().all(char::is_alphanumeric)
            && text.chars().count() <= MAX_WORD_CHARS
            && !out.contains(&text)
            && filter.check(&text).is_ok()
            && !forms_mainland(&text)
        {
            out.push(text);
        }
    }
    out
}

/// 去掉 `text` 開頭與已輸入文字結尾最長的重疊。只重疊 1 個字時，可能是剛好同字的正常接續，
/// 所以那個字要自成一個詞、而且 `text` 整個是詞庫的詞才去掉：已輸入「我想要訂」、模型回「訂位」時
/// 剩「位」；已輸入「開會」、模型回「會議」時不可剩「議」。
fn strip_echo<'a>(text: &'a str, typed: &str, index: &AssocIndex) -> &'a str {
    let overlap = typed
        .char_indices()
        .map(|(i, _)| &typed[i..])
        .find(|suffix| text.starts_with(suffix))
        .unwrap_or("");
    let echoed = match overlap.chars().count() {
        0 => false,
        1 => index.last_word(typed) == overlap && index.contains(text),
        _ => true,
    };
    if echoed { &text[overlap.len()..] } else { text }
}

/// 錯字修正的（指示, 使用者訊息）：整句校對，有相關的常打錯的字時當成例子附在指示最後。
pub(crate) fn correction_prompt(req: &CorrectionRequest) -> (String, String) {
    let mut system = "你是繁體中文校對。使用者給你一個句子，把同音或音近的錯別字改正後輸出整句。\
                      大多數句子沒有錯字，這時原樣輸出。不可增刪字、不可換說法、不可改標點。\
                      只輸出句子，不要說明。\n\
                      常見的錯：\n\
                      - 「在」表示地點或正在進行；「再」表示又一次或之後才做。\n\
                      - 動詞後面說明程度用「得」；名詞前面用「的」。\n\
                      例子：\n\
                      「我門一起去」→ 我們一起去\n\
                      「他在公司上班」→ 他在公司上班\n\
                      「等一下在說」→ 等一下再說\n\
                      「他再學校讀書」→ 他在學校讀書\n\
                      「她寫的很慢」→ 她寫得很慢\n\
                      「我的書不見了」→ 我的書不見了\n\
                      「請再說一次」→ 請再說一次\n\
                      「你先坐一下」→ 你先坐一下"
        .to_string();
    // 習慣也寫成例子。寫成「常把「在」打成「再」」時，實測 Apple 內建模型會拒答，或連用對的「再」也改掉。
    for h in &req.habits {
        system.push_str(&format!("\n「{}」→ {}", h.from, h.to));
    }
    (system, format!("「{}」→", req.composed))
}

/// 斷詞的（指示, 使用者訊息）。
pub(crate) fn segment_prompt(sentence: &str) -> (String, String) {
    let system = "你是繁體中文斷詞工具。使用者給你一個句子，在詞和詞之間加上「/」後輸出整句。\n\
                  不可增刪字、不可換字、不可改標點。合起來才有意思的字不要切開。只輸出句子，不要說明。\n\
                  例子：\n\
                  「我每天坐公車上班」→ 我/每天/坐/公車/上班\n\
                  「他已經把報告寫完了」→ 他/已經/把/報告/寫完/了\n\
                  「明天在家休息」→ 明天/在家/休息\n\
                  「你說得很清楚」→ 你/說/得/很/清楚\n\
                  「我們的會議改到下週」→ 我們/的/會議/改到/下週";
    (system.to_string(), format!("「{sentence}」→"))
}

/// 解析斷詞結果。去掉「/」後要和原句完全相同，也不能有超過 [`MAX_WORD_CHARS`] 字的詞（多半是沒斷開）；
/// 小模型偶爾會漏字，這時算解析失敗，由呼叫端改用詞庫斷詞。
pub(crate) fn parse_segments(raw: &str, sentence: &str) -> Result<Vec<String>, AiError> {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty());
    let line = line.unwrap_or_default();
    let answer = line.rsplit('→').next().unwrap_or(line).trim();
    let bare = answer
        .strip_prefix('「')
        .and_then(|s| s.strip_suffix('」'))
        .unwrap_or(answer);
    [line, answer, bare]
        .into_iter()
        .map(|s| -> Vec<String> {
            let words = s.split('/').filter(|w| !w.is_empty());
            words.map(String::from).collect()
        })
        .find(|words| {
            words.concat() == sentence && words.iter().all(|w| w.chars().count() <= MAX_WORD_CHARS)
        })
        .ok_or_else(|| AiError::Parse(raw.to_string()))
}

/// 比對模型校對後的整句與原句 `composed`，回傳要修正的位置。
/// 字數不同或改動超過 [`MAX_CHANGED_CHARS`] 個字時全部不採用；改動不在任何位置上，或改成的字詞
/// 不在該位置的候選中時，忽略那一處。
pub(crate) fn parse_fixes(raw: &str, composed: &str, slots: &[FixSlot]) -> Vec<Fix> {
    let from: Vec<char> = composed.chars().collect();
    let Some(to) = corrected_sentence(raw, from.len()) else {
        return Vec::new();
    };
    if from.iter().zip(&to).filter(|(a, b)| a != b).count() > MAX_CHANGED_CHARS {
        return Vec::new();
    }
    slots
        .iter()
        .filter_map(|slot| {
            let end = slot.start + slot.text.chars().count();
            let text: String = to.get(slot.start..end)?.iter().collect();
            (text != slot.text && slot.alts.iter().any(|a| a.text == text)).then(|| Fix {
                start: slot.start,
                from: slot.text.clone(),
                to: text,
                source: FixSource::Ai,
            })
        })
        .collect()
}

/// 模型輸出中校對後的句子（第一個有內容的行），字數要剛好是 `len`。模型有時會照例子的格式加上「原句」→、
/// 引號或句號：字數不對時才去掉這些再比，原句自己的引號與標點不會被誤刪。
fn corrected_sentence(raw: &str, len: usize) -> Option<Vec<char>> {
    let line = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("```"))?;
    let answer = line.rsplit('→').next().unwrap_or(line).trim();
    let bare = answer
        .strip_prefix('「')
        .and_then(|s| s.strip_suffix('」'))
        .unwrap_or(answer);
    [line, answer, bare]
        .into_iter()
        .flat_map(|s| [s, s.strip_suffix('。').unwrap_or(s)])
        .map(|s| s.chars().collect::<Vec<char>>())
        .find(|s| s.len() == len)
}

/// 去掉開頭的空白與省略號（`…`、`⋯`、兩個以上的 `.`）。模型有時用省略號表示「接在前面之後」，
/// 學習紀錄寫入與讀檔時用它清理。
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

/// 測試用 provider：延遲一段時間後回傳固定結果，並記錄收到的請求。
#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use std::sync::Mutex;
    use std::time::Duration;

    pub struct MockProvider {
        pub delay: Duration,
        pub result: Result<Vec<String>, AiError>,
        pub calls: Arc<Mutex<Vec<CompletionRequest>>>,
        /// 錯字修正回傳的結果（預設沒有修正）與收到的請求。
        pub fixes: Result<Vec<Fix>, AiError>,
        pub corrections: Arc<Mutex<Vec<CorrectionRequest>>>,
        /// 斷詞時模型的輸出（預設空的，會解析失敗）。
        pub segments: String,
        /// 收到的斷詞句子。
        pub segmented: Arc<Mutex<Vec<String>>>,
    }

    impl MockProvider {
        pub fn new(delay_ms: u64, texts: &[&str]) -> Self {
            Self {
                delay: Duration::from_millis(delay_ms),
                result: Ok(texts.iter().map(|t| t.to_string()).collect()),
                calls: Arc::default(),
                fixes: Ok(Vec::new()),
                corrections: Arc::default(),
                segments: String::new(),
                segmented: Arc::default(),
            }
        }
    }

    impl AiProvider for MockProvider {
        fn complete(&self, req: CompletionRequest) -> BoxFuture<Result<Vec<String>, AiError>> {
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

        fn segment(&self, sentence: String) -> BoxFuture<Result<Vec<String>, AiError>> {
            let delay = self.delay;
            self.segmented.lock().unwrap().push(sentence.clone());
            let result = parse_segments(&self.segments, &sentence);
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

    #[test]
    fn parses_json_array_with_surrounding_text() {
        let raw = "好的：\n```json\n[\"室\", \"記錄\"]\n```";
        assert_eq!(parse_candidates(raw), ["室", "記錄"]);
    }

    #[test]
    fn falls_back_to_lines() {
        let raw = "1. 「室」\n2、記錄\n- \"時間\",\n\n";
        assert_eq!(parse_candidates(raw), ["室", "記錄", "時間"]);
    }

    #[test]
    fn truncated_json_falls_back_to_lines() {
        // max_tokens 截斷時沒有結尾的 ]。
        let raw = "[\n\"記錄\",\n\"時";
        assert_eq!(parse_candidates(raw), ["記錄", "時"]);
    }

    fn index() -> AssocIndex {
        AssocIndex::from_dictionary(&crate::engine::bopomofo::Dictionary::parse(
            "ㄅ 我 -2.5\nㄅ 想要 -3.9\nㄅ 訂 -4.2\nㄅ 位 -3.1\nㄅ 訂位 -5.5\n\
             ㄅ 開會 -4.5\nㄅ 會 -2.6\nㄅ 議 -3.4\nㄅ 會議 -3.7\n",
        ))
    }

    fn clean(raw: &[&str], typed: &str) -> Vec<String> {
        let filter = WordFilter::parse("視頻\n視頻會議\n短信\n", "边\n软\n");
        let raw = raw.iter().map(|t| t.to_string()).collect();
        clean_candidates(raw, typed, &index(), &filter)
    }

    /// 簡體字與大陸用語（本身是，或接在已輸入的字後面才是）丟掉，其他照常。
    #[test]
    fn clean_drops_simplified_and_mainland_words() {
        assert_eq!(clean(&["那边", "短信", "那邊"], "客戶"), ["那邊"]);
        assert_eq!(clean(&["頻", "視頻", "窗", "野"], "他看視"), ["窗", "野"]);
        assert_eq!(clean(&["會議", "很多"], "這個視頻"), ["很多"]);
        assert_eq!(clean(&["更新"], "这个软"), ["更新"], "已輸入的簡體字不影響");
    }

    #[test]
    fn clean_drops_duplicates_punctuation_and_long_items() {
        assert_eq!(
            clean(
                &[
                    "時間",
                    "時間",
                    "…改期。",
                    "「取消」",
                    "好，謝謝",
                    "",
                    "，",
                    "一二三四五六",
                    "一二三四五六七"
                ],
                "今天下午的會議"
            ),
            ["時間", "改期", "取消", "一二三四五六"]
        );
    }

    #[test]
    fn clean_strips_echoed_text() {
        assert_eq!(
            clean(&["會議室", "的會議記錄", "會議"], "下午的會議"),
            ["室", "記錄"]
        );
    }

    #[test]
    fn single_char_echo_is_stripped_only_when_it_forms_a_word() {
        assert_eq!(clean(&["訂位"], "我想要訂"), ["位"]);
        // 「訂好」不是詞庫的詞：當成正常的接續。
        assert_eq!(clean(&["訂好"], "我想要訂"), ["訂好"]);
        // 「會」是「開會」的一部分，不可剩下「議」。
        assert_eq!(clean(&["會議"], "開會"), ["會議"]);
    }

    #[test]
    fn trim_ellipsis_keeps_single_dot_and_inner_ellipsis() {
        assert_eq!(trim_ellipsis(" ..…好的"), "好的");
        assert_eq!(trim_ellipsis(".com"), ".com");
        assert_eq!(trim_ellipsis("好…的"), "好…的");
    }

    fn correction_request() -> CorrectionRequest {
        use crate::engine::{Alt, AltKind};
        let alt = |t: &str| Alt {
            text: t.into(),
            kind: AltKind::Homophone,
        };
        CorrectionRequest {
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
    fn correction_prompt_asks_for_whole_sentence_and_appends_habits() {
        let mut req = correction_request();
        let (system, user) = correction_prompt(&req);
        assert_eq!(user, "「我再家裡」→");
        assert!(system.ends_with("「你先坐一下」→ 你先坐一下"), "{system}");
        let habit = |from: &str, to: &str| Habit {
            from: from.into(),
            to: to.into(),
            ..Default::default()
        };
        req.habits = vec![habit("再說", "在說"), habit("再家", "在家")];
        let (with_habits, user) = correction_prompt(&req);
        assert_eq!(user, "「我再家裡」→");
        assert_eq!(
            with_habits.strip_prefix(&system),
            Some("\n「再說」→ 在說\n「再家」→ 在家")
        );
    }

    #[test]
    fn parse_segments_accepts_only_the_same_sentence() {
        let ok = |raw: &str| parse_segments(raw, "明天在家").ok();
        let want = Some(vec!["明天".to_string(), "在家".to_string()]);
        assert_eq!(ok("明天/在家"), want);
        assert_eq!(ok("「明天在家」→ 明天/在家\n說明"), want);
        assert_eq!(ok("「明天/在家」"), want);
        assert_eq!(ok("明天/在家/"), want);
        assert_eq!(ok("明天/在"), None, "漏字");
        // Apple 內建模型實際的回答：結尾多一個「/」、漏了「嗎」。
        assert!(parse_segments("他/跑/得/快/", "他跑得很快").is_err());
        assert!(parse_segments("你/可以/先/看/文件", "你可以先看文件嗎").is_err());
        assert_eq!(ok("明天/再家"), None, "換字");
        assert_eq!(ok(""), None);
        assert!(
            parse_segments("我們明天在家工作", "我們明天在家工作").is_err(),
            "沒斷開"
        );
        let own = parse_segments("「好」/→/在", "「好」→在").unwrap();
        assert_eq!(own.concat(), "「好」→在", "句子自己的引號與箭頭");
    }

    fn fixes(raw: &str, composed: &str, slots: &[FixSlot]) -> Vec<(usize, String)> {
        parse_fixes(raw, composed, slots)
            .into_iter()
            .map(|f| (f.start, f.to))
            .collect()
    }

    #[test]
    fn parse_fixes_compares_whole_sentence() {
        let req = correction_request();
        let want = [Fix {
            start: 1,
            from: "再".into(),
            to: "在".into(),
            source: FixSource::Ai,
        }];
        for raw in [
            "我在家裡",
            "\n我在家裡\n\n（把再改成在）",
            "「我在家裡」",
            "我在家裡。",
            "「我再家裡」→ 我在家裡",
            "```\n我在家裡\n```",
        ] {
            assert_eq!(parse_fixes(raw, "我再家裡", &req.slots), want, "{raw}");
        }
        for raw in [
            "",
            "我再家裡",     // 沒有改
            "我在家",       // 字數不同
            "我現在在家裡", // 字數不同
            "他在佳哩",     // 改動太多
            "我才家裡",     // 不在候選中
        ] {
            assert!(parse_fixes(raw, "我再家裡", &req.slots).is_empty(), "{raw}");
        }
        // 沒有列為可修正位置的改動（裡→里）忽略，其他照收。
        assert_eq!(
            fixes("我在家里", "我再家裡", &req.slots),
            [(1, "在".into())]
        );
    }

    #[test]
    fn parse_fixes_keeps_original_punctuation_and_matches_word_slots() {
        use crate::engine::{Alt, AltKind};
        let slot = |start: usize, text: &str, to: &str| FixSlot {
            start,
            text: text.into(),
            alts: vec![Alt {
                text: to.into(),
                kind: AltKind::Homophone,
            }],
        };
        // 原句自己的引號與句號要算進位置。
        let slots = [slot(2, "再", "在")];
        assert_eq!(
            fixes("「我在家。」", "「我再家。」", &slots),
            [(2, "在".into())]
        );
        assert_eq!(fixes("我在", "「我再家。」", &slots), []);
        // 注音的位置可能是多字詞：整個詞要在候選中。
        let slots = [slot(1, "知到", "知道")];
        assert_eq!(fixes("我知道了", "我知到了", &slots), [(1, "知道".into())]);
        assert_eq!(fixes("我直到了", "我知到了", &slots), []);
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
    fn system_prompt_states_count_and_shows_examples() {
        // 少於例子的個數時照例子要 5 個，比較多時照要求。
        for (n, asked) in [(3, 5), (7, 7)] {
            let p = system_prompt(n);
            let count = format!("只輸出 {asked} 個不同的詞的 JSON 字串陣列。\n例子：\n");
            assert!(p.contains(&count), "{p}");
        }
        let p = system_prompt(3);
        assert!(p.contains("「麻煩你」→ [\"了\",\"幫我\""), "{p}");
    }

    #[test]
    fn user_prompt_lists_examples_and_background_before_input() {
        let mut req = CompletionRequest {
            context: "今天".into(),
            preedit: "天氣".into(),
            ..Default::default()
        };
        assert_eq!(user_prompt(&req), "「今天天氣」→");
        req.background = "昨天下雨\n路很滑".into();
        req.examples = vec![("昨天天氣".into(), "很好".into())];
        assert_eq!(
            user_prompt(&req),
            "使用者在類似情境接的詞（參考用詞）：\n「昨天天氣」之後接「很好」\n\n\
             稍早的內容（只供參考主題，不要接在它後面）：\n昨天下雨\n路很滑\n\n\
             「今天天氣」→"
        );
    }
}
