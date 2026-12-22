//! 輸入工作階段：把輸入引擎、上下文快取與 AI 建議串起來。外殼每個按鍵只呼叫 [`Session::handle_key`]，
//! AI 結果經 callback 回到外殼後，在主執行緒呼叫 [`Session::on_suggestions`]。
//!
//! AI 請求的上下文 =（前文, 目前這段）+ 引擎的 [`Engine::composed_text`]（注音組好的句子，不含未完成的
//! 注音符號；字根表的字根不送）。建議是接在「已送出文字 + 組好的句子」之後的續寫。
//! - 外殼讀得到 App 中游標前的文字時（[`Session::set_text_before`]）用它，以最後一個換行切成前文與
//!   目前這段；讀不到時用上下文快取的段落（見 [`crate::context`]）。合計不超過 profile 的 `context_chars`。
//! - 學習紀錄的查詢與回合用「目前這段 + 組好的句子」，不帶前文。
//!
//! 建議最多 [`MAX_SHOWN`] 個，外殼顯示在候選窗的第二行。按鍵規則（有建議時才生效，其餘交給引擎）：
//! - Option+1..3：帶入第 N 個建議的全部。組字中（候選窗開著、有未完成的符號也可以）先送出
//!   組好的句子（不含未完成的符號或字根，同 [`Session::flush`]），再帶入。
//! - Esc：沒在組字時取消建議；組字中交給引擎。
//! - Tab 留給錯字修正（見下方），和建議無關；沒有修正標示時交給引擎（引擎不吃就交給 App）。
//!
//! 送出（含帶入建議）的文字都記入上下文快取。每個按鍵後，比對「這次送出的文字 + 新的組好句子」是否
//! 以建議所接的那段組好句子開頭：是就把多出來的部分當成已輸入，推進建議（例如按 Enter 送出組好的句子
//! 時建議保留）；否則清掉建議。
//! 沒有建議時，要送的請求內容（快取 + 組好的句子）有變才（重新）排程；只動未完成符號不觸發。
//!
//! 學習（見 [`crate::learn`]）：顯示建議時開始一個「建議回合」，記下使用者接下去的內容。
//! - 帶入或打字吻合建議時繼續；建議用完（整個帶入或打完）時結束，記為選取。
//! - 打的和建議不同或按 Esc 時標成分歧，之後送出的文字繼續收集，到句末標點（。！？；換行）
//!   或收滿 30 字才結束，記為自行輸入（回合中用 Tab 帶入過則仍記為選取）。
//! - 交給 App 的非文字鍵（Enter、方向鍵…）、`reset`、`set_app`、新的建議出現時也結束回合；
//!   交給 App 的 Backspace（改已送出的文字）把回合丟掉，不記錄。組字中的 Backspace 不影響。
//! - 結束時接下去的內容至少 2 字才記錄；顯示過、但和它不互為前綴的建議記為略過。
//! - 安全輸入、黑名單 App、學習關閉時不記錄也不使用。
//! - 回合結束時也累計統計（[`crate::learn::LearnStats`]）：顯示過本機候選／AI 建議各算一次；
//!   分歧前已有至少 2 字吻合某個候選（Tab、Shift+Tab 帶入或打字吻合）就算採用，依最後吻合的候選
//!   來源計入本機或 AI。交給 App 的 Backspace 丟掉的回合仍累計統計，只是不寫入紀錄。
//!
//! 學習紀錄的用法：AI 結果排序加權、放進 prompt 當範例（雲端 profile 要另外開啟），以及本機候選：
//! 沒有建議時，紀錄的 prefix 與已輸入結尾相同至少 4 字、而且被選取過或自己打過至少 2 次，
//! 就不等 AI 立即顯示；AI 結果回來時和本機候選一起排序合併（和本機候選同一句的算本機）。
//! 沒有 AI profile 時本機候選照樣顯示。回應的 `local` 標出哪些建議是本機候選，給外殼標示。
//!
//! 詞語檔的詞（[`Session::set_words`]，見 [`crate::words`]）用在建議預測：
//! - 本機候選：已輸入結尾（至少 2 字）是某個詞的開頭時，詞剩下的部分最多 [`WORD_COMPLETIONS_MAX`] 個，
//!   和學習紀錄的本機候選一起排序（學習關閉時也有；統計算本機候選）。
//! - 排序：候選含詞，或和已輸入結尾接成詞時加分（見 [`rank`]）。
//! - prompt：可以補完的詞與上下文中出現的詞（[`CompletionRequest::vocab`]）。雲端 profile 只帶內建詞，
//!   使用者詞和範例一樣要開啟 `learning_to_cloud`。
//!
//! 錯字修正（`[correction]` 開啟時，見 [`crate::correct`]）：
//! - 組好的句子改變時：重新做本機判斷（詞語來自 [`Session::set_phrases`] 與學習紀錄），丟掉舊的
//!   AI 修正，並排程新的 AI 修正（`use_ai` 開啟、有可用的 AI profile、句子至少 2 字、有可修正的位置）。
//!   AI 的隱私規則和續寫相同：排除的 App／欄位、不可用雲端時沒有 AI profile，就不送。
//! - 修正分組（[`Choice`]）：一個修正，加上修同一個錯的另一個選擇（本機規則找到的，或衝突的 AI 修正）。
//! - AI 修正回來時，generation 與組好的句子都沒變才合併：動到本機修正（或它的另一個選擇）位置的 AI 修正
//!   不蓋掉本機的，那組還沒有另一個選擇時當另一個選擇，否則丟掉；其他的自成一組。
//! - 回應的 `marks` 是要標示的修正（含 `alt`），依位置排序；位置以 preedit 的字元計
//!   （未完成的符號／字根插在游標前，之後的位置跟著位移）。`fix_selected` 是 Tab 選到的修正。
//! - 按鍵（有標示、候選窗沒開、沒有未完成的符號或字根時）：
//!   - Tab／Shift+Tab：在所有修正（每組的修正與另一個選擇排成一列）之間往後／往前巡迴選擇，一開始沒有選。
//!   - Enter：有選到時套用它，同組的另一個選擇一起拿掉，其他組留著（位置跟著字數變化位移），不送出；
//!     沒選時照常交給引擎（送出句子）。
//!   - Esc：清掉全部標示，句子沒變就不再標示。
//! - 套用後句子沒變就不再重新判斷。套用修正不算帶入建議。
//! - 標示只留對引擎目前可修正位置仍成立的修正（修正不成立而另一個選擇成立時改標另一個）：候選窗關閉後
//!   （改選成同一個字詞時句子沒變，但該位置已固定）、AI 修正合併後、按 Tab 與 Enter 時都會重新檢查。
//! - Enter 或 Esc 處理修正時會取消進行中的 AI 修正請求。有未完成的符號或字根時，Esc 照舊先交給引擎清掉它們。
//!
//! 失焦收尾用 [`Session::flush`]：只送出組好的句子（不含未完成的符號或字根），記入上下文快取。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::runtime::Handle;

use crate::ai::scheduler::{OnResult, Scheduler};
use crate::ai::{
    AiError, AiProvider, CompletionRequest, CorrectionRequest, MAX_EXAMPLES, MAX_HABIT_HINTS,
    MAX_LOCAL_EXAMPLES, MAX_VOCAB, MIN_EXAMPLE_COMMON, Suggestion, build_provider, rank::rank,
};
use crate::config::{AiProfile, Config, DEFAULT_CONTEXT_CHARS, LengthPref, ProviderKind};
use crate::context::{ContextCache, split_context};
use crate::correct::{
    AutoRule, Choice, FixHabits, Habit, PhraseSet, auto_fixes, char_pair, local_fixes,
    parse_auto_rules,
};
use crate::engine::{Engine, EngineResponse, Fix, Key};
use crate::learn::{
    Hit, LearnStore, MAX_PREFIX_CHARS, MAX_TEXT_CHARS, MIN_TEXT_CHARS, Signal, clip, save_later,
    tail,
};
use crate::words::{Source, WordIndex};

/// 本機候選：prefix 與已輸入結尾至少要有幾個字相同。
const LOCAL_MIN_COMMON: usize = 4;
/// 本機候選最多幾個。
const LOCAL_MAX: usize = 3;
/// 詞語檔的補完最多幾個當本機候選。
const WORD_COMPLETIONS_MAX: usize = 2;
/// 最多顯示幾個建議（候選窗第二行，Option+1..3 帶入）。
pub const MAX_SHOWN: usize = 3;
/// 分歧前吻合候選至少幾個字才算採用（統計用）。
const ADOPT_MIN_CHARS: usize = 2;
/// 分歧後收集自行輸入內容時，遇到這些字元就結束回合。
const SENTENCE_END: [char; 5] = ['。', '！', '？', '；', '\n'];

/// 和按鍵一起送進來的修飾鍵。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    /// macOS Option（Windows 對應 Alt）。
    pub option: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionResponse {
    /// 引擎回應；帶入建議時 `commit` 是帶入的文字。
    pub engine: EngineResponse,
    /// 目前的建議（最多 [`MAX_SHOWN`] 個），每個建議是剩下尚未帶入的分段；空表示沒有建議。
    pub suggestions: Vec<Vec<String>>,
    /// 和 `suggestions` 同順序：是否為本機候選（學習紀錄或詞語檔的補完，不是 AI 給的）。
    pub local: Vec<bool>,
    /// 組字區中自動改過的字（外殼加虛底線並列出「已改」，Esc 復原），依位置排序。
    pub auto: Vec<AutoMark>,
    /// 組字區中要標示的錯字修正，依位置排序。
    pub marks: Vec<Mark>,
    /// Tab 選到的修正：依序攤開 `marks` 的每個修正與它的 `alt` 後的索引；`None` 表示還沒選。
    pub fix_selected: Option<usize>,
    /// preedit 中要特別標示的字（字元位置、長度），見 [`Engine::focus`]。
    pub focus: Option<(usize, usize)>,
    /// 候選窗的選字鍵，見 [`Engine::select_keys`]。
    pub select_keys: String,
    /// 目前的 App 在 `[display] inline_apps` 中：游標不在最後時，外殼在組字文字的游標處放「│」。
    pub inline: bool,
}

/// 一個自動改過的字：preedit 中從第 `start` 個字元起的 `len` 個字元，原本是 `from`。
#[derive(Debug, Clone, PartialEq)]
pub struct AutoMark {
    pub start: usize,
    pub len: usize,
    pub from: String,
}

/// 單字位置要多列的候選（見 [`Engine::fix_slots_with`]）：常修正的錯字與自動改字規則要換成的字。
fn extra_targets<'a>(
    habits: &'a FixHabits,
    rules: &'a [AutoRule],
) -> impl Fn(char) -> Vec<char> + 'a {
    move |c| {
        let mut out = habits.targets(c);
        for (a, b) in rules.iter().flat_map(AutoRule::pairs) {
            if a == c && !out.contains(&b) {
                out.push(b);
            }
        }
        out
    }
}

/// 把修正套進句子：`start` 起的字對得上 `from` 時換成 `to`，否則 `None`。
fn applied(text: &str, f: &Fix) -> Option<String> {
    let mut chars: Vec<char> = text.chars().collect();
    let end = f.start + f.from.chars().count();
    if chars.get(f.start..end)?.iter().copied().ne(f.from.chars()) {
        return None;
    }
    chars.splice(f.start..end, f.to.chars());
    Some(chars.into_iter().collect())
}

/// 一個錯字修正標示：preedit 中從第 `start` 個字元起的 `len` 個字元建議換成 `to`；
/// `alt` 是修同一個錯的另一種改法，可能在另一個位置。`habit` 表示這是使用者常修正的錯字
/// （外殼標「常錯」）。
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub start: usize,
    pub len: usize,
    pub to: String,
    pub alt: Option<Box<Mark>>,
    pub habit: bool,
}

/// 一個建議回合：從顯示建議起，到使用者接下去的內容告一段落，結束時寫入學習紀錄。
struct Episode {
    /// 出建議時已輸入文字（上下文 + 組好的句子）的結尾。
    prefix: String,
    /// 顯示過的建議（完整文字）與是否為本機候選。
    shown: Vec<(String, bool)>,
    /// 回合開始時的組好句子；建議接在它之後。
    base: String,
    /// 回合開始後送出的文字。
    committed: String,
    /// 回合中用 Tab 帶入過建議。
    tab: bool,
    /// 打的內容和建議不同，或按了 Esc。
    diverged: bool,
    /// 分歧前吻合候選的字數，與最後吻合的候選是否為本機候選（統計用）。
    adopted_chars: usize,
    adopted_local: bool,
}

impl Episode {
    /// 回合開始後接下去的內容 = 送出的文字 + 目前組好的句子，去掉開頭的 `base`；
    /// 使用者改掉了 `base`（prefix 已不可靠）時回傳 `None`。
    fn taken(&self, composed: &str) -> Option<String> {
        format!("{}{composed}", self.committed)
            .strip_prefix(self.base.as_str())
            .map(str::to_string)
    }
}

struct ActiveAi {
    profile_name: String,
    profile: AiProfile,
    scheduler: Scheduler,
}

pub struct Session {
    engine: Box<dyn Engine>,
    ime: String,
    config: Config,
    context: ContextCache,
    /// 外殼讀到的 App 中游標前的文字（組字開始前讀）；`None` 表示讀不到，改用上下文快取。
    /// 之後送出的文字、交給 App 的 Backspace 與 Enter 跟著更新，同一個按鍵內排程的請求才正確。
    text_before: Option<String>,
    /// AI 在哪個 runtime 執行、結果交給誰；`None` 表示不使用 AI。
    ai_runtime: Option<(Handle, OnResult)>,
    ai: Option<ActiveAi>,
    app: String,
    secure: bool,
    /// 使用者暫停 AI（本次工作階段）。
    ai_paused: bool,
    generation: u64,
    /// 已排程或進行中、尚未收到結果的請求；內容相同時不重排程。
    pending: Option<CompletionRequest>,
    preedit: String,
    /// preedit 中的游標（字元數）。
    cursor: usize,
    /// 引擎候選窗是否開著。
    candidates_open: bool,
    /// 建議所接的組好句子（上一次按鍵後的 `composed_text`）。
    base: String,
    suggestions: Vec<Vec<String>>,
    /// 和 `suggestions` 平行：是否為本機候選。
    suggestion_local: Vec<bool>,
    /// 沒有使用 AI 時的原因，給 [`Session::ai_status`] 顯示。
    ai_off: String,
    /// 目前 profile 最近一次收到的結果摘要；換 profile 時清掉。
    last_outcome: Option<String>,
    /// 最近一次排程請求的時間，用來估計耗時（tokio 的時鐘，測試暫停時間時也準）。
    requested_at: Option<tokio::time::Instant>,
    /// 學習紀錄，多個工作階段（注音、字根表）共用。
    learn: Arc<Mutex<LearnStore>>,
    episode: Option<Episode>,
    /// 目前的建議只有本機候選（AI 結果還沒回來）；AI 結果回來時合併。
    local_only: bool,
    /// 上次找本機候選時的已輸入文字；沒變就不再找，Esc 取消的本機候選不會在下個按鍵又出現。
    local_for: String,
    /// 錯字修正用的已知詞語（注音詞庫），多個工作階段共用。
    phrases: Arc<PhraseSet>,
    /// 詞語檔的詞（建議預測用），多個工作階段共用。
    words: Arc<WordIndex>,
    /// 目前標示的錯字修正（每組是一個修正與它的另一個選擇），依位置排序。
    fixes: Vec<Choice>,
    /// Tab 選到的修正：[`Session::options`] 中的索引；`None` 表示還沒選。
    fix_selected: Option<usize>,
    /// 按 Esc 取消標示（或套用修正）時的組好句子；句子沒變就不再標示。
    dismissed: String,
    /// 上一個按鍵是 Backspace（引擎處理的），用來認出「刪掉最後一個字再打」。
    backspace: bool,
    /// 刪掉組好句子最後一個字之前的句子：接著在同一個位置打了另一個字，就記成常修正的錯字。
    retype: Option<String>,
    /// 自動改過、還沒送出的字（`from` 是原本的，`to` 是改成的；位置在 `base` 中）。
    auto: Vec<Fix>,
    /// 最新一次錯字修正請求的 generation 與當時組好的句子。
    correct_generation: u64,
    correct_for: String,
}

impl Session {
    pub fn new(
        engine: Box<dyn Engine>,
        ime: &str,
        config: Config,
        ai_runtime: Option<(Handle, OnResult)>,
    ) -> Self {
        let context = ContextCache::from_privacy(&config.privacy);
        let mut s = Self {
            engine,
            ime: ime.to_string(),
            config,
            context,
            text_before: None,
            ai_runtime,
            ai: None,
            app: String::new(),
            secure: false,
            ai_paused: false,
            generation: 0,
            pending: None,
            preedit: String::new(),
            cursor: 0,
            candidates_open: false,
            base: String::new(),
            suggestions: Vec::new(),
            suggestion_local: Vec::new(),
            ai_off: String::new(),
            last_outcome: None,
            requested_at: None,
            learn: Arc::new(Mutex::new(LearnStore::in_memory())),
            episode: None,
            local_only: false,
            local_for: String::new(),
            phrases: Arc::new(PhraseSet::default()),
            words: Arc::new(WordIndex::default()),
            fixes: Vec::new(),
            fix_selected: None,
            dismissed: String::new(),
            backspace: false,
            retype: None,
            auto: Vec::new(),
            correct_generation: 0,
            correct_for: String::new(),
        };
        s.apply_learn_limits();
        s.set_app("", false);
        s
    }

    /// 換成共用的學習紀錄（預設是只放記憶體的空紀錄），並套用目前設定的上限。
    pub fn set_learn_store(&mut self, store: Arc<Mutex<LearnStore>>) {
        self.episode = None;
        self.learn = store;
        self.apply_learn_limits();
    }

    /// 換成共用的錯字修正詞語（預設是空的）。
    pub fn set_phrases(&mut self, phrases: Arc<PhraseSet>) {
        self.phrases = phrases;
    }

    /// 換成共用的詞語檔索引（預設是空的）。
    pub fn set_words(&mut self, words: Arc<WordIndex>) {
        self.words = words;
    }

    fn apply_learn_limits(&self) {
        let p = &self.config.privacy;
        self.learn.lock().unwrap().set_limits(
            p.learning_max_entries,
            p.learning_retention_days,
            unix_now(),
        );
    }

    /// 切換目前的 App 或欄位狀態（`secure` 為安全輸入／密碼欄位）。重新決定 AI profile，並清掉建議。
    pub fn set_app(&mut self, app: &str, secure: bool) {
        self.finish_episode();
        self.text_before = None;
        self.app = app.to_string();
        self.secure = secure;
        self.clear_suggestions();
        self.cancel_correction();
        let resolved = if self.ai_paused {
            Err("已暫停（本次工作階段）".to_string())
        } else if self.context.is_excluded(app, secure) {
            Err("密碼欄位、安全輸入或黑名單 App".to_string())
        } else {
            self.config
                .resolve(&self.ime, app)
                .map_err(|e| e.to_string())
        };
        let (name, profile) = match resolved {
            Ok(r) => r,
            Err(reason) => {
                self.ai = None;
                self.ai_off = reason;
                return;
            }
        };
        if self.ai.as_ref().is_some_and(|a| a.profile_name == name) {
            return;
        }
        let (name, profile) = (name.to_string(), profile.clone());
        self.last_outcome = None;
        // 建立失敗（例如缺 API key）就不使用 AI，打字不受影響；原因留給 ai_status 顯示。
        self.ai = match build_provider(&profile) {
            Ok(p) => self.start_ai(name, profile, p),
            Err(e) => {
                self.ai_off = e.to_string();
                None
            }
        };
        if self.ai.is_none() && self.ai_runtime.is_none() {
            self.ai_off = "沒有 AI 執行環境".to_string();
        }
    }

    /// 一行 AI 狀態，給外殼的選單顯示：目前的 profile 與最近一次結果，或沒有使用 AI 的原因。
    pub fn ai_status(&self) -> String {
        let Some(ai) = &self.ai else {
            return format!("AI 未使用：{}", self.ai_off);
        };
        let last = self.last_outcome.as_deref().unwrap_or("還沒有結果");
        let model = match ai.profile.provider {
            ProviderKind::Apple => "Apple 內建模型",
            _ => &ai.profile.model,
        };
        format!("AI：{}（{model}）・{last}", ai.profile_name)
    }

    fn start_ai(
        &self,
        profile_name: String,
        profile: AiProfile,
        provider: Arc<dyn AiProvider>,
    ) -> Option<ActiveAi> {
        let (runtime, on_result) = self.ai_runtime.clone()?;
        let scheduler = Scheduler::new(
            runtime,
            provider,
            Duration::from_millis(profile.debounce_ms),
            Duration::from_millis(profile.timeout_ms),
            on_result,
        );
        Some(ActiveAi {
            profile_name,
            profile,
            scheduler,
        })
    }

    /// 換成新的設定（設定視窗存檔後），以目前的 App／欄位重新決定 AI profile 並清掉建議；
    /// 暫停狀態與上下文快取保留。同名 profile 內容可能改了，所以先丟掉現有的 provider 再重建。
    pub fn set_config(&mut self, config: Config) {
        self.context.set_privacy(&config.privacy);
        self.config = config;
        self.apply_learn_limits();
        self.fixes.clear();
        self.fix_selected = None;
        self.ai = None;
        let app = self.app.clone();
        self.set_app(&app, self.secure);
    }

    /// 目前的設定。
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// 目前的輸入法 id（例如 `bopomofo`、`cin:<字根表 id>`）。
    pub fn ime(&self) -> &str {
        &self.ime
    }

    /// 換成另一個輸入法 id（例如字根表換表後的 `cin:<id>`），以目前的 App／欄位重新決定 AI profile。
    pub fn set_ime(&mut self, ime: &str) {
        self.ime = ime.to_string();
        let app = self.app.clone();
        self.set_app(&app, self.secure);
    }

    /// 換掉輸入引擎（例如字根表換表），清掉組字狀態與建議。
    pub fn set_engine(&mut self, engine: Box<dyn Engine>) {
        self.engine = engine;
        self.reset();
    }

    /// 暫停或恢復 AI。暫停時停掉排程並清掉建議，上下文快取照常記錄。
    pub fn set_ai_paused(&mut self, paused: bool) {
        self.ai_paused = paused;
        let app = self.app.clone();
        self.set_app(&app, self.secure);
    }

    /// 清除組字狀態與建議（例如焦點切換時），不送出任何文字；上下文快取保留。
    pub fn reset(&mut self) {
        self.finish_episode();
        self.text_before = None;
        self.engine.reset();
        self.preedit.clear();
        self.cursor = 0;
        self.candidates_open = false;
        self.base.clear();
        self.clear_suggestions();
        self.fixes.clear();
        self.fix_selected = None;
        self.dismissed.clear();
        self.retype = None;
        self.auto.clear();
        self.cancel_correction();
    }

    /// 只留下句子中仍是改後文字的自動改字（在它前面插入或刪掉字之後就對不上，不能再復原）。
    fn retain_valid_auto(&mut self) {
        let chars: Vec<char> = self.base.chars().collect();
        self.auto.retain(|f| {
            let end = f.start + f.to.chars().count();
            chars
                .get(f.start..end)
                .is_some_and(|w| w.iter().copied().eq(f.to.chars()))
        });
    }

    /// Esc：把自動改過的字全部改回原本的（改回的位置固定，不再自動改），已記過的常修正錯字各記一次拒絕。
    fn revert_auto(&mut self) -> SessionResponse {
        let back: Vec<Fix> = std::mem::take(&mut self.auto)
            .into_iter()
            .map(|f| Fix {
                start: f.start,
                from: f.to,
                to: f.from,
                source: f.source,
            })
            .collect();
        let before = self.base.clone();
        let r = self.engine.revert_fixes(&back);
        self.engine.take_reselection();
        self.preedit = r.preedit.clone();
        self.cursor = r.cursor;
        self.base = self.engine.composed_text();
        for f in &back {
            if let Some(original) = applied(&before, f) {
                self.learn_fix(&original, &before, false);
            }
        }
        self.fixes.clear();
        self.fix_selected = None;
        self.cancel_correction();
        self.dismissed = self.base.clone();
        self.respond(EngineResponse {
            consumed: true,
            ..r
        })
    }

    /// 自動改過的字在 preedit 中的位置（見 [`Session::preedit_range`]）。
    fn auto_marks(&self) -> Vec<AutoMark> {
        if self.preedit.is_empty() {
            return Vec::new();
        }
        self.auto
            .iter()
            .map(|f| {
                let (start, len) = self.preedit_range(f.start, f.to.chars().count());
                AutoMark {
                    start,
                    len,
                    from: f.from.clone(),
                }
            })
            .collect()
    }

    /// `base` 中從 `start` 起 `len` 個字在 preedit 中的位置：preedit 在游標處多了未完成的符號或字根，
    /// 游標之後的位置往後移，橫跨游標的範圍把它們包進去。
    fn preedit_range(&self, start: usize, len: usize) -> (usize, usize) {
        let pending = self
            .preedit
            .chars()
            .count()
            .saturating_sub(self.base.chars().count());
        let at = self.cursor.saturating_sub(pending);
        if start >= at {
            (start + pending, len)
        } else if at < start + len {
            (start, len + pending)
        } else {
            (start, len)
        }
    }

    /// 焦點離開時收尾：送出組好的句子（不含未完成的符號或字根）並記入上下文快取，清除組字狀態，
    /// 回傳外殼要送進 App 的文字。
    pub fn flush(&mut self) -> String {
        let text = self.engine.flush();
        self.preedit.clear();
        self.cursor = 0;
        self.candidates_open = false;
        self.on_text(&text);
        text
    }

    /// 外殼讀到的 App 中游標前的文字；`None` 或空字串時改用上下文快取。不寫入快取。
    pub fn set_text_before(&mut self, text: Option<String>) {
        // 空字串視同讀不到：之後送出的文字不接在它後面，免得只剩剛送出的字、蓋掉快取。
        self.text_before = text.filter(|t| !t.is_empty());
    }

    /// 目前的（前文, 目前這段）：有游標前文就用它，否則用上下文快取；合計不超過 profile 的
    /// `context_chars`（沒有 AI profile 時用預設值）。
    fn split_context(&mut self) -> (String, String) {
        let limit = self
            .ai
            .as_ref()
            .map_or(DEFAULT_CONTEXT_CHARS, |a| a.profile.context_chars);
        match self.text_before.as_deref() {
            Some(text) => split_context(text, limit),
            None => self.context.recent_split(&self.app, Instant::now(), limit),
        }
    }

    /// 清除所有上下文快取與目前的建議。
    pub fn clear_context(&mut self) {
        self.context.clear_all();
        self.episode = None;
        self.clear_suggestions();
    }

    /// 學習紀錄清除後呼叫：丟掉進行中的回合（不寫入）與目前的建議（可能是清除前學到的本機候選），
    /// 上下文快取不動。
    pub fn discard_learning(&mut self) {
        self.episode = None;
        self.clear_suggestions();
    }

    /// 最新一次 AI 請求的 generation；[`Session::on_suggestions`] 只接受這一代的結果。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 收到 AI 結果。不是最新一代、出錯或排序後沒有候選時回傳 `None`；否則回傳新的建議狀態。
    /// 正在顯示本機候選時，和 AI 結果一起排序合併，只留前 [`MAX_SHOWN`] 個。
    pub fn on_suggestions(
        &mut self,
        generation: u64,
        result: Result<Vec<Suggestion>, AiError>,
    ) -> Option<SessionResponse> {
        if generation != self.generation || (!self.suggestions.is_empty() && !self.local_only) {
            return None;
        }
        self.pending = None;
        let (background, current) = self.split_context();
        let history = join_context(&background, &current);
        let ai = self.ai.as_ref()?;
        // 耗時從排程算起，扣掉 debounce 才是等模型的時間。
        let secs = self
            .requested_at
            .map(|t| {
                t.elapsed()
                    .saturating_sub(Duration::from_millis(ai.profile.debounce_ms))
                    .as_secs_f32()
            })
            .unwrap_or_default();
        let raw = match result {
            Ok(raw) => raw,
            Err(AiError::Timeout) => {
                self.last_outcome = Some(format!(
                    "上次：逾時（超過 {:.1} 秒）",
                    ai.profile.timeout_ms as f32 / 1000.0
                ));
                return None;
            }
            Err(e) => {
                self.last_outcome = Some(format!("上次：{e}"));
                return None;
            }
        };
        let typed = format!("{current}{}", self.base);
        let hits = self.lookup(&typed);
        let local: Vec<String> = self.suggestions.iter().map(|c| c.concat()).collect();
        let words = self.words.clone();
        let raw = local
            .iter()
            .map(|t| Suggestion::new(t.clone()))
            .chain(raw)
            .collect();
        let mut ranked = rank(
            raw,
            &history,
            ai.profile.length,
            ai.profile.min_confidence,
            &hits,
            local.len(),
            &|t| forms_known_word(&words, &typed, t),
        );
        ranked.truncate(MAX_SHOWN);
        self.last_outcome = Some(if ranked.is_empty() {
            format!("上次：{secs:.1} 秒，模型有回應但沒有可用的建議")
        } else {
            format!("上次：{secs:.1} 秒，{} 個建議", ranked.len())
        });
        if ranked.is_empty() {
            return None;
        }
        // AI 和本機給出同一句時算本機。
        self.suggestion_local = ranked.iter().map(|c| local.contains(&c.concat())).collect();
        self.suggestions = ranked;
        if self.local_only {
            self.local_only = false;
            let shown = self.shown();
            if let Some(ep) = &mut self.episode {
                ep.shown = shown;
            }
        } else {
            self.start_episode(&typed);
        }
        // 不是按鍵回應：引擎欄位只帶目前的 preedit，外殼只需更新候選窗的建議行。
        Some(self.respond(self.current()))
    }

    /// 收到 AI 錯字修正。不是最新一代、組好的句子已變、出錯或沒有修正時回傳 `None`；
    /// 否則和本機修正合併（見模組說明），回傳新的狀態（外殼更新組字標示）。
    pub fn on_corrections(
        &mut self,
        generation: u64,
        result: Result<Vec<Fix>, AiError>,
    ) -> Option<SessionResponse> {
        if generation != self.correct_generation || self.base != self.correct_for {
            return None;
        }
        let ai = result.ok().filter(|f| !f.is_empty())?;
        for fix in ai {
            match self.fixes.iter_mut().find(|c| c.touches(fix.start)) {
                // 和本機修正衝突：不蓋掉本機的，空著時當另一個選擇，否則丟掉。
                Some(c) => {
                    let same = |f: &Fix| f.start == fix.start && f.to == fix.to;
                    if c.alt.is_none() && !same(&c.fix) {
                        c.alt = Some(fix);
                    }
                }
                None => self.fixes.push(Choice::new(fix)),
            }
        }
        self.fixes.sort_by_key(|c| c.fix.start);
        self.fix_selected = None;
        self.retain_valid_fixes();
        Some(self.respond(self.current()))
    }

    /// 不是按鍵回應時的引擎欄位：目前的 preedit 與游標。
    fn current(&self) -> EngineResponse {
        EngineResponse {
            preedit: self.preedit.clone(),
            cursor: self.cursor,
            ..Default::default()
        }
    }

    pub fn handle_key(&mut self, key: Key, mods: Modifiers) -> SessionResponse {
        if (!self.fixes.is_empty() || !self.auto.is_empty())
            && !mods.option
            && let Some(r) = self.handle_fix_key(key, mods.shift)
        {
            return r;
        }
        if !self.suggestions.is_empty()
            && let Some(r) = self.handle_suggestion_key(key, mods)
        {
            return r;
        }
        if mods.option {
            // Option 組合鍵不是輸入法按鍵，交給 App。
            return self.respond(EngineResponse::pass());
        }
        self.backspace = key == Key::Backspace;
        let r = self.engine.handle_key(key);
        if let Some((before, after)) = self.engine.take_reselection() {
            self.learn_fix(&before, &after, true);
        }
        let r = if r.consumed {
            self.apply_engine(&r);
            // 自動改字可能在 apply_engine 中改了組字區。
            EngineResponse {
                preedit: self.preedit.clone(),
                cursor: self.cursor,
                ..r
            }
        } else {
            r
        };
        if r.consumed {
        } else {
            match key {
                // 引擎不處理的可列印字元由 App 直接輸入，視同送出。
                Key::Char(c) => self.on_text(&c.to_string()),
                Key::Space => self.on_text(" "),
                // 其他按鍵（Enter、Backspace、方向鍵…）可能改動 App 中的文字，建議不再可靠。
                // Backspace 改了已送出的文字，回合內容不可靠，不寫入紀錄（統計照算）；其他按鍵結束回合。
                // 上下文跟著 App 中的文字：Backspace 刪掉目前這段的最後一個字，其他按鍵開始新的一段。
                Key::Backspace => {
                    self.end_episode();
                    self.clear_suggestions();
                    self.context.backspace(&self.app, Instant::now());
                    if let Some(text) = &mut self.text_before {
                        text.pop();
                    }
                }
                _ => {
                    self.finish_episode();
                    self.clear_suggestions();
                    self.context
                        .new_segment(&self.app, self.secure, Instant::now());
                    if key == Key::Enter
                        && let Some(text) = &mut self.text_before
                    {
                        text.push('\n');
                    }
                }
            }
        }
        self.respond(r)
    }

    fn apply_engine(&mut self, r: &EngineResponse) {
        self.preedit = r.preedit.clone();
        self.cursor = r.cursor;
        let closed = self.candidates_open && r.candidates.is_empty();
        self.candidates_open = !r.candidates.is_empty();
        self.on_text(&r.commit);
        if closed {
            // 重選成一樣的字詞時句子沒變，但該位置已固定，不能再修正。
            self.retain_valid_fixes();
        }
    }

    /// 只留下對引擎目前可修正位置仍然成立的修正（同位置、同原字、候選還在）；修正不成立而另一個選擇
    /// 成立時，改標另一個選擇。
    fn retain_valid_fixes(&mut self) {
        if self.fixes.is_empty() {
            return;
        }
        let habits = self.habits();
        let rules = parse_auto_rules(&self.config.correction.auto_rules);
        let slots = self.engine.fix_slots_with(&extra_targets(&habits, &rules));
        let valid = |f: &Fix| {
            slots.iter().any(|s| {
                s.start == f.start && s.text == f.from && s.alts.iter().any(|a| a.text == f.to)
            })
        };
        self.fixes = std::mem::take(&mut self.fixes)
            .into_iter()
            .filter_map(|c| {
                let alt = c.alt.filter(|a| valid(a));
                if valid(&c.fix) {
                    Some(Choice { fix: c.fix, alt })
                } else {
                    alt.map(Choice::new)
                }
            })
            .collect();
        self.fixes.sort_by_key(|c| c.fix.start);
        if self.fix_selected.is_some_and(|i| i >= self.options().len()) {
            self.fix_selected = None;
        }
    }

    /// 所有可選的修正排成一列：每組依序是修正、另一個選擇（Tab 巡迴、`fix_selected` 的索引）。
    fn options(&self) -> Vec<(usize, &Fix)> {
        self.fixes
            .iter()
            .enumerate()
            .flat_map(|(g, c)| {
                std::iter::once((g, &c.fix)).chain(c.alt.iter().map(move |a| (g, a)))
            })
            .collect()
    }

    /// 有修正標示時的 Tab／Shift+Tab／Enter／Esc（見模組說明）；其他按鍵、候選窗開著或有未完成的符號時
    /// 回傳 `None`。
    fn handle_fix_key(&mut self, key: Key, shift: bool) -> Option<SessionResponse> {
        if self.candidates_open || self.preedit != self.base {
            return None;
        }
        match key {
            Key::Tab => {
                self.retain_valid_fixes();
                let n = self.options().len();
                if n == 0 {
                    return None;
                }
                self.fix_selected = Some(match (self.fix_selected, shift) {
                    (None, false) => 0,
                    (None, true) => n - 1,
                    (Some(i), false) => (i + 1) % n,
                    (Some(i), true) => (i + n - 1) % n,
                });
            }
            Key::Enter => {
                let selected = self.fix_selected?;
                self.retain_valid_fixes();
                let Some((group, fix)) = self
                    .options()
                    .get(selected)
                    .map(|(g, f)| (*g, (*f).clone()))
                else {
                    self.fix_selected = None;
                    return None;
                };
                return Some(self.apply_fix(group, fix));
            }
            Key::Esc if !self.auto.is_empty() => return Some(self.revert_auto()),
            Key::Esc => {
                // 標示了卻全部不要：已記過的常修正錯字各記一次拒絕。
                let shown: Vec<String> = self
                    .options()
                    .into_iter()
                    .filter_map(|(_, f)| applied(&self.base, f))
                    .collect();
                for after in shown {
                    self.learn_fix(&self.base, &after, false);
                }
                self.fixes.clear();
                self.fix_selected = None;
                self.cancel_correction();
                self.dismissed = self.base.clone();
            }
            _ => return None,
        }
        Some(self.respond(EngineResponse {
            consumed: true,
            ..self.current()
        }))
    }

    /// 套用第 `group` 組中的 `fix`（修正或另一個選擇），這組拿掉；其他組留著，位置跟著字數變化位移。
    fn apply_fix(&mut self, group: usize, fix: Fix) -> SessionResponse {
        let choice = self.fixes.remove(group);
        self.fix_selected = None;
        self.retype = None;
        // 同組選了另一種改法：沒選的那個若是已記過的常修正錯字，記一次拒絕。
        let other = if choice.fix == fix {
            choice.alt
        } else {
            Some(choice.fix)
        };
        if let Some(after) = other.and_then(|o| applied(&self.base, &o)) {
            self.learn_fix(&self.base, &after, false);
        }
        if let Some(after) = applied(&self.base, &fix) {
            self.learn_fix(&self.base, &after, true);
        }
        let delta = fix.to.chars().count() as isize - fix.from.chars().count() as isize;
        for c in &mut self.fixes {
            for f in std::iter::once(&mut c.fix).chain(c.alt.as_mut()) {
                if f.start > fix.start {
                    f.start = f.start.saturating_add_signed(delta);
                }
            }
        }
        self.cancel_correction();
        let r = self.engine.apply_fixes(std::slice::from_ref(&fix));
        self.engine.take_reselection();
        self.preedit = r.preedit.clone();
        self.cursor = r.cursor;
        let old = std::mem::replace(&mut self.base, self.engine.composed_text());
        self.dismissed = self.base.clone();
        // 修正不是使用者接下去的內容：回合起點的句子被改到時跟著換掉，回合照常進行。
        if let Some(ep) = &mut self.episode
            && let Some(taken) = ep.taken(&old)
            && ep.taken(&self.base).is_none()
            && let Some(head) =
                format!("{}{}", ep.committed, self.base).strip_suffix(taken.as_str())
        {
            ep.base = head.to_string();
        }
        self.retain_valid_fixes();
        self.respond(EngineResponse {
            consumed: true,
            ..r
        })
    }

    /// 有建議時的按鍵；不是建議相關按鍵（或要交給引擎）時回傳 `None`。
    fn handle_suggestion_key(&mut self, key: Key, mods: Modifiers) -> Option<SessionResponse> {
        let composing = !self.preedit.is_empty();
        match key {
            Key::Char(c @ '1'..='9') if mods.option => {
                return self.pick(c as usize - '1' as usize);
            }
            Key::Esc if !mods.option && !composing => {
                if let Some(ep) = &mut self.episode {
                    ep.diverged = true;
                }
                self.clear_suggestions();
            }
            _ => return None,
        }
        Some(self.respond(EngineResponse {
            consumed: true,
            ..self.current()
        }))
    }

    /// 帶入第 `i` 個建議的全部（Option+N）；沒有這個建議時回傳 `None`。組字中先送出組好的句子，
    /// 未完成的符號或字根丟掉、候選窗關掉。
    fn pick(&mut self, i: usize) -> Option<SessionResponse> {
        let text = self.suggestions.get(i)?.concat();
        let mut commit = String::new();
        if !self.preedit.is_empty() {
            // 組好的句子就是建議所接的那段，送出後建議保留。
            commit = self.flush();
        }
        if let Some(ep) = &mut self.episode {
            ep.tab = true;
        }
        self.on_text(&text);
        commit.push_str(&text);
        Some(self.respond(EngineResponse {
            consumed: true,
            commit,
            ..Default::default()
        }))
    }

    /// 一個按鍵之後：送出的文字（可能為空）記入快取；依「送出文字 + 新的組好句子」推進或清掉建議；
    /// 沒有建議時視需要排程新請求。
    fn on_text(&mut self, commit: &str) {
        if !commit.is_empty() {
            self.context
                .record(&self.app, commit, self.secure, Instant::now());
            if let Some(text) = &mut self.text_before {
                text.push_str(commit);
            }
        }
        let composed = self.engine.composed_text();
        if !self.suggestions.is_empty() {
            let typed = format!("{commit}{composed}");
            match typed.strip_prefix(self.base.as_str()) {
                Some(delta) => self.advance(delta),
                None => {
                    if let Some(ep) = &mut self.episode {
                        ep.diverged = true;
                    }
                    self.clear_suggestions();
                }
            }
        }
        let changed = composed != self.base;
        let old = std::mem::replace(&mut self.base, composed);
        if changed {
            self.watch_retype(&old, commit.is_empty());
            self.update_fixes();
        }
        self.update_episode(commit);
        self.request_if_idle();
    }

    /// 組好的句子改變後（`self.base` 已更新）：重新做本機判斷、丟掉舊的 AI 修正並排程新的。
    fn update_fixes(&mut self) {
        self.fixes.clear();
        self.fix_selected = None;
        self.cancel_correction();
        if self.base.is_empty() {
            self.dismissed.clear();
            self.auto.clear();
            return;
        }
        self.retain_valid_auto();
        if !self.config.correction.enabled || self.base == self.dismissed {
            return;
        }
        // 學習關閉或排除的 App／欄位時不用學習紀錄（詞語與常修正的錯字）；都是增量維護的，這裡只查表。
        let habits = self.habits();
        let rules = parse_auto_rules(&self.config.correction.auto_rules);
        let targets = extra_targets(&habits, &rules);
        let mut slots = self.engine.fix_slots_with(&targets);
        if slots.is_empty() {
            return;
        }
        // 自動改字：不用按 Tab 直接改（改過的位置固定，不會再改或再標示）。不算使用者修字，不學。
        let learned = self.config.correction.auto_learned && self.learning_on();
        let auto = auto_fixes(&self.base, &slots, &rules, &habits, learned);
        if !auto.is_empty() {
            let r = self.engine.apply_fixes(&auto);
            self.engine.take_reselection();
            self.preedit = r.preedit;
            self.cursor = r.cursor;
            self.base = self.engine.composed_text();
            self.auto.extend(auto);
            self.auto.sort_by_key(|f| f.start);
            self.retain_valid_auto();
            slots = self.engine.fix_slots_with(&targets);
            if slots.is_empty() {
                return;
            }
        }
        self.fixes = if self.learning_on() {
            let store = self.learn.lock().unwrap();
            local_fixes(&self.base, &slots, &self.phrases, store.phrases(), &habits)
        } else {
            local_fixes(
                &self.base,
                &slots,
                &self.phrases,
                &PhraseSet::default(),
                &habits,
            )
        };
        if !self.config.correction.use_ai || self.base.chars().count() < 2 {
            return;
        }
        // 只附和這些位置有關的常修正錯字（原字在位置上、改成的字在候選中）。常修正的錯字是學習紀錄，
        // 和範例一樣，雲端 profile 只在開啟「學習紀錄也送給雲端 profile」時才附，而且不附在不可用雲端
        // 的 App 中學到的。
        let cloud = self.ai.as_ref().is_some_and(|ai| ai.profile.is_cloud());
        let share = !cloud || self.config.privacy.learning_to_cloud;
        let relevant: Vec<(char, Habit)> = habits
            .all()
            .into_iter()
            .filter(|(_, h)| share && (!cloud || h.cloud_ok))
            .filter(|(from, h)| {
                slots.iter().any(|s| {
                    s.alts
                        .iter()
                        .any(|a| char_pair(&s.text, &a.text) == Some((*from, h.to)))
                })
            })
            .take(MAX_HABIT_HINTS)
            .map(|(from, h)| (from, h.clone()))
            .collect();
        let (background, current) = self.split_context();
        let req = CorrectionRequest {
            context: join_context(&background, &current),
            composed: self.base.clone(),
            slots,
            habits: relevant,
        };
        // 排除的 App／欄位、暫停或不可用雲端時 `self.ai` 是 None，不送。
        if let Some(ai) = &mut self.ai {
            ai.scheduler
                .schedule_correction(self.correct_generation, req);
            self.correct_for = self.base.clone();
        }
    }

    /// 取消進行中的錯字修正請求；之後回來的舊結果都丟掉。
    fn cancel_correction(&mut self) {
        self.correct_generation += 1;
        if let Some(ai) = &mut self.ai {
            ai.scheduler.cancel_correction();
        }
    }

    /// 保留開頭和 `text` 相符的建議並去掉這段，其他建議丟棄；選中的建議若還在就繼續選它。
    /// 推進後不再是本機候選：之後回來的 AI 結果接的是推進前的位置，不合併。
    /// 所有建議都和 `text` 不符（沒有一個剛好打完）時，回合標成分歧；有吻合時記下採用的字數與來源
    /// （剛好打完的建議優先，否則算第一個吻合的）。
    fn advance(&mut self, text: &str) {
        if !text.is_empty() {
            self.local_only = false;
        }
        let mut kept = Vec::new();
        let mut kept_local = Vec::new();
        let mut matched: Option<bool> = None;
        let suggestions = std::mem::take(&mut self.suggestions);
        let flags = std::mem::take(&mut self.suggestion_local);
        let mut exact = false;
        for (chunks, local) in suggestions.into_iter().zip(flags) {
            let full = chunks.concat();
            if !full.starts_with(text) {
                continue;
            }
            if matched.is_none() || (!exact && full == text) {
                matched = Some(local);
                exact = full == text;
            }
            let rest = drop_prefix(chunks, text.len());
            if rest.is_empty() {
                continue;
            }
            kept.push(rest);
            kept_local.push(local);
        }
        if let Some(ep) = &mut self.episode {
            match matched {
                None => ep.diverged = true,
                Some(local) if !text.is_empty() && !ep.diverged => {
                    ep.adopted_chars += text.chars().count();
                    ep.adopted_local = local;
                }
                Some(_) => {}
            }
        }
        self.suggestions = kept;
        self.suggestion_local = kept_local;
    }

    fn clear_suggestions(&mut self) {
        self.local_only = false;
        self.suggestions.clear();
        self.suggestion_local.clear();
        self.generation += 1;
        self.pending = None;
        if let Some(ai) = &mut self.ai {
            ai.scheduler.cancel();
        }
    }

    /// 沒有建議時（重新）排程 AI 請求；排除的 App／欄位或沒有上下文時不送。
    /// 和尚未收到結果的請求內容相同時（例如只動未完成的符號）不取消也不重排程，
    /// 避免一直拿不到結果又重複計費。
    /// 符合條件的本機候選立即顯示（AI 請求照常排程）。
    fn request_if_idle(&mut self) {
        if !self.suggestions.is_empty() || self.context.is_excluded(&self.app, self.secure) {
            return;
        }
        let (background, current) = self.split_context();
        let typed = format!("{current}{}", self.base);
        let hits = self.lookup(&typed);
        self.schedule_ai(background, current, &hits);
        self.show_local(&typed, &hits);
    }

    fn schedule_ai(&mut self, background: String, context: String, hits: &[Hit]) {
        let Some(ai) = &mut self.ai else {
            return;
        };
        if background.is_empty() && context.is_empty() && self.base.is_empty() {
            ai.scheduler.cancel();
            self.pending = None;
            self.generation += 1;
            return;
        }
        let typed = format!("{context}{}", self.base);
        let text = format!("{}{}", join_context(&background, &context), self.base);
        // 使用者詞比照範例：雲端 profile 要開啟 learning_to_cloud。
        let user_words = !ai.profile.is_cloud() || self.config.privacy.learning_to_cloud;
        let vocab = vocab(&self.words, &typed, &text, user_words);
        let req = CompletionRequest {
            background,
            context,
            preedit: self.base.clone(),
            n: ai.profile.candidates,
            length: ai.profile.length,
            // 雲端 profile 要開啟 learning_to_cloud，而且只用可上雲的紀錄
            // （不是在不可用雲端的 App 中學到的）。
            examples: if ai.profile.is_cloud() && !self.config.privacy.learning_to_cloud {
                Vec::new()
            } else {
                let cloud = ai.profile.is_cloud();
                let max = if cloud {
                    MAX_EXAMPLES
                } else {
                    MAX_LOCAL_EXAMPLES
                };
                hits.iter()
                    .filter(|h| {
                        h.is_positive() && h.common >= MIN_EXAMPLE_COMMON && (!cloud || h.cloud_ok)
                    })
                    .take(max)
                    .map(|h| (h.prefix.clone(), h.text.clone()))
                    .collect()
            },
            vocab,
        };
        if self.pending.as_ref().is_some_and(|p| same_prompt(p, &req)) {
            return;
        }
        self.generation += 1;
        ai.scheduler.schedule(self.generation, req.clone());
        self.pending = Some(req);
        self.requested_at = Some(tokio::time::Instant::now());
    }

    /// 顯示學習紀錄與詞語檔補完的本機候選（見模組說明的條件），並開始一個回合。暫停 AI 時不顯示。
    fn show_local(&mut self, typed: &str, hits: &[Hit]) {
        if self.ai_paused || typed == self.local_for {
            return;
        }
        self.local_for = typed.to_string();
        let mut local: Vec<Suggestion> = hits
            .iter()
            .filter(|h| {
                h.common >= LOCAL_MIN_COMMON && h.is_positive() && (h.accepted >= 1 || h.typed >= 2)
            })
            .take(LOCAL_MAX)
            .map(|h| Suggestion::new(h.text.clone()))
            .collect();
        local.extend(
            self.words
                .completions(typed)
                .into_iter()
                .take(WORD_COMPLETIONS_MAX)
                .map(|(rest, _)| Suggestion::new(rest)),
        );
        let length = self
            .ai
            .as_ref()
            .map_or(LengthPref::default(), |a| a.profile.length);
        let words = &self.words;
        self.suggestions = rank(local, typed, length, 0.0, hits, 0, &|t| {
            forms_known_word(words, typed, t)
        });
        self.suggestions.truncate(MAX_SHOWN);
        if self.suggestions.is_empty() {
            return;
        }
        self.suggestion_local = vec![true; self.suggestions.len()];
        self.local_only = true;
        self.start_episode(typed);
    }

    /// 學習開啟且不是排除的 App／欄位。
    fn learning_on(&self) -> bool {
        self.config.privacy.learning && !self.context.is_excluded(&self.app, self.secure)
    }

    /// 生效的常修正錯字；學習關閉或排除的 App／欄位時是空的。
    fn habits(&self) -> FixHabits {
        if self.learning_on() {
            self.learn.lock().unwrap().habits().clone()
        } else {
            FixHabits::default()
        }
    }

    /// 記一次修字：句子從 `from` 改成 `to`（見 [`LearnStore::record_fix`]）；學習關閉或排除的
    /// App／欄位時不記。
    fn learn_fix(&self, from: &str, to: &str, accepted: bool) {
        if !self.learning_on() || char_pair(from, to).is_none() {
            return;
        }
        let cloud_ok = !self.config.privacy.cloud_disabled_apps.contains(&self.app);
        self.learn
            .lock()
            .unwrap()
            .record_fix(from, to, accepted, cloud_ok, unix_now());
        if let Some((runtime, _)) = &self.ai_runtime {
            save_later(&self.learn, runtime);
        }
    }

    /// 組好的句子從 `old` 變成 `self.base` 時，認出「刪掉最後一個字、在同一個位置打另一個字」：
    /// Backspace 只刪掉最後一個字（前面不變）時先記下刪之前的句子；下一次改變剛好在同一個位置
    /// 補回一個不同的字（前面仍不變）就記成常修正的錯字。其他改變、送出文字都放棄。
    fn watch_retype(&mut self, old: &str, no_commit: bool) {
        let new = self.base.as_str();
        let pending = self.retype.take();
        if !no_commit {
            return;
        }
        let shrunk_by_one = |long: &str, short: &str| {
            long.chars().count() == short.chars().count() + 1 && long.starts_with(short)
        };
        if self.backspace {
            if shrunk_by_one(old, new) {
                self.retype = Some(old.to_string());
            }
            return;
        }
        if let Some(before) = pending
            && shrunk_by_one(&before, old)
            && shrunk_by_one(new, old)
        {
            self.learn_fix(&before, new, true);
        }
    }

    fn lookup(&self, typed: &str) -> Vec<Hit> {
        if !self.learning_on() {
            return Vec::new();
        }
        self.learn.lock().unwrap().lookup(typed, unix_now())
    }

    /// 剛顯示建議（`typed` 是出建議時已輸入的文字）：結束前一個回合，開始新的。
    fn start_episode(&mut self, typed: &str) {
        self.finish_episode();
        if !self.learning_on() {
            return;
        }
        self.episode = Some(Episode {
            prefix: tail(typed, MAX_PREFIX_CHARS).to_string(),
            shown: self.shown(),
            base: self.base.clone(),
            committed: String::new(),
            tab: false,
            diverged: false,
            adopted_chars: 0,
            adopted_local: false,
        });
    }

    /// 目前的建議（完整文字）與是否為本機候選。
    fn shown(&self) -> Vec<(String, bool)> {
        self.suggestions
            .iter()
            .zip(&self.suggestion_local)
            .map(|(c, &local)| (c.concat(), local))
            .collect()
    }

    /// 每個按鍵後（`self.base` 已更新）：記下送出的文字，到了結束條件就結束回合。
    fn update_episode(&mut self, commit: &str) {
        let Some(ep) = &mut self.episode else {
            return;
        };
        ep.committed.push_str(commit);
        let Some(taken) = ep.taken(&self.base) else {
            self.end_episode();
            return;
        };
        let done = if ep.diverged {
            taken.chars().count() >= MAX_TEXT_CHARS || taken.contains(SENTENCE_END)
        } else {
            // 沒分歧而建議用完：整個帶入或打完了。
            self.suggestions.is_empty()
        };
        if done {
            self.finish_episode();
        }
    }

    /// 結束回合：累計統計並排程延遲存檔，回傳回合給呼叫端寫入紀錄。
    /// 沒有回合或學習已關閉（例如回合中改了設定）時回傳 `None`，什麼都不記。
    fn end_episode(&mut self) -> Option<Episode> {
        let ep = self.episode.take()?;
        if !self.learning_on() {
            return None;
        }
        let local_shown = ep.shown.iter().any(|(_, local)| *local);
        let ai_shown = ep.shown.iter().any(|(_, local)| !*local);
        let adopted = (ep.adopted_chars >= ADOPT_MIN_CHARS).then_some(ep.adopted_local);
        self.learn
            .lock()
            .unwrap()
            .count_round(local_shown, ai_shown, adopted);
        if let Some((runtime, _)) = &self.ai_runtime {
            save_later(&self.learn, runtime);
        }
        Some(ep)
    }

    /// 結束回合並寫入學習紀錄（統計見 [`Session::end_episode`]）。
    fn finish_episode(&mut self) {
        let Some(ep) = self.end_episode() else {
            return;
        };
        let Some(taken) = ep.taken(&self.base) else {
            return;
        };
        let taken = match taken.find(SENTENCE_END) {
            Some(i) => &taken[..i + taken[i..].chars().next().map_or(0, char::len_utf8)],
            None => taken.as_str(),
        };
        let taken = clip(taken);
        if taken.chars().count() < MIN_TEXT_CHARS {
            return;
        }
        let now = unix_now();
        let cloud_ok = !self.config.privacy.cloud_disabled_apps.contains(&self.app);
        {
            let mut store = self.learn.lock().unwrap();
            let signal = if ep.tab || !ep.diverged {
                Signal::Accepted
            } else {
                Signal::Typed
            };
            store.record(&ep.prefix, taken, signal, cloud_ok, now);
            // 和接下去的內容互為前綴（帶入了它的一部分，或它是帶入內容的開頭）才不算略過；
            // 紀錄只存開頭 30 字，比對也用截斷後的文字。
            for shown in ep.shown.iter().map(|(s, _)| clip(s)) {
                if !taken.starts_with(shown) && !shown.starts_with(taken) {
                    store.record(&ep.prefix, shown, Signal::Rejected, cloud_ok, now);
                }
            }
        }
    }

    fn respond(&self, engine: EngineResponse) -> SessionResponse {
        SessionResponse {
            engine,
            suggestions: self.suggestions.clone(),
            local: self.suggestion_local.clone(),
            auto: self.auto_marks(),
            marks: self.marks(),
            fix_selected: self.fix_selected,
            focus: self.engine.focus(),
            select_keys: self.engine.select_keys(),
            inline: self.config.display.inline_apps.contains(&self.app),
        }
    }

    /// 修正在 preedit 中的位置：未完成的符號／字根（preedit 比組好的句子多出的部分）插在游標前，
    /// 插入點之後的修正跟著位移；插入點在修正的詞中間時（注音的游標可以在詞中間），標示範圍包含插入的部分。
    fn marks(&self) -> Vec<Mark> {
        if self.preedit.is_empty() || self.fixes.is_empty() {
            return Vec::new();
        }
        let habits = self.habits();
        let mark = |f: &Fix| {
            let (start, len) = self.preedit_range(f.start, f.from.chars().count());
            Mark {
                start,
                len,
                to: f.to.clone(),
                alt: None,
                habit: habits.is_active(&f.from, &f.to),
            }
        };
        self.fixes
            .iter()
            .map(|c| Mark {
                alt: c.alt.as_ref().map(|a| Box::new(mark(a))),
                ..mark(&c.fix)
            })
            .collect()
    }
}

/// 兩個請求送出的內容是否相同：prompt 用的是「前文」與「目前這段 + 組好的句子」串接後的文字，
/// 所以按 Enter 把組好的句子移進快取時，不算新請求（前文因字數上限而跟著變時仍算新請求）。
fn same_prompt(a: &CompletionRequest, b: &CompletionRequest) -> bool {
    a.n == b.n
        && a.length == b.length
        && a.examples == b.examples
        && a.vocab == b.vocab
        && a.background == b.background
        && format!("{}{}", a.context, a.preedit) == format!("{}{}", b.context, b.preedit)
}

/// `text` 接在 `typed` 後面時，是否有詞語檔的詞不完全落在 `typed` 裡：候選本身含詞，
/// 或和已輸入結尾接成詞（例如已輸入「台積」、候選「電」）。只出現在已輸入文字中的詞不算。
fn forms_known_word(words: &WordIndex, typed: &str, text: &str) -> bool {
    let joined = format!("{typed}{text}");
    words.contains_in(&joined).iter().any(|(w, _)| {
        joined
            .match_indices(w)
            .any(|(i, _)| i + w.len() > typed.len())
    })
}

/// 給 prompt 的詞（[`CompletionRequest::vocab`]）：`typed`（目前這句加組字中的文字）結尾可以補完的詞在前，
/// 接著是 `text`（整段上下文）中出現的詞，上下文的詞太多時取最後面的。`user` 為假時只取內建詞。
fn vocab(words: &WordIndex, typed: &str, text: &str, user: bool) -> Vec<String> {
    let ok = |source: Source| user || source == Source::Builtin;
    let mut out: Vec<&str> = Vec::new();
    for (rest, source) in words.completions(typed) {
        if out.len() == MAX_VOCAB {
            break;
        }
        // completions 只給剩下的部分：取接起來後以它結尾、跨過已輸入結尾的那個詞。
        let joined = format!("{typed}{rest}");
        let found = words.contains_in(&joined);
        if let Some((word, _)) = found
            .iter()
            .find(|(w, _)| w.len() > rest.len() && joined.ends_with(w))
            && ok(source)
            && !out.contains(word)
        {
            out.push(word);
        }
    }
    let seen: Vec<&str> = words
        .contains_in(text)
        .into_iter()
        .filter(|(w, source)| ok(*source) && !out.contains(w))
        .map(|(w, _)| w)
        .collect();
    let skip = seen.len().saturating_sub(MAX_VOCAB - out.len());
    out.extend(&seen[skip..]);
    out.into_iter().map(str::to_string).collect()
}

/// 前文與目前這段以換行接起來（排序比對與錯字修正用的整段上下文）。
fn join_context(background: &str, current: &str) -> String {
    if background.is_empty() {
        current.to_string()
    } else {
        format!("{background}\n{current}")
    }
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 去掉分段開頭 `bytes` 個位元組（呼叫端保證落在字元邊界），必要時切開某一段。
fn drop_prefix(chunks: Vec<String>, mut bytes: usize) -> Vec<String> {
    let mut out = Vec::new();
    for c in chunks {
        if bytes >= c.len() {
            bytes -= c.len();
        } else {
            out.push(c[bytes..].to_string());
            bytes = 0;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::mock::MockProvider;
    use crate::ai::scheduler::AiResult;
    use crate::engine::bopomofo::Homophones;
    use crate::engine::cin::{CinEngine, CinTable};
    use crate::learn::LearnStats;
    use std::sync::Mutex;

    const TOY: &str = include_str!("../../../tests/fixtures/toy.cin");
    const NONE: Modifiers = Modifiers {
        shift: false,
        option: false,
    };
    const SHIFT: Modifiers = Modifiers {
        shift: true,
        option: false,
    };
    const OPT: Modifiers = Modifiers {
        shift: false,
        option: true,
    };

    fn session() -> Session {
        let engine = Box::new(CinEngine::new(CinTable::parse(TOY).unwrap()));
        Session::new(engine, "cin", Config::default(), None)
    }

    /// 直接放入建議（略過 AI）。
    fn with_suggestions(texts: &[&str]) -> Session {
        let mut s = session();
        s.suggestions = texts
            .iter()
            .map(|t| crate::ai::segment::segment(t))
            .collect();
        s.suggestion_local = vec![false; texts.len()];
        s
    }

    fn view(s: &Session) -> Vec<String> {
        s.suggestions.iter().map(|c| c.concat()).collect()
    }

    #[test]
    fn tab_does_not_accept_suggestions() {
        // Tab 留給錯字修正：有建議也照常交給引擎，玩具表引擎不吃就交給 App（和其他非文字鍵一樣清掉建議）。
        let mut s = with_suggestions(&["我們一起去公園散步吧"]);
        let r = s.handle_key(Key::Tab, NONE);
        assert!(!r.engine.consumed);
        assert!(r.engine.commit.is_empty());
        assert!(r.suggestions.is_empty());
    }

    #[test]
    fn tab_without_suggestion_passes_through() {
        let mut s = session();
        let r = s.handle_key(Key::Tab, NONE);
        assert!(!r.engine.consumed);
        let r = s.handle_key(Key::Tab, SHIFT);
        assert!(!r.engine.consumed);
    }

    #[test]
    fn tab_while_composing_goes_to_engine() {
        let mut s = with_suggestions(&["日子"]);
        s.handle_key(Key::Char('a'), NONE);
        assert!(!s.preedit.is_empty());
        let r = s.handle_key(Key::Tab, NONE);
        // 玩具表引擎不吃 Tab；建議沒有被帶入。
        assert!(!r.engine.consumed);
        assert!(r.engine.commit.is_empty());
    }

    #[test]
    fn option_arrows_pass_through() {
        let mut s = with_suggestions(&["甲", "乙"]);
        assert!(!s.handle_key(Key::Up, OPT).engine.consumed);
        assert!(!s.handle_key(Key::Down, OPT).engine.consumed);
        assert_eq!(view(&s), ["甲", "乙"]);
    }

    #[test]
    fn option_number_accepts_whole_suggestion() {
        let mut s = with_suggestions(&["甲", "乙丙。丁戊", "己"]);
        // 超出範圍的 Option+N 不吃。
        assert!(!s.handle_key(Key::Char('4'), OPT).engine.consumed);
        let r = s.handle_key(Key::Char('2'), OPT);
        assert!(r.engine.consumed);
        assert_eq!(r.engine.commit, "乙丙。丁戊");
        assert!(r.suggestions.is_empty());
        assert_eq!(s.context.recent("", Instant::now()), "乙丙。丁戊");
    }

    #[test]
    fn option_number_while_composing_commits_composed_and_drops_roots() {
        let mut s = with_suggestions(&["木火"]);
        // 玩具表：a → 日；Space 送出。打 a 留下未完成的字根。
        s.handle_key(Key::Char('a'), NONE);
        assert!(!s.preedit.is_empty());
        let r = s.handle_key(Key::Char('1'), OPT);
        assert!(r.engine.consumed);
        assert_eq!(r.engine.commit, "木火");
        assert!(r.engine.preedit.is_empty());
        assert!(s.preedit.is_empty());
    }

    #[test]
    fn option_number_with_bopomofo_candidates_open() {
        let mut s = bopomofo_with_suggestion("世界");
        let r = s.handle_key(Key::Down, NONE);
        assert!(!r.engine.candidates.is_empty(), "候選窗開著");
        let r = s.handle_key(Key::Char('1'), OPT);
        assert_eq!(r.engine.commit, "你好世界");
        assert!(r.engine.candidates.is_empty());
        assert!(s.preedit.is_empty());
    }

    #[test]
    fn esc_cancels_suggestions() {
        let mut s = with_suggestions(&["甲"]);
        let r = s.handle_key(Key::Esc, NONE);
        assert!(r.engine.consumed);
        assert!(r.suggestions.is_empty());
        // 沒有建議時 Esc 交給引擎（沒在組字就不吃）。
        assert!(!s.handle_key(Key::Esc, NONE).engine.consumed);
    }

    #[test]
    fn matching_commit_advances_suggestion() {
        let mut s = with_suggestions(&["日火木", "日木", "木"]);
        // 玩具表：a → 日，Space 送出第一個候選。
        s.handle_key(Key::Char('a'), NONE);
        let r = s.handle_key(Key::Space, NONE);
        assert_eq!(r.engine.commit, "日");
        assert_eq!(view(&s), ["火木", "木"]);
        s.handle_key(Key::Char('d'), NONE);
        let r = s.handle_key(Key::Space, NONE);
        assert_eq!(r.engine.commit, "火");
        assert_eq!(view(&s), ["木"]);
    }

    #[test]
    fn mismatching_commit_clears_suggestion() {
        let mut s = with_suggestions(&["日火"]);
        s.handle_key(Key::Char('c'), NONE);
        s.handle_key(Key::Space, NONE);
        assert!(s.suggestions.is_empty());
    }

    #[test]
    fn passthrough_char_counts_as_typed() {
        let mut s = with_suggestions(&["x日"]);
        // 'x' 不是字根鍵，引擎不吃，App 會直接輸入。
        let r = s.handle_key(Key::Char('x'), NONE);
        assert!(!r.engine.consumed);
        assert_eq!(view(&s), ["日"]);
        s.handle_key(Key::Enter, NONE);
        assert!(s.suggestions.is_empty());
    }

    #[test]
    fn secure_input_is_not_recorded() {
        let mut s = session();
        s.set_app("bank", true);
        s.handle_key(Key::Char('a'), NONE);
        s.handle_key(Key::Space, NONE);
        assert_eq!(s.context.recent("bank", Instant::now()), "");
        s.set_app("bank", false);
        s.handle_key(Key::Char('a'), NONE);
        s.handle_key(Key::Space, NONE);
        assert_eq!(s.context.recent("bank", Instant::now()), "日");
        s.clear_context();
        assert_eq!(s.context.recent("bank", Instant::now()), "");
    }

    #[test]
    fn reset_clears_composition_and_suggestions() {
        let mut s = with_suggestions(&["日"]);
        s.handle_key(Key::Char('a'), NONE);
        assert!(!s.preedit.is_empty());
        s.reset();
        assert!(s.preedit.is_empty());
        assert!(s.suggestions.is_empty());
        // 引擎也清空了：Backspace 沒有東西可刪，交給 App。
        assert!(!s.handle_key(Key::Backspace, NONE).engine.consumed);
    }

    #[test]
    fn stale_generation_is_ignored() {
        let mut s = session();
        assert!(
            s.on_suggestions(s.generation() + 1, Ok(vec![Suggestion::new("好")]))
                .is_none()
        );
    }

    type Results = Arc<Mutex<Vec<(u64, Result<Vec<Suggestion>, AiError>)>>>;

    /// 接上 mock provider 的工作階段（玩具字根表，profile 用 cin 綁定）。
    fn mock_session(texts: &[&str]) -> (Session, Results, Arc<Mutex<Vec<CompletionRequest>>>) {
        let engine = Box::new(CinEngine::new(CinTable::parse(TOY).unwrap()));
        mock_session_with(engine, "cin", texts)
    }

    fn mock_session_with(
        engine: Box<dyn Engine>,
        ime: &str,
        texts: &[&str],
    ) -> (Session, Results, Arc<Mutex<Vec<CompletionRequest>>>) {
        let results: Results = Arc::default();
        let sink = results.clone();
        let on_result: OnResult = Arc::new(move |g, r| {
            if let AiResult::Completion(r) = r {
                sink.lock().unwrap().push((g, r));
            }
        });
        let config = Config::parse(&format!(
            "[profiles.p]\nprovider = \"ollama\"\nmodel = \"m\"\n[ime]\n{ime} = \"p\"\n"
        ))
        .unwrap();
        let mut s = Session::new(engine, ime, config, Some((Handle::current(), on_result)));
        assert!(s.ai.is_some());
        let mock = MockProvider::new(100, texts);
        let calls = mock.calls.clone();
        let profile = s.config.profiles["p"].clone();
        s.ai = s.start_ai("p".into(), profile, Arc::new(mock));
        (s, results, calls)
    }

    /// 打字 → debounce → mock provider → callback → on_suggestions → Tab 帶入。
    #[tokio::test(start_paused = true)]
    async fn end_to_end_with_mock_provider() {
        let (mut s, results, calls) = mock_session(&["火木", "火"]);
        s.handle_key(Key::Char('a'), NONE);
        s.handle_key(Key::Space, NONE); // 送出「日」
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(calls.lock().unwrap()[0].context, "日");
        // 字根表的字根不是可續寫的文字，不送。
        assert_eq!(calls.lock().unwrap()[0].preedit, "");
        let (g, r) = results.lock().unwrap().pop().unwrap();
        let shown = s.on_suggestions(g, r).unwrap();
        // 「火」是「火木」的前綴，被去掉。
        assert_eq!(shown.suggestions, vec![vec!["火木"]]);
        let r = s.handle_key(Key::Char('1'), OPT);
        assert_eq!(r.engine.commit, "火木");
        assert_eq!(s.context.recent("", Instant::now()), "日火木");
    }

    /// 最近一次請求的（前文, 目前這段）。
    fn last_context(calls: &Arc<Mutex<Vec<CompletionRequest>>>) -> (String, String) {
        let calls = calls.lock().unwrap();
        let req = calls.last().unwrap();
        (req.background.clone(), req.context.clone())
    }

    fn pair(a: &str, b: &str) -> (String, String) {
        (a.to_string(), b.to_string())
    }

    /// 交給 App 的 Enter 開始新的一段，Backspace 從目前這段刪字；請求分成前文與目前這段。
    #[tokio::test(start_paused = true)]
    async fn cache_segments_follow_enter_and_backspace() {
        let (mut s, _, calls) = mock_session(&["火"]);
        type_keys(&mut s, "a a ");
        s.handle_key(Key::Enter, NONE);
        type_keys(&mut s, "a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(last_context(&calls), pair("日日", "日"));
        s.handle_key(Key::Backspace, NONE);
        // 目前這段已空，再按 Backspace 不刪到前一段。
        s.handle_key(Key::Backspace, NONE);
        assert_eq!(s.context.recent("", Instant::now()), "日日\n");
        type_keys(&mut s, "c ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(last_context(&calls), pair("日日", "木"));
    }

    #[tokio::test(start_paused = true)]
    async fn context_chars_limits_request() {
        let (mut s, _, calls) = mock_session(&["火"]);
        s.ai.as_mut().unwrap().profile.context_chars = 3;
        type_keys(&mut s, "a a ");
        s.handle_key(Key::Enter, NONE);
        type_keys(&mut s, "c c ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(last_context(&calls), pair("日", "木木"));
    }

    /// 游標前文優先於快取：送出的文字接在後面，Backspace 與 Enter 跟著改；不寫入快取。
    /// 讀不到（None 或空字串）與 reset 後改用快取。
    #[tokio::test(start_paused = true)]
    async fn text_before_overrides_cache_and_follows_typing() {
        let (mut s, _, calls) = mock_session(&["火"]);
        type_keys(&mut s, "a ");
        s.set_text_before(Some("昨天\n今天".into()));
        type_keys(&mut s, "c ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(last_context(&calls), pair("昨天", "今天木"));
        s.handle_key(Key::Enter, NONE);
        assert_eq!(s.text_before.as_deref(), Some("昨天\n今天木\n"));
        s.handle_key(Key::Backspace, NONE);
        s.handle_key(Key::Backspace, NONE);
        assert_eq!(s.text_before.as_deref(), Some("昨天\n今天"));
        assert_eq!(s.context.recent("", Instant::now()), "日木\n");

        s.set_text_before(Some(String::new()));
        type_keys(&mut s, "d ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(last_context(&calls), pair("日木", "火"));

        s.set_text_before(Some("其他".into()));
        s.reset();
        assert_eq!(s.text_before, None);
        s.set_text_before(Some("其他".into()));
        s.set_app("", false);
        assert_eq!(s.text_before, None);
    }

    #[tokio::test(start_paused = true)]
    async fn paused_ai_does_not_request() {
        let (mut s, results, calls) = mock_session(&["火木"]);
        s.set_ai_paused(true);
        assert!(s.ai.is_none());
        s.handle_key(Key::Char('a'), NONE);
        s.handle_key(Key::Space, NONE);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(calls.lock().unwrap().is_empty());
        assert!(results.lock().unwrap().is_empty());
        s.set_ai_paused(false);
        assert!(s.ai.is_some());
    }

    /// 組字中只改 preedit 時請求內容不變，不取消也不重排程。
    #[tokio::test(start_paused = true)]
    async fn preedit_changes_do_not_restart_same_request() {
        let (mut s, results, calls) = mock_session(&["火木"]);
        s.handle_key(Key::Char('a'), NONE);
        s.handle_key(Key::Space, NONE); // 送出「日」，排程請求
        let generation = s.generation();
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            s.handle_key(Key::Char('a'), NONE); // preedit：甲
            s.handle_key(Key::Backspace, NONE); // preedit 清空
        }
        assert_eq!(s.generation(), generation);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(calls.lock().unwrap().len(), 1);
        let (g, r) = results.lock().unwrap().pop().unwrap();
        assert!(s.on_suggestions(g, r).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn ai_status_reports_profile_and_last_outcome() {
        let (mut s, results, _) = mock_session(&["火木"]);
        assert_eq!(s.ai_status(), "AI：p（m）・還沒有結果");
        s.handle_key(Key::Char('a'), NONE);
        s.handle_key(Key::Space, NONE);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let (g, r) = results.lock().unwrap().pop().unwrap();
        s.on_suggestions(g, r).unwrap();
        // 耗時算到外殼處理結果為止（這裡是排程後 1 秒），再扣掉 debounce 300 ms。
        assert_eq!(s.ai_status(), "AI：p（m）・上次：0.7 秒，1 個建議");

        s.handle_key(Key::Esc, NONE);
        s.handle_key(Key::Char('a'), NONE);
        s.handle_key(Key::Space, NONE);
        let g = s.generation();
        assert!(s.on_suggestions(g, Err(AiError::Timeout)).is_none());
        assert_eq!(s.ai_status(), "AI：p（m）・上次：逾時（超過 5.0 秒）");
        let g = s.generation();
        s.on_suggestions(g, Err(AiError::Http("x".into())));
        assert_eq!(s.ai_status(), "AI：p（m）・上次：連線失敗：x");
        // 過期的結果不改狀態。
        s.on_suggestions(g - 1, Ok(vec![Suggestion::new("火")]));
        assert_eq!(s.ai_status(), "AI：p（m）・上次：連線失敗：x");
    }

    #[tokio::test]
    async fn ai_status_explains_why_ai_is_off() {
        let (mut s, _, _) = mock_session(&[]);
        s.set_ai_paused(true);
        assert_eq!(s.ai_status(), "AI 未使用：已暫停（本次工作階段）");
        s.set_ai_paused(false);
        s.set_app("x", true);
        assert_eq!(s.ai_status(), "AI 未使用：密碼欄位、安全輸入或黑名單 App");
        s.set_app("x", false);
        // 綁在注音、不是字根表：使用者這次遇到的情況。
        s.set_config(
            Config::parse(
                "[profiles.p]\nprovider = \"ollama\"\nmodel = \"m\"\n[ime]\nbopomofo = \"p\"\n",
            )
            .unwrap(),
        );
        assert_eq!(
            s.ai_status(),
            "AI 未使用：輸入法與 App 都沒有綁定 AI profile"
        );
        // 換 profile 後，舊的結果不再顯示。
        s.set_config(cin_config(""));
        assert_eq!(s.ai_status(), "AI：p（m）・還沒有結果");
    }

    fn cin_config(extra: &str) -> Config {
        Config::parse(&format!(
            "{extra}\n[profiles.p]\nprovider = \"ollama\"\nmodel = \"m\"\n[ime]\ncin = \"p\"\n"
        ))
        .unwrap()
    }

    fn active_model(s: &Session) -> Option<&str> {
        s.ai.as_ref().map(|a| a.profile.model.as_str())
    }

    #[tokio::test]
    async fn set_config_switches_and_disables_ai() {
        let (mut s, _, _) = mock_session(&[]);
        s.set_config(Config::default());
        assert!(s.ai.is_none());
        s.set_config(cin_config(""));
        assert_eq!(active_model(&s), Some("m"));
        // 同名 profile 改了內容也要重建。
        let mut c = cin_config("");
        c.profiles.get_mut("p").unwrap().model = "m2".into();
        s.set_config(c);
        assert_eq!(active_model(&s), Some("m2"));
    }

    #[tokio::test]
    async fn set_config_applies_cloud_rules_immediately() {
        let (mut s, _, _) = mock_session(&[]);
        s.set_app("com.x", false);
        let mut c = cin_config("");
        c.profiles.get_mut("p").unwrap().cloud = Some(true);
        s.set_config(c.clone());
        assert!(s.ai.is_none());
        c.privacy.allow_cloud = true;
        s.set_config(c.clone());
        assert!(s.ai.is_some());
        c.privacy.cloud_disabled_apps = vec!["com.x".into()];
        s.set_config(c);
        assert!(s.ai.is_none());
    }

    #[tokio::test]
    async fn set_config_keeps_pause_and_context_and_applies_blocklist() {
        let (mut s, _, _) = mock_session(&[]);
        s.set_app("com.x", false);
        type_keys(&mut s, "a ");
        s.set_ai_paused(true);
        s.set_config(cin_config(""));
        assert!(s.ai.is_none());
        assert_eq!(s.context.recent("com.x", Instant::now()), "日");
        s.set_ai_paused(false);
        assert!(s.ai.is_some());
        s.set_config(cin_config("[privacy]\napp_blocklist = [\"com.x\"]"));
        assert!(s.ai.is_none());
        assert!(s.context.is_excluded("com.x", false));
    }

    #[tokio::test]
    async fn set_ime_rebinds_profile() {
        let (mut s, _, _) = mock_session(&[]);
        let mut c = cin_config("");
        let mut q = c.profiles["p"].clone();
        q.model = "m2".into();
        c.profiles.insert("q".into(), q);
        c.ime.insert("cin:b".into(), "q".into());
        s.set_config(c);
        assert_eq!(active_model(&s), Some("m"));
        s.set_ime("cin:b");
        assert_eq!(s.ime(), "cin:b");
        assert_eq!(active_model(&s), Some("m2"));
        // 沒有個別綁定的表用 cin 的綁定。
        s.set_ime("cin:a");
        assert_eq!(active_model(&s), Some("m"));
    }

    #[test]
    fn set_engine_resets_composition() {
        let mut s = with_suggestions(&["日"]);
        s.handle_key(Key::Char('a'), NONE);
        let other = "%keyname begin\na 甲\n%keyname end\n%chardef begin\na 月\n%chardef end\n";
        s.set_engine(Box::new(CinEngine::new(CinTable::parse(other).unwrap())));
        assert!(s.preedit.is_empty());
        assert!(s.suggestions.is_empty());
        type_keys(&mut s, "a");
        assert_eq!(s.handle_key(Key::Space, NONE).engine.commit, "月");
    }

    // 注音：組字中把組好的句子送給 AI。
    const BPMF: &str = "ㄋㄧˇ 你 -3.0\nㄋㄧˇ 妳 -4.0\nㄏㄠˇ 好 -3.0\nㄋㄧˇ-ㄏㄠˇ 你好 -5.0\n";

    fn bopomofo() -> Box<dyn Engine> {
        use crate::engine::bopomofo::{BopomofoEngine, Dictionary};
        Box::new(BopomofoEngine::new(Dictionary::parse(BPMF)))
    }

    fn type_keys(s: &mut Session, keys: &str) -> SessionResponse {
        let mut last = SessionResponse::default();
        for c in keys.chars() {
            let key = if c == ' ' { Key::Space } else { Key::Char(c) };
            last = s.handle_key(key, NONE);
        }
        last
    }

    /// 注音工作階段，打好「你好」並放入接在它之後的建議。
    fn bopomofo_with_suggestion(text: &str) -> Session {
        let mut s = Session::new(bopomofo(), "bopomofo", Config::default(), None);
        assert_eq!(type_keys(&mut s, "su3cl3").engine.preedit, "你好");
        s.suggestions = vec![crate::ai::segment::segment(text)];
        s.suggestion_local = vec![false];
        s
    }

    #[tokio::test(start_paused = true)]
    async fn composed_change_triggers_request_pending_symbols_do_not() {
        let (mut s, _, calls) = mock_session_with(bopomofo(), "bopomofo", &["嗎"]);
        type_keys(&mut s, "su3");
        let g = s.generation();
        type_keys(&mut s, "c"); // 未完成的 ㄏ
        assert_eq!(s.generation(), g);
        type_keys(&mut s, "l3"); // 組成「你好」
        assert_ne!(s.generation(), g);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].preedit, "你好");
        assert_eq!(calls[0].context, "");
    }

    #[test]
    fn enter_keeps_suggestion_after_composed() {
        let mut s = bopomofo_with_suggestion("嗎？");
        let r = s.handle_key(Key::Enter, NONE);
        assert_eq!(r.engine.commit, "你好");
        assert_eq!(r.suggestions, vec![vec!["嗎？"]]);
    }

    #[test]
    fn tab_goes_to_engine_with_candidates_or_pending_symbols() {
        let mut s = bopomofo_with_suggestion("嗎");
        assert!(!s.handle_key(Key::Down, NONE).engine.candidates.is_empty());
        let r = s.handle_key(Key::Tab, NONE);
        assert!(!r.engine.consumed);
        assert!(r.engine.commit.is_empty());

        let mut s = bopomofo_with_suggestion("嗎");
        type_keys(&mut s, "a"); // 未完成的 ㄇ
        let r = s.handle_key(Key::Tab, NONE);
        assert!(!r.engine.consumed);
        assert!(r.engine.commit.is_empty());
    }

    /// Enter 把組好的句子移進快取，送出的 prompt 不變，不取消也不重送。
    #[tokio::test(start_paused = true)]
    async fn enter_does_not_restart_same_prompt() {
        let (mut s, results, calls) = mock_session_with(bopomofo(), "bopomofo", &["嗎"]);
        type_keys(&mut s, "su3cl3");
        let g = s.generation();
        tokio::time::sleep(Duration::from_millis(350)).await; // 已送出，等待回應中
        assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "你好");
        assert_eq!(s.generation(), g);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(calls.lock().unwrap().len(), 1);
        let (g, r) = results.lock().unwrap().pop().unwrap();
        let shown = s.on_suggestions(g, r).unwrap();
        assert_eq!(shown.suggestions, vec![vec!["嗎"]]);
    }

    // ---- 學習 ----

    /// 學習紀錄中和 `typed` 相關的 `(text, accepted, typed, rejected)`。
    fn learned(s: &Session, typed: &str) -> Vec<(String, u32, u32, u32)> {
        let mut v: Vec<_> = s
            .learn
            .lock()
            .unwrap()
            .lookup(typed, unix_now())
            .into_iter()
            .map(|h| (h.text, h.accepted, h.typed, h.rejected))
            .collect();
        v.sort();
        v
    }

    fn row(text: &str, a: u32, t: u32, r: u32) -> (String, u32, u32, u32) {
        (text.to_string(), a, t, r)
    }

    /// 顯示建議並開始回合（略過 AI），如同 AI 結果剛回來。
    fn show(s: &mut Session, texts: &[&str]) {
        s.suggestions = texts
            .iter()
            .map(|t| crate::ai::segment::segment(t))
            .collect();
        s.suggestion_local = vec![false; texts.len()];
        let typed = format!("{}{}", s.split_context().1, s.base);
        s.start_episode(&typed);
    }

    fn remember(s: &Session, prefix: &str, text: &str, signal: Signal) {
        s.learn
            .lock()
            .unwrap()
            .record(prefix, text, signal, true, unix_now());
    }

    #[test]
    fn pick_is_recorded_as_accepted() {
        let mut s = session();
        type_keys(&mut s, "a a "); // 日日
        show(&mut s, &["火木", "木木"]);
        assert_eq!(s.handle_key(Key::Char('1'), OPT).engine.commit, "火木");
        // 開頭不同的「木木」記為略過。
        assert_eq!(
            learned(&s, "日日"),
            [row("木木", 0, 0, 1), row("火木", 1, 0, 0)]
        );
    }

    #[test]
    fn diverged_typing_is_recorded_until_sentence_end() {
        let mut s = session();
        type_keys(&mut s, "a a "); // 日日
        show(&mut s, &["火火"]);
        type_keys(&mut s, "c "); // 木：和建議不同
        assert!(s.suggestions.is_empty());
        type_keys(&mut s, "a ");
        assert!(learned(&s, "日日").is_empty(), "句末之前還在收集");
        type_keys(&mut s, "。x");
        assert_eq!(
            learned(&s, "日日"),
            [row("木日。", 0, 1, 0), row("火火", 0, 0, 1)]
        );
    }

    #[test]
    fn suggestion_left_after_partial_match_is_rejected() {
        let mut s = session();
        type_keys(&mut s, "a a "); // 日日
        show(&mut s, &["火木木"]);
        type_keys(&mut s, "d "); // 火：吻合推進
        assert_eq!(view(&s), ["木木"]);
        type_keys(&mut s, "a 。"); // 改打別的：沒按 Tab，記為自行輸入
        assert_eq!(
            learned(&s, "日日"),
            [row("火日。", 0, 1, 0), row("火木木", 0, 0, 1)]
        );
    }

    #[test]
    fn other_suggestion_with_same_first_char_is_rejected_on_pick() {
        let mut s = session();
        type_keys(&mut s, "a a ");
        show(&mut s, &["火木日", "火日"]);
        assert_eq!(s.handle_key(Key::Char('2'), OPT).engine.commit, "火日");
        assert_eq!(
            learned(&s, "日日"),
            [row("火日", 1, 0, 0), row("火木日", 0, 0, 1)]
        );
    }

    #[test]
    fn typing_that_matches_whole_suggestion_counts_as_accepted() {
        let mut s = session();
        type_keys(&mut s, "a a ");
        show(&mut s, &["火木"]);
        type_keys(&mut s, "d c ");
        assert_eq!(learned(&s, "日日"), [row("火木", 1, 0, 0)]);
    }

    #[test]
    fn backspace_discards_episode() {
        let mut s = session();
        type_keys(&mut s, "a a ");
        show(&mut s, &["火火"]);
        type_keys(&mut s, "c a ");
        // 沒在組字，Backspace 交給 App 刪掉已送出的文字。
        assert!(!s.handle_key(Key::Backspace, NONE).engine.consumed);
        type_keys(&mut s, "。");
        assert!(learned(&s, "日日").is_empty());
        // 統計照算：顯示過、沒有採用。
        assert_eq!((stats(&s).ai_shown, stats(&s).ai_adopted), (1, 0));
    }

    #[test]
    fn discard_learning_drops_episode() {
        let mut s = session();
        type_keys(&mut s, "a a ");
        show(&mut s, &["火火"]);
        s.discard_learning();
        assert!(s.suggestions.is_empty());
        type_keys(&mut s, "c a 。");
        assert!(learned(&s, "日日").is_empty());
    }

    #[test]
    fn non_text_key_ends_episode() {
        let mut s = session();
        type_keys(&mut s, "a a ");
        show(&mut s, &["火火"]);
        type_keys(&mut s, "c a ");
        s.handle_key(Key::Enter, NONE);
        assert_eq!(
            learned(&s, "日日"),
            [row("木日", 0, 1, 0), row("火火", 0, 0, 1)]
        );
    }

    #[test]
    fn secure_blocklist_and_disabled_learning_are_not_recorded() {
        let cases = [
            ("bank", true, Config::default()),
            (
                "pw",
                false,
                cin_config("[privacy]\napp_blocklist = [\"pw\"]"),
            ),
            ("x", false, cin_config("[privacy]\nlearning = false")),
        ];
        for (app, secure, config) in cases {
            let mut s = session();
            s.set_app(app, false);
            type_keys(&mut s, "a a ");
            remember(&s, "日日日日", "木木", Signal::Accepted);
            s.set_config(config);
            s.set_app(app, secure);
            show(&mut s, &["火木"]);
            assert!(s.episode.is_none(), "{app}");
            s.handle_key(Key::Char('1'), OPT);
            type_keys(&mut s, "a a ");
            // 不記錄也不使用：不出本機候選。
            assert!(s.suggestions.is_empty(), "{app}");
            assert_eq!(
                s.learn.lock().unwrap().lookup("日日日日", unix_now()).len(),
                1,
                "{app}"
            );
        }
    }

    #[test]
    fn local_candidates_show_without_ai_profile() {
        let mut s = session();
        assert!(s.ai.is_none());
        remember(&s, "日日日日", "木火", Signal::Accepted);
        remember(&s, "日日日日", "木木", Signal::Typed); // 只打過 1 次：不夠
        type_keys(&mut s, "a a a ");
        assert!(s.suggestions.is_empty(), "共同後綴不足 4 字");
        let r = type_keys(&mut s, "a ");
        assert_eq!(r.suggestions, vec![vec!["木火"]]);
        // 帶入本機候選也會學習。
        s.handle_key(Key::Char('1'), OPT);
        assert!(learned(&s, "日日日日").contains(&row("木火", 2, 0, 0)));
    }

    #[test]
    fn esc_dismisses_local_candidates_until_text_changes() {
        let mut s = session();
        remember(&s, "日日日日", "木火", Signal::Accepted);
        type_keys(&mut s, "a a a a ");
        assert_eq!(view(&s), ["木火"]);
        s.handle_key(Key::Esc, NONE);
        // 組字（字根）不改已輸入文字，本機候選不再出現。
        type_keys(&mut s, "a");
        assert!(s.suggestions.is_empty());
        s.handle_key(Key::Esc, NONE);
        type_keys(&mut s, "a a a a ");
        assert_eq!(view(&s), ["木火"]);
    }

    #[tokio::test]
    async fn paused_ai_shows_no_local_candidates() {
        let (mut s, _, _) = mock_session(&[]);
        remember(&s, "日日日日", "木火", Signal::Accepted);
        s.set_ai_paused(true);
        type_keys(&mut s, "a a a a ");
        assert!(s.suggestions.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn local_candidates_merge_with_ai_result() {
        let (mut s, results, calls) = mock_session(&["火", "木火"]);
        remember(&s, "日日日日", "木火", Signal::Accepted);
        remember(&s, "日日日日", "木日", Signal::Typed);
        remember(&s, "日日日日", "木日", Signal::Typed);
        let r = type_keys(&mut s, "a a a a ");
        assert_eq!(r.suggestions.len(), 2, "AI 回來前就出現");
        assert_eq!(r.local, [true, true]);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(calls.lock().unwrap().len(), 1);
        let (g, r) = results.lock().unwrap().pop().unwrap();
        let shown = s.on_suggestions(g, r).unwrap();
        let mut texts = view(&s);
        texts.sort();
        assert_eq!(texts, ["木日", "木火", "火"]);
        assert_eq!(shown.suggestions.len(), 3);
        // 和本機候選同一句的「木火」算本機，AI 獨有的「火」不是。
        for (text, local) in view(&s).iter().zip(&shown.local) {
            assert_eq!(*local, text != "火", "{text}");
        }
        assert!(!s.local_only);
    }

    #[tokio::test(start_paused = true)]
    async fn ai_result_is_capped_to_max_shown() {
        let (mut s, results, _) = mock_session(&["火", "木", "火木", "木火", "日火"]);
        type_keys(&mut s, "a a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let (g, r) = results.lock().unwrap().pop().unwrap();
        let shown = s.on_suggestions(g, r).unwrap();
        assert_eq!(shown.suggestions.len(), MAX_SHOWN);
    }

    #[tokio::test(start_paused = true)]
    async fn ai_result_after_advancing_local_candidate_is_dropped() {
        let (mut s, results, _) = mock_session(&["火"]);
        remember(&s, "日日日日", "火火木", Signal::Accepted);
        type_keys(&mut s, "a a a a ");
        assert_eq!(view(&s), ["火火木"]);
        type_keys(&mut s, "d "); // 打字吻合，推進
        assert_eq!(view(&s), ["火木"]);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let (g, r) = results.lock().unwrap().pop().unwrap();
        assert!(s.on_suggestions(g, r).is_none());
        assert_eq!(view(&s), ["火木"]);
    }

    #[tokio::test(start_paused = true)]
    async fn examples_go_to_cloud_only_when_enabled() {
        let (mut s, _, calls) = mock_session(&[]);
        remember(&s, "日日日日", "木火", Signal::Accepted);
        type_keys(&mut s, "a a a a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let example = vec![("日日日日".to_string(), "木火".to_string())];
        assert_eq!(calls.lock().unwrap().last().unwrap().examples, example);

        s.ai.as_mut().unwrap().profile.cloud = Some(true);
        type_keys(&mut s, "a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(calls.lock().unwrap().last().unwrap().examples.is_empty());

        s.config.privacy.learning_to_cloud = true;
        type_keys(&mut s, "a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(calls.lock().unwrap().last().unwrap().examples, example);
    }

    /// 內建詞與使用者詞各一份的詞語索引。
    fn words(builtin: &str, user: &str) -> Arc<WordIndex> {
        use crate::words::{WordFilter, WordList};
        let f = WordFilter::default();
        Arc::new(WordIndex::new(
            &WordList::parse(builtin, &f),
            &WordList::parse(user, &f),
        ))
    }

    #[test]
    fn word_completions_show_as_local_candidates() {
        let mut s = session();
        s.set_words(words("日日火木\n東東東\n", "日日木\n"));
        let r = type_keys(&mut s, "a a "); // 日日
        let mut shown: Vec<String> = r.suggestions.iter().map(|c| c.concat()).collect();
        shown.sort();
        assert_eq!(shown, ["木", "火木"]);
        assert_eq!(r.local, [true, true]);
    }

    #[test]
    fn known_word_check_needs_word_beyond_typed_text() {
        let w = words("台積電\n", "");
        assert!(
            forms_known_word(&w, "我想買台積", "電"),
            "和已輸入結尾接成詞"
        );
        assert!(forms_known_word(&w, "", "買台積電"), "候選本身含詞");
        assert!(
            forms_known_word(&w, "台積電漲", "台積電"),
            "已輸入與候選都有"
        );
        assert!(!forms_known_word(&w, "台積電", "漲了"), "只在已輸入文字中");
    }

    /// prompt 帶可能用到的詞：補完的詞在前；雲端 profile 只帶內建詞，開啟 learning_to_cloud 才帶使用者詞。
    #[tokio::test(start_paused = true)]
    async fn vocab_sends_user_words_to_cloud_only_when_enabled() {
        let (mut s, _, calls) = mock_session(&[]);
        s.set_words(words("日日火木\n", "火火日\n"));
        type_keys(&mut s, "d d a a "); // 火火日日
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(
            calls.lock().unwrap().last().unwrap().vocab,
            ["日日火木", "火火日"]
        );

        s.handle_key(Key::Esc, NONE);
        s.ai.as_mut().unwrap().profile.cloud = Some(true);
        type_keys(&mut s, "a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(calls.lock().unwrap().last().unwrap().vocab, ["日日火木"]);

        s.handle_key(Key::Esc, NONE);
        s.config.privacy.learning_to_cloud = true;
        type_keys(&mut s, "a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(
            calls.lock().unwrap().last().unwrap().vocab,
            ["日日火木", "火火日"]
        );
    }

    #[test]
    fn vocab_keeps_last_context_words_within_limit() {
        let list: String = (0..MAX_VOCAB + 2).map(|i| format!("詞{i}\n")).collect();
        let w = words(&list, "");
        let text: String = (0..MAX_VOCAB + 2).map(|i| format!("詞{i}，")).collect();
        let v = vocab(&w, "", &text, true);
        assert_eq!(v.len(), MAX_VOCAB);
        assert_eq!(v[0], "詞2");
        assert_eq!(v.last().unwrap(), &format!("詞{}", MAX_VOCAB + 1));
    }

    /// 使用者詞只能當補完詞時：雲端 profile 沒開啟 learning_to_cloud 不帶，開啟後才帶。
    #[test]
    fn vocab_completion_from_user_word_needs_cloud_consent() {
        let w = words("", "日日木\n");
        assert!(vocab(&w, "日日", "日日", false).is_empty());
        assert_eq!(vocab(&w, "日日", "日日", true), ["日日木"]);
    }

    /// 共同結尾不足 MIN_EXAMPLE_COMMON 字的紀錄不當範例（本機候選不受影響）。
    #[tokio::test(start_paused = true)]
    async fn examples_need_min_common_chars() {
        assert_eq!(MIN_EXAMPLE_COMMON, 4);
        let (mut s, _, calls) = mock_session(&[]);
        remember(&s, "日日", "木木", Signal::Accepted); // 共同 2 字
        remember(&s, "火日日日", "火火", Signal::Accepted); // 共同 3 字
        remember(&s, "日日日日", "木火", Signal::Accepted); // 共同 4 字
        type_keys(&mut s, "a a a a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let example = vec![("日日日日".to_string(), "木火".to_string())];
        assert_eq!(calls.lock().unwrap().last().unwrap().examples, example);
    }

    /// 先篩掉共同結尾太短的紀錄再取筆數：分數高的短結尾紀錄不會佔掉名額。
    #[tokio::test(start_paused = true)]
    async fn short_common_hits_do_not_take_example_slots() {
        let (mut s, _, calls) = mock_session(&[]);
        for _ in 0..5 {
            remember(&s, "日日", "木木", Signal::Accepted); // 共同 2 字，分數較高
        }
        remember(&s, "日日日日", "木火", Signal::Accepted);
        remember(&s, "日日日日", "火木", Signal::Accepted);
        type_keys(&mut s, "a a a a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let calls = calls.lock().unwrap();
        let examples = &calls.last().unwrap().examples;
        assert_eq!(examples.len(), 2);
        assert!(examples.iter().all(|(p, _)| p == "日日日日"));
    }

    /// 本機 profile 最多 MAX_LOCAL_EXAMPLES 筆範例，雲端 profile 最多 MAX_EXAMPLES 筆。
    #[tokio::test(start_paused = true)]
    async fn example_count_depends_on_profile() {
        let (mut s, _, calls) = mock_session(&[]);
        for text in ["木火", "火木", "木木", "火火", "木日", "火日"] {
            remember(&s, "日日日日", text, Signal::Accepted);
        }
        type_keys(&mut s, "a a a a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(
            calls.lock().unwrap().last().unwrap().examples.len(),
            MAX_LOCAL_EXAMPLES
        );

        s.handle_key(Key::Esc, NONE);
        s.ai.as_mut().unwrap().profile.cloud = Some(true);
        s.config.privacy.learning_to_cloud = true;
        type_keys(&mut s, "a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(
            calls.lock().unwrap().last().unwrap().examples.len(),
            MAX_EXAMPLES
        );
    }

    /// 在不可用雲端的 App 中學到的紀錄：本機 profile 的範例與本機候選照常使用，雲端範例不帶。
    #[tokio::test(start_paused = true)]
    async fn learned_in_cloud_disabled_app_is_not_sent_to_cloud() {
        let (mut s, _, calls) = mock_session(&[]);
        s.config.privacy.cloud_disabled_apps = vec!["secret".into()];
        s.set_app("secret", false);
        type_keys(&mut s, "a a a a ");
        show(&mut s, &["木火"]);
        s.handle_key(Key::Char('1'), OPT);
        assert_eq!(learned(&s, "日日日日"), [row("木火", 1, 0, 0)]);

        s.set_app("other", false);
        let r = type_keys(&mut s, "a a a a ");
        assert_eq!(r.suggestions, vec![vec!["木火"]], "本機候選照常出現");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let example = vec![("日日日日".to_string(), "木火".to_string())];
        assert_eq!(calls.lock().unwrap().last().unwrap().examples, example);

        s.handle_key(Key::Esc, NONE);
        s.ai.as_mut().unwrap().profile.cloud = Some(true);
        s.config.privacy.learning_to_cloud = true;
        type_keys(&mut s, "a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].examples.is_empty());
    }

    fn stats(s: &Session) -> LearnStats {
        s.learn.lock().unwrap().stats()
    }

    #[test]
    fn local_flags_follow_advance() {
        let mut s = with_suggestions(&["火木", "火日", "木"]);
        s.suggestion_local = vec![true, false, true];
        let r = type_keys(&mut s, "d "); // 火
        assert_eq!(view(&s), ["木", "日"]);
        assert_eq!(r.local, [true, false]);
    }

    #[test]
    fn stats_count_pick_on_local_candidate() {
        let mut s = session();
        remember(&s, "日日日日", "木火", Signal::Accepted);
        type_keys(&mut s, "a a a a ");
        assert_eq!(view(&s), ["木火"]);
        s.handle_key(Key::Char('1'), OPT);
        let st = stats(&s);
        assert_eq!((st.local_shown, st.local_adopted), (1, 1));
        assert_eq!((st.ai_shown, st.ai_adopted), (0, 0));
        assert_eq!(st.recorded_accepted, 2, "含 remember 的一次");
    }

    #[test]
    fn stats_count_typing_two_chars_of_ai_suggestion() {
        let mut s = session();
        type_keys(&mut s, "a a "); // 日日
        show(&mut s, &["火木日"]);
        type_keys(&mut s, "d c "); // 火木：吻合 2 字
        type_keys(&mut s, "c 。"); // 木：分歧
        assert!(s.episode.is_none());
        let st = stats(&s);
        assert_eq!((st.ai_shown, st.ai_adopted), (1, 1));
        assert_eq!((st.local_shown, st.local_adopted), (0, 0));
    }

    #[test]
    fn stats_one_matching_char_is_not_adopted() {
        let mut s = session();
        type_keys(&mut s, "a a ");
        show(&mut s, &["火木日"]);
        type_keys(&mut s, "d a 。"); // 只吻合「火」
        assert_eq!((stats(&s).ai_shown, stats(&s).ai_adopted), (1, 0));
    }

    #[test]
    fn stats_esc_counts_only_shown() {
        let mut s = session();
        type_keys(&mut s, "a a ");
        show(&mut s, &["火火"]);
        s.handle_key(Key::Esc, NONE);
        s.reset();
        let st = stats(&s);
        assert_eq!((st.ai_shown, st.ai_adopted), (1, 0));
        assert_eq!(st.local_shown, 0);
    }

    #[test]
    fn stats_not_counted_when_learning_off_or_excluded() {
        let cases = [
            ("x", cin_config("[privacy]\nlearning = false")),
            ("pw", cin_config("[privacy]\napp_blocklist = [\"pw\"]")),
        ];
        for (app, config) in cases {
            let mut s = session();
            s.set_config(config);
            s.set_app(app, false);
            type_keys(&mut s, "a a ");
            show(&mut s, &["火木"]);
            s.handle_key(Key::Char('1'), OPT);
            s.reset();
            assert_eq!(stats(&s), LearnStats::default(), "{app}");
        }
    }

    #[test]
    fn set_config_applies_learning_limits() {
        let mut s = session();
        remember(&s, "日日", "木火", Signal::Accepted);
        remember(&s, "日日", "木木", Signal::Typed);
        s.set_config(cin_config("[privacy]\nlearning_max_entries = 1"));
        assert_eq!(s.learn.lock().unwrap().len(), 1);
    }

    #[test]
    fn response_carries_focus_and_select_keys() {
        let engine = CinEngine::new(CinTable::parse(TOY).unwrap()).buffered(true);
        let mut s = Session::new(Box::new(engine), "cin", Config::default(), None);
        let r = type_keys(&mut s, "a c ");
        assert_eq!(r.select_keys, "123");
        assert_eq!(r.focus, None);
        let r = s.handle_key(Key::Left, NONE);
        assert_eq!(r.focus, Some((0, 1)));
        assert_eq!(session().handle_key(Key::Tab, NONE).focus, None);
        assert!(!r.inline);
        s.set_app("com.apple.Terminal", false);
        assert!(s.handle_key(Key::Left, NONE).inline, "預設名單中的終端機");
    }

    // ---- 錯字修正 ----

    /// 玩具字根表（整段組字）＋玩具詞庫（詞語「日火」「菓東」），開啟錯字修正。
    /// 玩具詞庫中「木」和「火」只差聲調（近音）：打「日木」會標示「木→火」。
    fn fixing_session(config: &str) -> Session {
        let homophones = Homophones::from_dictionary(&toy_dict());
        let engine = CinEngine::new(CinTable::parse(TOY).unwrap())
            .buffered(true)
            .homophones(Some(Arc::new(homophones)));
        let config = Config::parse(&format!("[correction]\nenabled = true\n{config}")).unwrap();
        let mut s = Session::new(Box::new(engine), "cin", config, None);
        s.set_phrases(toy_phrases());
        s
    }

    fn toy_dict() -> crate::engine::bopomofo::Dictionary {
        crate::engine::bopomofo::Dictionary::parse(include_str!(
            "../../../tests/fixtures/toy-phrases.txt"
        ))
    }

    fn toy_phrases() -> Arc<PhraseSet> {
        Arc::new(PhraseSet::from_dictionary(&toy_dict()))
    }

    fn mark(start: usize, len: usize, to: &str) -> Mark {
        Mark {
            start,
            len,
            alt: None,
            habit: false,
            to: to.into(),
        }
    }

    #[test]
    fn tab_selects_and_enter_applies_fix() {
        let mut s = fixing_session("");
        let r = type_keys(&mut s, "a c ");
        assert_eq!(r.engine.preedit, "日木");
        assert_eq!(r.marks, [mark(1, 1, "火")]);
        assert_eq!(r.fix_selected, None, "一開始沒有選");
        s.suggestions = vec![vec!["東".to_string()]];
        s.suggestion_local = vec![false];
        let r = s.handle_key(Key::Tab, NONE);
        assert!(r.engine.consumed);
        assert_eq!(r.fix_selected, Some(0));
        assert_eq!(r.engine.preedit, "日木", "Tab 只選擇");
        let r = s.handle_key(Key::Enter, NONE);
        assert!(r.engine.consumed);
        assert!(r.engine.commit.is_empty(), "Enter 只修正");
        assert_eq!(r.engine.preedit, "日火");
        assert!(r.marks.is_empty());
        assert_eq!(r.fix_selected, None);
        assert_eq!(r.suggestions, vec![vec!["東"]], "建議保留");
        // 修正處理完，Enter 照常送出句子；建議接在它之後，所以還在。
        let r = s.handle_key(Key::Enter, NONE);
        assert_eq!(r.engine.commit, "日火");
        assert_eq!(s.handle_key(Key::Char('1'), OPT).engine.commit, "東");
        assert_eq!(s.context.recent("", Instant::now()), "日火東");
    }

    #[test]
    fn enter_without_selection_commits_sentence() {
        let mut s = fixing_session("");
        assert_eq!(type_keys(&mut s, "a c ").marks.len(), 1);
        let r = s.handle_key(Key::Enter, NONE);
        assert_eq!(r.engine.commit, "日木", "沒選修正時 Enter 照常送出，不修正");
    }

    #[test]
    fn applying_fix_keeps_learning_episode() {
        let mut s = fixing_session("");
        type_keys(&mut s, "a c ");
        show(&mut s, &["東東"]);
        s.handle_key(Key::Tab, NONE);
        s.handle_key(Key::Enter, NONE); // 修正
        assert!(s.episode.as_ref().is_some_and(|ep| !ep.tab), "修正不算帶入");
        assert_eq!(s.handle_key(Key::Char('1'), OPT).engine.commit, "日火東東");
        assert_eq!(learned(&s, "日木"), [row("東東", 1, 0, 0)]);
        assert_eq!((stats(&s).ai_shown, stats(&s).ai_adopted), (1, 1));
    }

    #[test]
    fn fix_marks_shift_past_pending_code_and_tab_waits_for_it() {
        let mut s = fixing_session("");
        type_keys(&mut s, "a c ");
        s.handle_key(Key::Left, NONE);
        let r = type_keys(&mut s, "a");
        assert_eq!(r.engine.preedit, "日甲木");
        assert_eq!(r.marks, [mark(2, 1, "火")]);
        // 有字根時 Tab 不選修正（交給引擎，引擎不吃）。
        assert!(!s.handle_key(Key::Tab, NONE).engine.consumed);
        assert_eq!(s.fixes.len(), 1);
    }

    #[test]
    fn mark_covers_pending_symbols_inside_marked_word() {
        let mut s = Session::new(bopomofo(), "bopomofo", Config::default(), None);
        type_keys(&mut s, "su3cl3"); // 你好
        s.fixes = vec![Choice::new(ai_fix(0, "你好", "妳好"))];
        s.handle_key(Key::Left, NONE);
        let r = type_keys(&mut s, "a");
        assert_eq!(r.engine.preedit, "你ㄇ好");
        assert_eq!(r.marks, [mark(0, 3, "妳好")]);
        // 有未完成的符號時 Esc 先交給引擎（清掉組字），不只清標示。
        let r = s.handle_key(Key::Esc, NONE);
        assert_eq!(r.engine.preedit, "");
    }

    #[test]
    fn reselecting_same_char_clears_its_mark() {
        // 字根表：重選成一樣的「木」後，該字已固定，不再標示，Tab 照一般按鍵處理。
        let mut s = fixing_session("");
        type_keys(&mut s, "a c ");
        assert!(!s.handle_key(Key::Down, NONE).engine.candidates.is_empty());
        let r = s.handle_key(Key::Space, NONE);
        assert_eq!(r.engine.preedit, "日木");
        assert!(r.marks.is_empty());
        assert!(!s.handle_key(Key::Tab, NONE).engine.consumed);
        assert_eq!(s.engine.composed_text(), "日木");

        // 注音：「你」標示為「妳」，重選「你」後不再標示，Tab 也不會改掉它。
        use crate::engine::bopomofo::{BopomofoEngine, Dictionary};
        let dict = Dictionary::parse("ㄋㄧˇ 你 -3.0\nㄋㄧˇ 妳 -4.0\nㄏㄠˇ 好 -3.0\n");
        let config = Config::parse("[correction]\nenabled = true").unwrap();
        let mut s = Session::new(
            Box::new(BopomofoEngine::new(dict)),
            "bopomofo",
            config,
            None,
        );
        s.set_phrases(Arc::new(PhraseSet::from_dictionary(&Dictionary::parse(
            "ㄋㄧˇ-ㄏㄠˇ 妳好 -5.0\n",
        ))));
        assert_eq!(type_keys(&mut s, "su3cl3").marks, [mark(0, 1, "妳")]);
        s.handle_key(Key::Left, NONE);
        let r = s.handle_key(Key::Down, NONE);
        let i = r.engine.candidates.iter().position(|c| c == "你").unwrap();
        let r = s.handle_key(Key::Select(i), NONE);
        assert_eq!(r.engine.preedit, "你好");
        assert!(r.marks.is_empty());
        assert!(!s.handle_key(Key::Tab, NONE).engine.consumed);
        assert_eq!(s.engine.composed_text(), "你好");
    }

    #[test]
    fn tab_ignores_stale_fixes() {
        let mut s = fixing_session("");
        type_keys(&mut s, "a c ");
        s.fixes = vec![Choice::new(ai_fix(1, "火", "日"))]; // 該位置不是「火」
        let r = s.handle_key(Key::Tab, NONE);
        assert!(!r.engine.consumed, "沒有仍成立的修正時 Tab 照一般按鍵處理");
        assert!(r.marks.is_empty());
        assert_eq!(s.engine.composed_text(), "日木");
    }

    #[test]
    fn esc_dismisses_marks_until_sentence_changes() {
        let mut s = fixing_session("");
        type_keys(&mut s, "a c ");
        let r = s.handle_key(Key::Esc, NONE);
        assert!(r.engine.consumed);
        assert!(r.marks.is_empty());
        assert_eq!(r.engine.preedit, "日木", "第一次 Esc 只清標示");
        // 只動字根，句子沒變：不再標示。
        type_keys(&mut s, "d");
        let r = s.handle_key(Key::Backspace, NONE);
        assert!(r.marks.is_empty());
        let r = s.handle_key(Key::Esc, NONE);
        assert_eq!(r.engine.preedit, "", "再按 Esc 交給引擎");
        let r = type_keys(&mut s, "a c ");
        assert_eq!(r.marks, [mark(1, 1, "火")], "新的句子重新標示");
    }

    #[test]
    fn correction_disabled_or_unbuffered_marks_nothing() {
        let mut s = fixing_session("");
        s.set_config(Config::default());
        assert!(type_keys(&mut s, "a c ").marks.is_empty());
        let mut s = session();
        s.config.correction.enabled = true;
        s.set_phrases(toy_phrases());
        let r = type_keys(&mut s, "a c ");
        assert_eq!(r.engine.commit, "木", "沒開整段組字時照舊直接送出");
        assert!(r.marks.is_empty());
    }

    #[test]
    fn learned_text_is_used_only_when_learning_is_on() {
        for (learning, want) in [(true, 1), (false, 0)] {
            let mut s = fixing_session(&format!("[privacy]\nlearning = {learning}"));
            s.set_phrases(Arc::new(PhraseSet::default()));
            remember(&s, "今天天氣", "日火很好", Signal::Typed);
            let r = type_keys(&mut s, "a c ");
            assert_eq!(r.marks.len(), want, "learning = {learning}");
        }
    }

    #[test]
    fn flush_sends_composed_text_without_roots() {
        let mut s = fixing_session("");
        type_keys(&mut s, "a c d");
        assert_eq!(s.flush(), "日木");
        assert_eq!(s.context.recent("", Instant::now()), "日木");
        assert!(s.preedit.is_empty());
        assert!(!s.handle_key(Key::Backspace, NONE).engine.consumed);
        // 注音：不送出未完成的符號。
        let mut s = Session::new(bopomofo(), "bopomofo", Config::default(), None);
        type_keys(&mut s, "su3c");
        assert_eq!(s.flush(), "你");
    }

    fn habit(s: &Session, from: &str, to: &str) -> bool {
        s.learn.lock().unwrap().habits().is_active(from, to)
    }

    /// 打「日木」、Tab 選第一個修正、Enter 套用、Enter 送出。
    fn fix_and_send(s: &mut Session) {
        type_keys(s, "a c ");
        s.handle_key(Key::Tab, NONE);
        s.handle_key(Key::Enter, NONE);
        s.handle_key(Key::Enter, NONE);
    }

    #[test]
    fn applied_fixes_become_habits_and_are_tagged() {
        let mut s = fixing_session("");
        fix_and_send(&mut s);
        assert!(!habit(&s, "木", "火"), "一次還不算");
        assert_eq!(type_keys(&mut s, "a c ").marks, [mark(1, 1, "火")]);
        s.handle_key(Key::Tab, NONE);
        s.handle_key(Key::Enter, NONE);
        s.handle_key(Key::Enter, NONE);
        assert!(habit(&s, "木", "火"));
        let tagged = Mark {
            habit: true,
            ..mark(1, 1, "火")
        };
        assert_eq!(type_keys(&mut s, "a c ").marks, [tagged]);
    }

    #[test]
    fn learned_non_homophone_is_offered_and_applied() {
        // 「菓」不是「日」的同音、同碼字，但使用者常把「菓」打成「日」。
        let mut s = fixing_session("");
        for _ in 0..2 {
            s.learn
                .lock()
                .unwrap()
                .record_fix("日東", "菓東", true, true, unix_now());
        }
        let r = type_keys(&mut s, "a abc ");
        assert_eq!(r.engine.preedit, "日東");
        let want = Mark {
            habit: true,
            alt: Some(Box::new(mark(1, 1, "火"))),
            ..mark(0, 1, "菓")
        };
        assert_eq!(r.marks, [want]);
        s.handle_key(Key::Tab, NONE);
        let r = s.handle_key(Key::Enter, NONE);
        assert_eq!(r.engine.preedit, "菓東", "用「菓」的碼換掉");
    }

    #[test]
    fn reselect_and_retype_are_learned() {
        let mut s = fixing_session("");
        // 改選：「果」改成同碼的「菓」。
        for _ in 0..2 {
            type_keys(&mut s, "ab ");
            s.handle_key(Key::Space, NONE);
            s.handle_key(Key::Select(1), NONE);
            assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "菓");
        }
        assert!(habit(&s, "果", "菓"));
        // 刪掉最後一個字再打：「日木」→「日」→「日火」。
        for _ in 0..2 {
            type_keys(&mut s, "a c ");
            s.handle_key(Key::Esc, NONE); // 清掉標示，不套用
            s.handle_key(Key::Backspace, NONE);
            type_keys(&mut s, "d ");
            assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "日火");
        }
        assert!(habit(&s, "木", "火"));
    }

    #[test]
    fn retype_needs_same_position_and_nothing_else_changed() {
        let mut s = fixing_session("");
        for _ in 0..2 {
            // 刪兩個字再打回兩個字：不算。
            type_keys(&mut s, "a c ");
            s.handle_key(Key::Backspace, NONE);
            s.handle_key(Key::Backspace, NONE);
            type_keys(&mut s, "a d ");
            s.handle_key(Key::Enter, NONE);
            // 刪掉最後一個字後先移動游標再打：不算。
            type_keys(&mut s, "a c ");
            s.handle_key(Key::Backspace, NONE);
            s.handle_key(Key::Left, NONE);
            type_keys(&mut s, "d ");
            s.handle_key(Key::Enter, NONE);
        }
        assert!(s.learn.lock().unwrap().habits().is_empty());
    }

    #[test]
    fn esc_rejects_known_habits_only() {
        let mut s = fixing_session("");
        for _ in 0..2 {
            fix_and_send(&mut s);
        }
        assert!(habit(&s, "木", "火"));
        for _ in 0..2 {
            type_keys(&mut s, "a c ");
            s.handle_key(Key::Esc, NONE);
            s.handle_key(Key::Enter, NONE);
        }
        assert!(!habit(&s, "木", "火"), "拒絕多到不再多於套用就失效");
    }

    #[test]
    fn habits_are_not_learned_or_used_when_learning_off() {
        let mut s = fixing_session("[privacy]\nlearning = false");
        for _ in 0..2 {
            fix_and_send(&mut s);
        }
        assert!(s.learn.lock().unwrap().habits().is_empty());
        for _ in 0..2 {
            s.learn
                .lock()
                .unwrap()
                .record_fix("日東", "菓東", true, true, unix_now());
        }
        assert!(
            type_keys(&mut s, "a abc ")
                .marks
                .iter()
                .all(|m| !m.habit && m.to != "菓")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn ai_correction_gets_relevant_habits() {
        let (mut s, _, calls) = ai_fixing_session(vec![], "");
        for (from, to) in [
            ("日木", "日火"),
            ("日木", "日火"),
            ("果東", "菓東"),
            ("果東", "菓東"),
        ] {
            s.learn
                .lock()
                .unwrap()
                .record_fix(from, to, true, true, unix_now());
        }
        type_keys(&mut s, "a c ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let calls = calls.lock().unwrap().clone();
        // 「果→菓」和這句的位置無關，不附。
        let habits = &calls[0].habits;
        assert_eq!(habits.len(), 1);
        assert_eq!((habits[0].0, habits[0].1.to), ('木', '火'));
        assert_eq!(habits[0].1.contexts, [(Some('日'), None)]);
    }

    fn auto(start: usize, len: usize, from: &str) -> AutoMark {
        AutoMark {
            start,
            len,
            from: from.into(),
        }
    }

    #[test]
    fn user_rules_correct_automatically_and_esc_reverts() {
        let mut s = fixing_session("auto_rules = [\"日木→日火\", \"壞掉的規則\"]");
        let r = type_keys(&mut s, "a c ");
        assert_eq!(r.engine.preedit, "日火", "不用按 Tab");
        assert_eq!(r.auto, [auto(1, 1, "木")]);
        assert!(r.marks.is_empty(), "改過的字不再標示");
        // 繼續打字，自動改的標記還在，Esc 仍可復原。
        let r = type_keys(&mut s, "a ");
        assert_eq!(r.engine.preedit, "日火日");
        assert_eq!(r.auto, [auto(1, 1, "木")]);
        let r = s.handle_key(Key::Esc, NONE);
        assert!(r.engine.consumed);
        assert_eq!(r.engine.preedit, "日木日");
        assert!(r.auto.is_empty() && r.marks.is_empty());
        // 改回的字固定，不會又被自動改。
        let r = type_keys(&mut s, "a ");
        assert_eq!(r.engine.preedit, "日木日日");
        assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "日木日日");
        // 沒按 Esc 就照改後的送出。
        type_keys(&mut s, "a c ");
        assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "日火");
    }

    #[test]
    fn user_rules_can_use_any_char_with_a_code() {
        // 「果」不是「木」的同音、同碼字，但表中有碼：字根表照樣能自動改。
        let mut s = fixing_session("auto_rules = [\"木→果\"]");
        let r = type_keys(&mut s, "a c ");
        assert_eq!(r.engine.preedit, "日果");
        assert_eq!(r.auto, [auto(1, 1, "木")]);
    }

    #[test]
    fn learned_habits_auto_correct_only_when_enabled_and_proven() {
        let learn = |s: &Session, n: usize| {
            for _ in 0..n {
                s.learn
                    .lock()
                    .unwrap()
                    .record_fix("日木", "日火", true, true, unix_now());
            }
        };
        // 沒開啟：只標示。
        let mut s = fixing_session("");
        learn(&s, 3);
        let r = type_keys(&mut s, "a c ");
        assert!(r.auto.is_empty() && r.marks.len() == 1);
        // 開啟但只套用 2 次：只標示。
        let mut s = fixing_session("auto_learned = true");
        learn(&s, 2);
        assert!(type_keys(&mut s, "a c ").auto.is_empty());
        s.handle_key(Key::Enter, NONE);
        // 第 3 次（Tab、Enter 套用）之後就自動改。
        s.handle_key(Key::Esc, NONE);
        fix_and_send(&mut s);
        let r = type_keys(&mut s, "a c ");
        assert_eq!(r.engine.preedit, "日火");
        assert_eq!(r.auto, [auto(1, 1, "木")]);
        // Esc 復原算一次拒絕：之後不再自動改，只標示。
        s.handle_key(Key::Esc, NONE);
        s.handle_key(Key::Enter, NONE);
        let r = type_keys(&mut s, "a c ");
        assert!(r.auto.is_empty());
        assert_eq!(r.marks.len(), 1);
        // 學習關閉時學到的不自動改。
        let mut s = fixing_session("auto_learned = true\n[privacy]\nlearning = false");
        learn(&s, 3);
        assert!(type_keys(&mut s, "a c ").auto.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn esc_clears_all_marks() {
        let (mut s, results, _) =
            ai_fixing_session(vec![ai_fix(1, "木", "東"), ai_fix(0, "日", "果")], "");
        type_keys(&mut s, "a c ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let (g, r) = results.lock().unwrap().pop().unwrap();
        s.on_corrections(g, r).unwrap();
        s.handle_key(Key::Tab, NONE);
        let r = s.handle_key(Key::Esc, NONE);
        assert!(r.engine.consumed);
        assert_eq!(r.engine.preedit, "日木");
        assert!(r.marks.is_empty());
        assert_eq!(r.fix_selected, None);
        assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "日木");
    }

    #[tokio::test(start_paused = true)]
    async fn ai_fixes_conflicting_with_local_become_alternatives() {
        let (mut s, results, calls) =
            ai_fixing_session(vec![ai_fix(1, "木", "東"), ai_fix(0, "日", "果")], "");
        type_keys(&mut s, "a c ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].composed, "日木");
        assert!(!calls[0].slots.is_empty());
        let (g, r) = results.lock().unwrap().pop().unwrap();
        let r = s.on_corrections(g, r).unwrap();
        // 本機的「木→火」不被蓋掉，AI 的「木→東」成為它的另一個選擇；「日→果」自成一組。
        let with_alt = Mark {
            alt: Some(Box::new(mark(1, 1, "東"))),
            ..mark(1, 1, "火")
        };
        assert_eq!(r.marks, [mark(0, 1, "果"), with_alt]);
        assert_eq!(r.engine.preedit, "日木");
        assert_eq!(r.engine.cursor, 2);
        // Tab 依序巡迴：果、火、東，再回到果。
        let picks: Vec<Option<usize>> = (0..4)
            .map(|_| s.handle_key(Key::Tab, NONE).fix_selected)
            .collect();
        assert_eq!(picks, [Some(0), Some(1), Some(2), Some(0)]);
        assert_eq!(
            s.handle_key(Key::Tab, SHIFT).fix_selected,
            Some(2),
            "Shift+Tab 往回"
        );
        // 套用「木→東」，同組的「木→火」一起拿掉，「日→果」留著。
        let r = s.handle_key(Key::Enter, NONE);
        assert_eq!(r.engine.preedit, "日東");
        assert_eq!(r.marks, [mark(0, 1, "果")]);
        s.handle_key(Key::Tab, NONE);
        let r = s.handle_key(Key::Enter, NONE);
        assert_eq!(r.engine.preedit, "果東");
        assert!(r.marks.is_empty());
    }

    type FixResults = Arc<Mutex<Vec<(u64, Result<Vec<Fix>, AiError>)>>>;

    /// 接上 mock provider 的錯字修正工作階段：AI 回傳 `fixes`。
    fn ai_fixing_session(
        fixes: Vec<Fix>,
        extra: &str,
    ) -> (Session, FixResults, Arc<Mutex<Vec<CorrectionRequest>>>) {
        let results: FixResults = Arc::default();
        let sink = results.clone();
        let on_result: OnResult = Arc::new(move |g, r| {
            if let AiResult::Correction(r) = r {
                sink.lock().unwrap().push((g, r));
            }
        });
        let homophones = Homophones::from_dictionary(&toy_dict());
        let engine = CinEngine::new(CinTable::parse(TOY).unwrap())
            .buffered(true)
            .homophones(Some(Arc::new(homophones)));
        let config = cin_config(&format!("[correction]\nenabled = true\n{extra}"));
        let mut s = Session::new(
            Box::new(engine),
            "cin",
            config,
            Some((Handle::current(), on_result)),
        );
        s.set_phrases(toy_phrases());
        let mut mock = MockProvider::new(100, &[]);
        mock.fixes = Ok(fixes);
        let corrections = mock.corrections.clone();
        let profile = s.config.profiles["p"].clone();
        s.ai = s.start_ai("p".into(), profile, Arc::new(mock));
        (s, results, corrections)
    }

    fn ai_fix(start: usize, from: &str, to: &str) -> Fix {
        Fix {
            start,
            from: from.into(),
            to: to.into(),
            source: crate::engine::FixSource::Ai,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stale_ai_fixes_are_dropped() {
        let (mut s, results, _) = ai_fixing_session(vec![ai_fix(0, "日", "果")], "");
        type_keys(&mut s, "a c ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let (g, r) = results.lock().unwrap().pop().unwrap();
        type_keys(&mut s, "d "); // 句子變了
        assert!(s.on_corrections(g, r).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn ai_correction_respects_privacy_and_use_ai() {
        let cases = [
            ("pw", "[privacy]\napp_blocklist = [\"pw\"]"),
            ("x", "use_ai = false"),
        ];
        for (app, extra) in cases {
            let (mut s, _, calls) = ai_fixing_session(vec![], extra);
            s.set_app(app, false);
            if app == "x" {
                assert!(s.ai.is_some());
            }
            let r = type_keys(&mut s, "a c ");
            assert_eq!(r.marks.len(), 1, "本機修正照常：{app}");
            tokio::time::sleep(Duration::from_millis(1000)).await;
            assert!(calls.lock().unwrap().is_empty(), "{app}");
        }
        // 安全輸入也不送。
        let (mut s, _, calls) = ai_fixing_session(vec![], "");
        s.set_app("bank", true);
        type_keys(&mut s, "a c ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(calls.lock().unwrap().is_empty());
    }
}
