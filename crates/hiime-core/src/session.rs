//! 輸入工作階段：把輸入引擎、上下文快取、關聯字詞與錯字修正串起來。外殼每個按鍵只呼叫
//! [`Session::handle_key`]，AI 結果經 callback 回到外殼後，在主執行緒呼叫 [`Session::on_suggestions`]。
//!
//! 關聯字詞：依「已輸入的文字」（目前這段已送出的文字 + 引擎的 [`Engine::composed_text`]，不含未完成的
//! 符號或字根）列出可以接在後面的短詞，最多 [`MAX_SHOWN`] 個，外殼顯示成下拉清單。
//! - 文字改變（組好的句子變了，或送出了文字）就重算；只動未完成的符號或字根不重算。
//!   Backspace 例外：按了之後組字區是空的就只收起，免得每刪一個字就跳出清單；還有內容（含未完成的符號或字根）
//!   時照常，`[display] suggest_after_backspace` 關閉時也收起。
//! - 來源依序是：學習紀錄（最多 [`LEARNED_MAX`] 個）、詞庫（見 [`crate::assoc`]），兩者合計最多
//!   [`LOCAL_MAX`] 個；AI 的結果回來後接在最後面，已顯示的項目不重排，Option+N 才不會對到別的詞。
//! - 每一項是「已輸入的部分」和「要補上的部分」（[`ListItem`]），帶入時只送出補上的部分。
//! - Option+1..9：帶入第 N 個。組字中（候選窗開著、有未完成的符號也可以）先送出組好的句子
//!   （不含未完成的符號或字根，同 [`Session::flush`]），再接上選的詞，然後列出下一批。
//! - 收起清單：按 Enter 送出句子、按 Esc、按 Backspace（見上）、結尾是標點或空白，或按了交給 App 的
//!   其他非文字鍵。收起後文字沒變就不再出現。沒有未完成的符號、候選窗也沒開時，Esc 只收清單，不清組字區；清單已收起才
//!   交給引擎。
//! - 外殼讀到的游標前文和清單所接的文字對不上時（例如用滑鼠移動了游標）也收起，見
//!   [`Session::set_text_before`]。
//! - 暫停 AI、排除的 App／欄位時不顯示；沒有 AI profile 時照樣顯示本機的。
//!
//! AI 請求帶前文、目前這段與組好的句子。
//! - 外殼讀得到 App 中游標前的文字時（[`Session::set_text_before`]）用它，以最後一個換行切成前文與
//!   目前這段；讀不到時用上下文快取的段落（見 [`crate::context`]）。合計不超過 profile 的 `context_chars`。
//! - 每次重算或收起清單都換 generation，舊的結果不顯示。
//! - 學習紀錄中類似情境的詞放進 prompt 當範例，雲端 profile 要另外開啟 `learning_to_cloud`。
//!
//! 學習（見 [`crate::learn`]）：
//! - 點選時立刻記一筆「點選」。沒選的詞不記錄。
//! - 自行輸入的內容以「回合」收集：清單出現時開始（已輸入不足 2 字時紀錄查不到，延到下一次），記下
//!   接下去打的內容，至少 2 字才寫入。清單每個字都會換，不影響進行中的回合。
//! - 句末標點（。！？；換行）、收滿 30 字、交給 App 的非文字鍵（Enter、方向鍵…）、`reset`、`set_app`、
//!   游標移到別處（[`Session::set_text_before`]）結束回合；點選時寫入到目前為止的內容，從選的詞後面繼續收集。交給 App 的 Backspace（改已送出的
//!   文字）把收集到的內容丟掉重來；組字中的 Backspace 不影響。
//! - 回合結束時累計統計（[`crate::learn::LearnStats`]）：顯示過本機／AI 的詞各算一次，有點選就算採用，
//!   一回合只算一次。
//! - 安全輸入、黑名單 App、學習關閉時不記錄也不使用。
//! - 顯示的條件：紀錄的 prefix 與已輸入結尾相同至少 4 字（prefix 本身較短時要整個相同），而且點選過或
//!   自己打過至少 2 次。點選過的短詞照原樣顯示；自己打的內容和舊版的整句只取第一個詞，
//!   沒點選過而取出來全是虛字的不顯示。
//!
//! 錯字修正（`[correction]` 開啟時，見 [`crate::correct`]）：
//! - 組好的句子改變時：重新做本機判斷（詞語來自 [`Session::set_phrases`] 與學習紀錄），丟掉舊的
//!   AI 修正，並排程新的 AI 修正（`use_ai` 開啟、有可用的 AI profile、句子至少 2 字、有可修正的位置）。
//!   AI 的隱私規則和關聯字詞相同：排除的 App／欄位、不可用雲端時沒有 AI profile，就不送。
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
//! - 套用後句子沒變就不再重新判斷。
//! - 標示只留對引擎目前可修正位置仍成立的修正（修正不成立而另一個選擇成立時改標另一個）：候選窗關閉後
//!   （改選成同一個字詞時句子沒變，但該位置已固定）、AI 修正合併後、按 Tab 與 Enter 時都會重新檢查。
//! - 學習修正（套用、改選、刪掉重打）：句子送出後才學，那時後面的字都打完了。在背景請 AI 把送出的句子斷詞
//!   （`use_ai` 開啟且有可用的 AI profile），不能用、逾時或結果不對時用詞庫斷詞，再取出詞組記下
//!   （[`crate::correct::fix_phrase`]）。清掉沒送出的不學；拒絕當下就記。
//! - Enter 或 Esc 處理修正時會取消進行中的 AI 修正請求。有未完成的符號或字根時，Esc 照舊先交給引擎清掉它們。
//!
//! 自動選字（計次規則見 [`crate::learn`]）：
//! - 引擎送出文字後（Enter、選字就送出、帶入關聯詞、失焦收尾）取出選了哪些字，學習開啟且不是排除的
//!   App／欄位時計次。
//! - 組字區是空的時候，處理按鍵前先把常選的字交給引擎；組字途中不換，句子才不會自己變。
//!   學習關閉或排除的 App／欄位時給空的。
//!
//! 失焦收尾用 [`Session::flush`]：只送出組好的句子（不含未完成的符號或字根），記入上下文快取。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::runtime::Handle;

use crate::ai::scheduler::{OnResult, Scheduler};
use crate::ai::{
    AiError, AiProvider, CompletionRequest, CorrectionRequest, MAX_EXAMPLES, MAX_HABIT_HINTS,
    MAX_LOCAL_EXAMPLES, MAX_WORD_CHARS, MIN_EXAMPLE_COMMON, build_provider, clean_candidates,
};
use crate::assoc::{AssocIndex, TAIL_CHARS, is_common};
use crate::config::{AiProfile, Config, DEFAULT_CONTEXT_CHARS, ProviderKind};
use crate::context::{ContextCache, split_context};
use crate::correct::{
    AutoRule, Choice, FixHabits, Habit, PhraseSet, auto_fixes, char_change, char_pair, fix_phrase,
    local_fixes, parse_auto_rules, split_words,
};
use crate::engine::{Engine, EngineResponse, Fix, Key, Preferred};
use crate::learn::{Hit, LearnStore, MAX_TEXT_CHARS, MIN_COMMON_CHARS, Signal, clip, save_later};
use crate::words::WordFilter;

/// 學習紀錄當關聯詞：prefix 與已輸入結尾至少要有幾個字相同（prefix 較短時整個相同）。
const LEARNED_MIN_COMMON: usize = 4;
/// 學習紀錄最多佔幾個，留位置給詞庫。
const LEARNED_MAX: usize = 3;
/// 本機的關聯詞（學習紀錄與詞庫）最多幾個，留位置給 AI。
pub const LOCAL_MAX: usize = 5;
/// 清單最多幾個。
pub const MAX_SHOWN: usize = 7;
/// 收集自行輸入的內容時，遇到這些字元就結束回合。
const SENTENCE_END: [char; 5] = ['。', '！', '？', '；', '\n'];

/// 和按鍵一起送進來的修飾鍵。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    /// macOS Option（Windows 對應 Alt）。
    pub option: bool,
}

/// 關聯字詞清單的一項。
#[derive(Debug, Clone, PartialEq)]
pub struct ListItem {
    /// 已輸入的部分（已輸入文字的最後一個詞），只供顯示；沒有適合的詞時是空的。
    pub typed: String,
    /// 要補上的部分，帶入時送出。
    pub text: String,
    /// 來自本機（學習紀錄或詞庫），不是 AI 給的。
    pub local: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionResponse {
    /// 引擎回應；帶入關聯詞時 `commit` 是組好的句子加上補上的部分。
    pub engine: EngineResponse,
    /// 按 Space 會選的候選索引，見 [`Engine::default_candidate`]。
    pub default_candidate: usize,
    /// 目前的關聯字詞（最多 [`MAX_SHOWN`] 個），第 N 個用 Option+N 帶入；空表示不顯示清單。
    pub suggestions: Vec<ListItem>,
    /// 組字區中自動改過的字（外殼加虛底線並列出「已改」，Esc 復原），依位置排序。
    pub auto: Vec<AutoMark>,
    /// 組字區中要標示的錯字修正，依位置排序。
    pub marks: Vec<Mark>,
    /// Tab 選到的修正：依序攤開 `marks` 的每個修正與它的 `alt` 後的索引；`None` 表示還沒選。
    pub fix_selected: Option<usize>,
    /// preedit 中要特別標示的字（字元位置、長度），見 [`Engine::focus`]。
    pub focus: Option<(usize, usize)>,
    /// 查不到字的字根（打滿了，或沒打滿就按 Space）或注音音節（字元位置、長度），見 [`Engine::dead_code`]。
    pub dead_code: Option<(usize, usize)>,
    /// 候選窗的選字鍵，見 [`Engine::select_keys`]。
    pub select_keys: String,
    /// 目前的 App 在 `[display] inline_apps` 中：游標不在最後時，外殼在組字文字的游標處放「|」。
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

/// 一個錯字修正標示：preedit 中從第 `start` 個字元起的 `len` 個字元可以換成 `to`；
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

/// 一個回合：從清單出現起，收集使用者自己接下去打的內容，並累計統計。
#[derive(Default)]
struct Episode {
    /// 收集起點之前的已輸入文字。
    prefix: String,
    /// 收集起點時的組好句子；收集的內容接在它之後。
    base: String,
    /// 收集起點之後送出的文字。
    committed: String,
    /// 回合中顯示過本機／AI 的關聯詞。
    local_shown: bool,
    ai_shown: bool,
    /// 最後一次點選的是否為本機的詞；`None` 表示沒有點選。
    adopted_local: Option<bool>,
}

impl Episode {
    /// 從目前的位置重新開始收集，丟掉已收集的內容；統計不變。
    fn restart(&mut self, prefix: String, base: String) {
        self.prefix = prefix;
        self.base = base;
        self.committed.clear();
    }

    /// 收集起點之後的內容 = 送出的文字 + 目前組好的句子，去掉開頭的 `base`；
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
    preedit: String,
    /// preedit 中的游標（字元數）。
    cursor: usize,
    /// 引擎候選窗是否開著。
    candidates_open: bool,
    /// 組好的句子（上一次按鍵後的 `composed_text`）。
    base: String,
    /// 目前顯示的關聯字詞。
    suggestions: Vec<ListItem>,
    /// 清單（與進行中的 AI 請求）所接的已輸入文字。
    listed_for: String,
    /// 沒有使用 AI 時的原因，給 [`Session::ai_status`] 顯示。
    ai_off: String,
    /// 目前 profile 最近一次收到的結果摘要；換 profile 時清掉。
    last_outcome: Option<String>,
    /// 最近一次排程請求的時間，用來估計耗時（tokio 的時鐘，測試暫停時間時也準）。
    requested_at: Option<tokio::time::Instant>,
    /// 學習紀錄，多個工作階段（注音、字根表）共用。
    learn: Arc<Mutex<LearnStore>>,
    episode: Option<Episode>,
    /// 錯字修正用的已知詞語（注音詞庫），多個工作階段共用。
    phrases: Arc<PhraseSet>,
    /// 關聯字詞索引（注音詞庫與詞語檔的詞），多個工作階段共用。
    assoc: Arc<AssocIndex>,
    /// 過濾 AI 補充詞中的簡體字與大陸用語，多個工作階段共用。
    word_filter: Arc<WordFilter>,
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
    /// 使用者修過、等句子送出後要學的字。
    pending: Vec<PendingFix>,
    /// 自動改過、還沒送出的字（`from` 是原本的，`to` 是改成的；位置在 `base` 中）。
    auto: Vec<Fix>,
    /// 最新一次錯字修正請求的 generation 與當時組好的句子。
    correct_generation: u64,
    correct_for: String,
}

/// 使用者修過的一個字，等句子送出後才學。
struct PendingFix {
    /// 在組好的句子中的位置；前面增減字時跟著移動（見 [`Session::move_pending`]）。
    at: usize,
    /// 原本打的字與改成的字。
    wrong: char,
    right: char,
}

/// 學習修正時，等 AI 斷詞的上限。在背景執行，不用 profile 給即時建議的逾時。
const SEGMENT_TIMEOUT: Duration = Duration::from_secs(10);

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
            preedit: String::new(),
            cursor: 0,
            candidates_open: false,
            base: String::new(),
            suggestions: Vec::new(),
            listed_for: String::new(),
            ai_off: String::new(),
            last_outcome: None,
            requested_at: None,
            learn: Arc::new(Mutex::new(LearnStore::in_memory())),
            episode: None,
            phrases: Arc::new(PhraseSet::default()),
            assoc: Arc::new(AssocIndex::default()),
            word_filter: Arc::new(WordFilter::default()),
            fixes: Vec::new(),
            fix_selected: None,
            dismissed: String::new(),
            backspace: false,
            retype: None,
            pending: Vec::new(),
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

    /// 換成共用的關聯字詞索引（預設是空的）。
    pub fn set_assoc(&mut self, assoc: Arc<AssocIndex>) {
        self.assoc = assoc;
    }

    /// 換成共用的詞語過濾（預設是空的，不過濾）。
    pub fn set_word_filter(&mut self, filter: Arc<WordFilter>) {
        self.word_filter = filter;
    }

    fn apply_learn_limits(&self) {
        let p = &self.config.privacy;
        self.learn.lock().unwrap().set_limits(
            p.learning_max_entries,
            p.learning_retention_days,
            unix_now(),
        );
    }

    /// 切換目前的 App 或欄位狀態（`secure` 為安全輸入／密碼欄位）。重新決定 AI profile，並收起清單。
    pub fn set_app(&mut self, app: &str, secure: bool) {
        self.finish_episode();
        self.text_before = None;
        if self.app != app || self.secure != secure {
            // 在別的 App 修的字不帶過去：那裡的隱私規則可能不同。
            self.pending.clear();
        }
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

    /// 換成新的設定（設定視窗存檔後），以目前的 App／欄位重新決定 AI profile 並收起清單；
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

    /// 換掉輸入引擎（例如字根表換表），清掉組字狀態與清單。
    pub fn set_engine(&mut self, engine: Box<dyn Engine>) {
        self.engine = engine;
        self.reset();
    }

    /// 暫停或恢復 AI。暫停時停掉排程並收起清單，上下文快取照常記錄。
    pub fn set_ai_paused(&mut self, paused: bool) {
        self.ai_paused = paused;
        let app = self.app.clone();
        self.set_app(&app, self.secure);
    }

    /// 清除組字狀態與清單（例如焦點切換時），不送出任何文字；上下文快取保留。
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
        self.pending.clear();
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
                self.reject_fix(&original, &before);
            }
        }
        self.fixes.clear();
        self.fix_selected = None;
        self.cancel_correction();
        self.dismissed = self.base.clone();
        self.refresh_suggestions();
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
        self.learn_picks();
        self.preedit.clear();
        self.cursor = 0;
        self.candidates_open = false;
        self.on_text(&text, false);
        text
    }

    /// 外殼在組字區是空的時候讀到的、App 中游標前的文字；`None` 或空字串時改用上下文快取。不寫入快取。
    /// 結尾和清單所接的文字不同時（游標移到別處、貼上文字…）收起清單，進行中的 AI 結果也作廢。
    /// 不重算：這次按鍵可能就是 Option+N，會送出使用者沒看過的詞。和原本的目前這段不同時結束學習回合，
    /// 移動前後打的內容才不會接成同一筆。讀不到時無從判斷，清單與回合照舊。
    pub fn set_text_before(&mut self, text: Option<String>) {
        // 空字串視同讀不到：之後送出的文字不接在它後面，免得只剩剛送出的字、蓋掉快取。
        let text = text.filter(|t| !t.is_empty());
        if let Some(text) = &text {
            let current = text.rsplit('\n').next().unwrap_or("");
            if !same_tail(current, &self.listed_for) {
                self.clear_suggestions();
            }
            if self.episode.is_some() && !same_tail(current, &self.split_context().1) {
                self.finish_episode();
            }
        }
        self.text_before = text;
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

    /// 清除所有上下文快取與目前的清單。
    pub fn clear_context(&mut self) {
        self.context.clear_all();
        self.episode = None;
        self.clear_suggestions();
    }

    /// 學習紀錄清除後呼叫：丟掉進行中的回合（不寫入）與目前的清單（可能有清除前學到的詞），
    /// 上下文快取不動。
    pub fn discard_learning(&mut self) {
        self.episode = None;
        self.pending.clear();
        self.clear_suggestions();
    }

    /// 最新一次 AI 請求的 generation；[`Session::on_suggestions`] 只接受這一代的結果。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 收到 AI 結果：過濾後接在目前的清單後面，最多加 profile 的 `candidates` 個，已顯示的項目不動。
    /// 不是最新一代、出錯或沒有新的詞時回傳 `None`；否則回傳新的狀態。
    pub fn on_suggestions(
        &mut self,
        generation: u64,
        result: Result<Vec<String>, AiError>,
    ) -> Option<SessionResponse> {
        if generation != self.generation {
            return None;
        }
        let typed = self.typed();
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
        let shown = self.suggestions.len();
        let max = (shown + ai.profile.candidates).min(MAX_SHOWN);
        let last = self.assoc.last_word(&typed);
        for text in clean_candidates(raw, &typed, &self.assoc, &self.word_filter) {
            if self.suggestions.len() < max && !self.suggestions.iter().any(|s| s.text == text) {
                self.suggestions.push(ListItem {
                    typed: last.to_string(),
                    text,
                    local: false,
                });
            }
        }
        let added = self.suggestions.len() - shown;
        if added == 0 {
            self.last_outcome = Some(format!("上次：{secs:.1} 秒，模型有回應但沒有新的詞"));
            return None;
        }
        self.last_outcome = Some(format!("上次：{secs:.1} 秒，{added} 個詞"));
        self.note_shown(&typed);
        // 不是按鍵回應：引擎欄位只帶目前的 preedit，外殼只需更新清單。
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
            && let Some(r) = self.handle_list_key(key, mods)
        {
            return r;
        }
        if mods.option {
            // Option 組合鍵不是輸入法按鍵，交給 App。
            return self.respond(EngineResponse::pass());
        }
        self.backspace = key == Key::Backspace;
        if self.preedit.is_empty() {
            let preferred = self.preferred();
            self.engine.set_preferred(preferred);
        }
        let r = self.engine.handle_key(key);
        self.learn_picks();
        if let Some((before, after)) = self.engine.take_reselection() {
            self.note_fix(&before, &after);
        }
        let r = if r.consumed {
            // Backspace 後組字區空了，或設定不列時收起清單。
            let close = key == Key::Backspace
                && (r.preedit.is_empty() || !self.config.display.suggest_after_backspace);
            // Enter 送出句子、Esc 清掉組字後也收起；Enter 在候選窗中是選字，不送出。
            let show = !(close || key == Key::Esc || key == Key::Enter && !r.commit.is_empty());
            self.apply_engine(&r, show);
            if close {
                // 只刪掉未完成的符號或字根時句子沒變，apply_engine 不會收。
                self.clear_suggestions();
            }
            // 自動改字可能在 apply_engine 中改了組字區。
            EngineResponse {
                preedit: self.preedit.clone(),
                cursor: self.cursor,
                ..r
            }
        } else {
            r
        };
        if !r.consumed {
            match key {
                // 引擎不處理的可列印字元由 App 直接輸入，視同送出。
                Key::Char(c) => self.on_text(&c.to_string(), true),
                Key::Space => self.on_text(" ", true),
                // 上下文跟著 App 中的文字：Backspace 刪掉目前這段的最後一個字，回合收集的內容不可靠，
                // 重新開始收集，並收起清單（不重列，免得每刪一個字就跳一次）；其他按鍵（Enter、方向鍵…）
                // 結束回合、開始新的一段並收起清單。
                Key::Backspace => {
                    self.context.backspace(&self.app, Instant::now());
                    if let Some(text) = &mut self.text_before {
                        text.pop();
                    }
                    self.restart_episode();
                    self.clear_suggestions();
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

    /// `show` 見 [`Session::on_text`]。
    fn apply_engine(&mut self, r: &EngineResponse, show: bool) {
        self.preedit = r.preedit.clone();
        self.cursor = r.cursor;
        let closed = self.candidates_open && r.candidates.is_empty();
        self.candidates_open = !r.candidates.is_empty();
        self.on_text(&r.commit, show);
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
                    self.reject_fix(&self.base, &after);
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
            self.reject_fix(&self.base, &after);
        }
        if let Some(after) = applied(&self.base, &fix) {
            let before = self.base.clone();
            self.note_fix(&before, &after);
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
        // 修正不是使用者接下去的內容：收集起點的句子被改到時跟著換掉，回合照常進行。
        if let Some(ep) = &mut self.episode
            && let Some(taken) = ep.taken(&old)
            && ep.taken(&self.base).is_none()
            && let Some(head) =
                format!("{}{}", ep.committed, self.base).strip_suffix(taken.as_str())
        {
            ep.base = head.to_string();
        }
        self.retain_valid_fixes();
        self.refresh_suggestions();
        self.respond(EngineResponse {
            consumed: true,
            ..r
        })
    }

    /// 有清單時的按鍵；不是清單的按鍵（或要交給引擎）時回傳 `None`。
    fn handle_list_key(&mut self, key: Key, mods: Modifiers) -> Option<SessionResponse> {
        match key {
            Key::Char(c @ '1'..='9') if mods.option => self.pick(c as usize - '1' as usize),
            Key::Esc if !mods.option && !self.candidates_open && self.preedit == self.base => {
                self.clear_suggestions();
                Some(self.respond(EngineResponse {
                    consumed: true,
                    ..self.current()
                }))
            }
            _ => None,
        }
    }

    /// 帶入第 `i` 個關聯詞（Option+N）；沒有這一項時回傳 `None`。組字中先送出組好的句子，
    /// 未完成的符號或字根丟掉、候選窗關掉。
    fn pick(&mut self, i: usize) -> Option<SessionResponse> {
        let item = self.suggestions.get(i)?.clone();
        self.learn_pick(&item);
        let commit = self.engine.flush() + &item.text;
        self.learn_picks();
        self.preedit.clear();
        self.cursor = 0;
        self.candidates_open = false;
        self.on_text(&commit, true);
        Some(self.respond(EngineResponse {
            consumed: true,
            commit,
            ..Default::default()
        }))
    }

    /// 一個按鍵之後：送出的文字（可能為空）記入快取；文字有變時更新錯字修正、回合與清單。
    /// `show` 為假時（送出句子、Esc、Backspace 要收起時、失焦）只收起清單，不列新的。
    fn on_text(&mut self, commit: &str, show: bool) {
        if !commit.is_empty() {
            self.learn_pending(commit);
            self.context
                .record(&self.app, commit, self.secure, Instant::now());
            if let Some(text) = &mut self.text_before {
                text.push_str(commit);
            }
        }
        let composed = self.engine.composed_text();
        let changed = composed != self.base;
        let old = std::mem::replace(&mut self.base, composed);
        self.move_pending(&old);
        if changed {
            self.watch_retype(&old, commit.is_empty());
            self.update_fixes();
        }
        self.update_episode(commit);
        if !changed && commit.is_empty() {
            return;
        }
        if show {
            self.refresh_suggestions();
        } else {
            self.clear_suggestions();
        }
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
        let auto = auto_fixes(&self.base, &slots, &rules, &habits, &self.phrases, learned);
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
        // 和關聯字詞的範例一樣，雲端 profile 只在開啟「學習紀錄也送給雲端 profile」時才附，而且不附在不可用雲端
        // 的 App 中學到的。
        let cloud = self.ai.as_ref().is_some_and(|ai| ai.profile.is_cloud());
        let share = !cloud || self.config.privacy.learning_to_cloud;
        let relevant: Vec<Habit> = habits
            .all()
            .into_iter()
            .filter(|h| share && (!cloud || h.cloud_ok))
            .filter(|h| {
                let pair = char_pair(&h.from, &h.to);
                let mut alts = slots
                    .iter()
                    .flat_map(|s| s.alts.iter().map(move |a| (s, a)));
                alts.any(|(s, a)| char_pair(&s.text, &a.text) == pair)
            })
            .take(MAX_HABIT_HINTS)
            .cloned()
            .collect();
        let req = CorrectionRequest {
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

    /// 收起清單：取消 AI 請求，之後回來的舊結果都丟掉。
    fn clear_suggestions(&mut self) {
        self.suggestions.clear();
        self.generation += 1;
        if let Some(ai) = &mut self.ai {
            ai.scheduler.cancel();
        }
    }

    /// 已輸入的文字：目前這段已送出的文字 + 組好的句子。
    fn typed(&mut self) -> String {
        self.split_context().1 + &self.base
    }

    /// 文字改變後：重新列出本機的關聯詞，並排程 AI 請求。暫停 AI、排除的 App／欄位、還沒輸入文字，
    /// 或結尾是標點、空白時收起清單。
    fn refresh_suggestions(&mut self) {
        self.clear_suggestions();
        if self.ai_paused || self.context.is_excluded(&self.app, self.secure) {
            return;
        }
        let (background, current) = self.split_context();
        let typed = format!("{current}{}", self.base);
        if !typed.ends_with(char::is_alphanumeric) {
            return;
        }
        let hits = if self.learning_on() {
            self.learn.lock().unwrap().lookup(&typed, unix_now())
        } else {
            Vec::new()
        };
        self.suggestions = self.local_suggestions(&typed, &hits);
        self.note_shown(&typed);
        self.listed_for = typed;
        self.schedule_ai(background, current, &hits);
    }

    /// 本機的關聯詞：符合條件（見模組說明）的學習紀錄在前，其次是詞庫，最多 [`LOCAL_MAX`] 個。
    fn local_suggestions(&self, typed: &str, hits: &[Hit]) -> Vec<ListItem> {
        let mut out: Vec<ListItem> = Vec::new();
        let add = |out: &mut Vec<ListItem>, typed: &str, text: &str| {
            if !text.is_empty() && !out.iter().any(|s| s.text == text) {
                out.push(ListItem {
                    typed: typed.to_string(),
                    text: text.to_string(),
                    local: true,
                });
            }
        };
        let last = self.assoc.last_word(typed);
        for h in hits {
            if out.len() == LEARNED_MAX {
                break;
            }
            if h.common >= LEARNED_MIN_COMMON.min(h.prefix.chars().count())
                && h.is_positive()
                && (h.accepted >= 1 || h.typed >= 2)
            {
                let word = learned_word(h, &self.assoc);
                // 自己打的內容常以「的」「了」這類虛字開頭，列出來沒有幫助。
                if h.accepted >= 1 || !is_common(word) {
                    add(&mut out, last, word);
                }
            }
        }
        // 多取 LEARNED_MAX 個，和學習紀錄重複的去掉後仍補得滿。
        for (head, rest) in self.assoc.completions(typed, LOCAL_MAX + LEARNED_MAX) {
            if out.len() == LOCAL_MAX {
                break;
            }
            add(&mut out, head, rest);
        }
        out
    }

    fn schedule_ai(&mut self, background: String, context: String, hits: &[Hit]) {
        let Some(ai) = &mut self.ai else {
            return;
        };
        // 雲端 profile 要開啟 learning_to_cloud，而且只用可上雲的紀錄
        // （不是在不可用雲端的 App 中學到的）。
        let cloud = ai.profile.is_cloud();
        let max = match (cloud, self.config.privacy.learning_to_cloud) {
            (true, false) => 0,
            (true, true) => MAX_EXAMPLES,
            (false, _) => MAX_LOCAL_EXAMPLES,
        };
        let examples = hits
            .iter()
            .filter(|h| h.is_positive() && h.common >= MIN_EXAMPLE_COMMON && (!cloud || h.cloud_ok))
            .map(|h| (h.prefix.clone(), learned_word(h, &self.assoc).to_string()))
            .filter(|(_, text)| !text.is_empty())
            .take(max)
            .collect();
        let req = CompletionRequest {
            background,
            context,
            preedit: self.base.clone(),
            n: ai.profile.candidates,
            examples,
        };
        ai.scheduler.schedule(self.generation, req);
        self.requested_at = Some(tokio::time::Instant::now());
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

    /// 常選的字；學習關閉或排除的 App／欄位時是空的。
    fn preferred(&self) -> Arc<Preferred> {
        if self.learning_on() {
            self.learn.lock().unwrap().preferred(&self.ime)
        } else {
            Arc::default()
        }
    }

    /// 引擎送出文字後：取出選了哪些字並計次。不學習時也要取出丟掉，免得之後算進別的 App。
    fn learn_picks(&mut self) {
        let picks = self.engine.take_picks();
        if picks.is_empty() || !self.learning_on() {
            return;
        }
        self.learn
            .lock()
            .unwrap()
            .record_picks(&self.ime, &picks, unix_now());
        self.save_learning();
    }

    /// 提示了（或自動改了）`from` → `to` 卻沒有採用（見 [`LearnStore::reject_fix`]）；學習關閉或排除的
    /// App／欄位時不記。
    fn reject_fix(&self, from: &str, to: &str) {
        if !self.learning_on() {
            return;
        }
        self.learn
            .lock()
            .unwrap()
            .reject_fix(from, to, &self.phrases, unix_now());
        self.save_learning();
    }

    /// 使用者把句子從 `from` 改成 `to`（只差一個漢字才算），等句子送出後再學。同一個位置改了好幾次時
    /// 只算最初到最後，改回原本的字就不算。錯字修正關閉時沒有詞庫可以斷詞，不學。
    fn note_fix(&mut self, from: &str, to: &str) {
        let Some((at, mut wrong, right)) = char_change(from, to) else {
            return;
        };
        if !self.config.correction.enabled || !self.learning_on() {
            return;
        }
        if let Some(i) = self.pending.iter().position(|p| p.at == at) {
            let old = self.pending.remove(i);
            if old.right == wrong {
                wrong = old.wrong;
            }
        }
        if wrong != right {
            self.pending.push(PendingFix { at, wrong, right });
        }
    }

    /// 組好的句子從 `old` 變成 `self.base`：修過的字跟著前面增減的字移動，被刪掉的不學。
    fn move_pending(&mut self, old: &str) {
        let old: Vec<char> = old.chars().collect();
        let new: Vec<char> = self.base.chars().collect();
        if old.len() == new.len() {
            return; // 只換字：位置不變，送出時再看是不是改成的字。
        }
        let same = |(a, b): &(&char, &char)| a == b;
        let head = old.iter().zip(&new).take_while(same).count();
        let most = old.len().min(new.len()) - head;
        let tail = old.iter().rev().zip(new.iter().rev());
        let tail = tail.take(most).take_while(same).count();
        self.pending.retain_mut(|p| {
            if p.at >= old.len() - tail {
                p.at = p.at + new.len() - old.len();
                return true;
            }
            p.at < head
        });
    }

    /// 送出了 `commit`（`self.base` 還是送出前組好的句子）：學還留在裡面的修正，整句只斷詞一次。
    fn learn_pending(&mut self, commit: &str) {
        let mut pending = std::mem::take(&mut self.pending);
        let base: Vec<char> = self.base.chars().collect();
        let sent: Vec<char> = commit.chars().collect();
        pending.retain(|p| base.get(p.at) == Some(&p.right) && sent.starts_with(&base[..=p.at]));
        if pending.is_empty() || !self.learning_on() {
            return;
        }
        let cloud_ok = !self.config.privacy.cloud_disabled_apps.contains(&self.app);
        let ai = self.ai.as_ref().filter(|_| self.config.correction.use_ai);
        let ai = ai.map(|a| a.scheduler.provider());
        let sentence = commit.to_string();
        let (store, phrases) = (self.learn.clone(), self.phrases.clone());
        let clears = store.lock().unwrap().clears();
        let record = move |store: &Mutex<LearnStore>, phrases: &PhraseSet, words: &[String]| {
            let mut store = store.lock().unwrap();
            // 斷詞期間清除了學習紀錄：不要再寫回去。
            if store.clears() != clears {
                return;
            }
            for p in &pending {
                if let Some(h) = fix_phrase(words, p.at, p.wrong, phrases) {
                    store.record_fix(&h, cloud_ok, unix_now());
                }
            }
        };
        match (ai, &self.ai_runtime) {
            (Some(ai), Some((runtime, _))) => {
                let handle = runtime.clone();
                runtime.spawn(async move {
                    let words = ai.segment(sentence.clone());
                    let words = match tokio::time::timeout(SEGMENT_TIMEOUT, words).await {
                        Ok(Ok(words)) => words,
                        _ => split_words(&sentence, &phrases),
                    };
                    record(&store, &phrases, &words);
                    save_later(&store, &handle);
                });
            }
            _ => {
                record(&store, &phrases, &split_words(&sentence, &phrases));
                self.save_learning();
            }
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
            let new = new.to_string();
            self.note_fix(&before, &new);
        }
    }

    /// 清單顯示了（`typed` 是已輸入的文字）：沒有進行中的回合就開始一個，並記下顯示過的來源。
    fn note_shown(&mut self, typed: &str) {
        if self.suggestions.is_empty() || !self.learning_on() {
            return;
        }
        let ep = self.episode.get_or_insert_default();
        ep.local_shown |= self.suggestions.iter().any(|s| s.local);
        ep.ai_shown |= self.suggestions.iter().any(|s| !s.local);
        // 剛開始的回合，或起點只有 1 個字（太短，紀錄查不到）：從這裡開始收集。
        if ep.prefix.chars().count() < MIN_COMMON_CHARS {
            ep.restart(typed.to_string(), self.base.clone());
        }
    }

    /// 點選了 `item`（還沒送出）：先寫入點選前自行輸入的內容，再記一筆點選，之後從點選的詞後面繼續收集。
    fn learn_pick(&mut self, item: &ListItem) {
        if !self.learning_on() {
            return;
        }
        let mut ep = self.episode.take().unwrap_or_default();
        self.record_typed(&ep);
        let typed = self.typed();
        self.record(&typed, &item.text, Signal::Accepted);
        ep.adopted_local = Some(item.local);
        ep.restart(typed + &item.text, format!("{}{}", self.base, item.text));
        self.episode = Some(ep);
        self.save_learning();
    }

    /// 文字改變後（`self.base` 已更新）：記下送出的文字，到了句末或收滿 30 字就結束回合；
    /// 收集起點之前的文字被改掉時（prefix 已不可靠）重新開始收集。
    fn update_episode(&mut self, commit: &str) {
        let Some(ep) = &mut self.episode else {
            return;
        };
        ep.committed.push_str(commit);
        match ep.taken(&self.base) {
            None => self.restart_episode(),
            Some(t) if t.chars().count() >= MAX_TEXT_CHARS || t.contains(SENTENCE_END) => {
                self.finish_episode();
            }
            Some(_) => {}
        }
    }

    /// 丟掉回合收集到的內容，從目前的位置重新開始。
    fn restart_episode(&mut self) {
        let typed = self.typed();
        if let Some(ep) = &mut self.episode {
            ep.restart(typed, self.base.clone());
        }
    }

    /// 結束回合：累計統計、寫入收集的內容並排程延遲存檔。學習已關閉（例如回合中改了設定）時什麼都不記。
    fn finish_episode(&mut self) {
        let Some(ep) = self.episode.take() else {
            return;
        };
        if !self.learning_on() {
            return;
        }
        self.learn
            .lock()
            .unwrap()
            .count_round(ep.local_shown, ep.ai_shown, ep.adopted_local);
        self.record_typed(&ep);
        self.save_learning();
    }

    /// 寫入回合中自行輸入的內容，到第一個句末標點為止。
    fn record_typed(&self, ep: &Episode) {
        let Some(taken) = ep.taken(&self.base) else {
            return;
        };
        let taken = match taken.find(SENTENCE_END) {
            Some(i) => &taken[..i + taken[i..].chars().next().map_or(0, char::len_utf8)],
            None => taken.as_str(),
        };
        self.record(&ep.prefix, clip(taken), Signal::Typed);
    }

    fn record(&self, prefix: &str, text: &str, signal: Signal) {
        let cloud_ok = !self.config.privacy.cloud_disabled_apps.contains(&self.app);
        self.learn
            .lock()
            .unwrap()
            .record(prefix, text, signal, cloud_ok, unix_now());
    }

    /// 排程延遲存檔（沒有 runtime 時只放記憶體）。
    fn save_learning(&self) {
        if let Some((runtime, _)) = &self.ai_runtime {
            save_later(&self.learn, runtime);
        }
    }

    fn respond(&self, engine: EngineResponse) -> SessionResponse {
        SessionResponse {
            engine,
            default_candidate: self.engine.default_candidate(),
            suggestions: self.suggestions.clone(),
            auto: self.auto_marks(),
            marks: self.marks(),
            fix_selected: self.fix_selected,
            focus: self.engine.focus(),
            dead_code: self.engine.dead_code(),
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

/// 學習紀錄當關聯詞顯示的文字：點選過的短詞照原樣；自己打的內容和舊版的整句只取第一個詞。
fn learned_word<'a>(h: &'a Hit, assoc: &AssocIndex) -> &'a str {
    let text = match h.text.find(|c: char| !c.is_alphanumeric()) {
        Some(i) => &h.text[..i],
        None => h.text.as_str(),
    };
    if h.accepted > 0 && text.chars().count() <= MAX_WORD_CHARS {
        text
    } else {
        assoc.first_word(text)
    }
}

/// 兩段文字的結尾是否相同：外殼讀到的長度有上限，快取也可能比 App 中的文字長或短，所以只比兩邊都有的
/// 部分，最多 [`TAIL_CHARS`] 個字。只有一邊是空的算不同。
fn same_tail(a: &str, b: &str) -> bool {
    let mut pairs = a.chars().rev().zip(b.chars().rev()).take(TAIL_CHARS);
    a.is_empty() == b.is_empty() && pairs.all(|(a, b)| a == b)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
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

    /// 直接放入清單（略過 AI）。
    fn with_suggestions(texts: &[&str]) -> Session {
        let mut s = session();
        s.suggestions = texts.iter().map(|t| ai_item("", t)).collect();
        s
    }

    fn ai_item(typed: &str, text: &str) -> ListItem {
        ListItem {
            typed: typed.into(),
            text: text.into(),
            local: false,
        }
    }

    fn local_item(typed: &str, text: &str) -> ListItem {
        ListItem {
            local: true,
            ..ai_item(typed, text)
        }
    }

    /// 詞與分數做成的關聯字詞索引。
    fn assoc(words: &[(&str, f64)]) -> Arc<AssocIndex> {
        let text: String = words.iter().map(|(w, s)| format!("ㄅ {w} {s}\n")).collect();
        let dict = crate::engine::bopomofo::Dictionary::parse(&text);
        Arc::new(AssocIndex::from_dictionary(&dict))
    }

    /// 玩具字根表的字組成的詞：「日」後面可以接 7 個詞，「日火」可以接「木」。
    fn toy_assoc() -> Arc<AssocIndex> {
        assoc(&[
            ("日", -3.0),
            ("日火", -3.1),
            ("日木", -3.2),
            ("日東", -3.3),
            ("日果", -3.4),
            ("日菓", -3.5),
            ("日甲", -3.6),
            ("日乙", -3.7),
            ("日火木", -4.0),
        ])
    }

    fn view(s: &Session) -> Vec<String> {
        s.suggestions.iter().map(|s| s.text.clone()).collect()
    }

    #[test]
    fn tab_does_not_accept_suggestions() {
        // Tab 留給錯字修正：有清單也照常交給引擎，玩具表引擎不吃就交給 App（和其他非文字鍵一樣收起清單）。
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
        // 玩具表引擎不吃 Tab；關聯詞沒有被帶入。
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
    fn option_number_commits_only_the_added_part() {
        let mut s = session();
        s.set_assoc(toy_assoc());
        let r = type_keys(&mut s, "a "); // 沒開整段組字：送出「日」，組字區是空的
        assert_eq!(r.engine.commit, "日");
        assert_eq!(r.suggestions[0], local_item("日", "火"));
        // 超出範圍的 Option+N 不吃。
        assert!(!s.handle_key(Key::Char('9'), OPT).engine.consumed);
        let r = s.handle_key(Key::Char('1'), OPT);
        assert!(r.engine.consumed);
        assert_eq!(r.engine.commit, "火");
        assert_eq!(s.context.recent("", Instant::now()), "日火");
        // 接著列出下一批。
        assert_eq!(r.suggestions, [local_item("日火", "木")]);
    }

    /// 有游標前文時，帶入的詞也要接在它後面，下一批才對得上。
    #[test]
    fn pick_updates_text_before() {
        let mut s = session();
        s.set_assoc(toy_assoc());
        s.set_text_before(Some("今天".into()));
        type_keys(&mut s, "a ");
        let r = s.handle_key(Key::Char('1'), OPT);
        assert_eq!(s.text_before.as_deref(), Some("今天日火"));
        assert_eq!(r.suggestions, [local_item("日火", "木")]);
    }

    /// 整段組字：清單接在組好的句子後面，帶入時先送出句子。
    #[test]
    fn pick_while_composing_commits_sentence_first() {
        let engine = CinEngine::new(CinTable::parse(TOY).unwrap()).buffered(true);
        let mut s = Session::new(Box::new(engine), "cin", Config::default(), None);
        s.set_assoc(toy_assoc());
        let r = type_keys(&mut s, "c a ");
        assert_eq!(r.engine.preedit, "木日");
        assert_eq!(r.suggestions[0], local_item("日", "火"));
        type_keys(&mut s, "a"); // 未完成的字根不送
        let r = s.handle_key(Key::Char('1'), OPT);
        assert_eq!(r.engine.commit, "木日火");
        assert!(s.preedit.is_empty());
        assert_eq!(r.suggestions, [local_item("日火", "木")]);
    }

    #[test]
    fn local_items_are_capped_and_recomputed_on_text_change() {
        let mut s = session();
        s.set_assoc(toy_assoc());
        type_keys(&mut s, "a ");
        assert_eq!(view(&s), ["火", "木", "東", "果", "菓"], "本機最多 5 個");
        // 只動字根：清單不變。
        assert_eq!(type_keys(&mut s, "d").suggestions.len(), LOCAL_MAX);
        // 文字變了就重算，不必等清單用完。
        assert_eq!(s.handle_key(Key::Space, NONE).engine.commit, "火");
        assert_eq!(view(&s), ["木"]);
        // 交給 App 的 Backspace 刪掉「火」：收起清單，再打字才重新列出。
        assert!(!s.handle_key(Key::Backspace, NONE).engine.consumed);
        assert!(view(&s).is_empty());
        type_keys(&mut s, "a ");
        assert_eq!(view(&s).len(), LOCAL_MAX);
    }

    /// 關閉 `suggest_after_backspace`：組字中按 Backspace（刪字或只刪字根）就收起，再打字才列出。
    #[test]
    fn backspace_closes_the_list_when_turned_off() {
        let engine = CinEngine::new(CinTable::parse(TOY).unwrap()).buffered(true);
        let config = Config::parse("[display]\nsuggest_after_backspace = false\n").unwrap();
        let mut s = Session::new(Box::new(engine), "cin", config, None);
        s.set_assoc(toy_assoc());
        type_keys(&mut s, "a d ");
        assert_eq!(view(&s), ["木"]);
        let r = s.handle_key(Key::Backspace, NONE);
        assert_eq!(r.engine.preedit, "日");
        assert!(r.suggestions.is_empty(), "刪字");
        type_keys(&mut s, "d ");
        assert_eq!(view(&s), ["木"]);
        type_keys(&mut s, "a");
        let r = s.handle_key(Key::Backspace, NONE);
        assert_eq!(r.engine.preedit, "日火");
        assert!(r.suggestions.is_empty(), "只刪字根");
    }

    /// 選字就送出的字根表：刪掉最後一個字根後沒有待送出的內容，收起；還有字根時清單不變。
    #[test]
    fn backspace_deleting_last_root_closes_the_list() {
        let mut s = session();
        s.set_assoc(toy_assoc());
        type_keys(&mut s, "a ab");
        let r = s.handle_key(Key::Backspace, NONE);
        assert!(!r.engine.preedit.is_empty());
        assert_eq!(r.suggestions.len(), LOCAL_MAX);
        let r = s.handle_key(Key::Backspace, NONE);
        assert_eq!(r.engine.preedit, "");
        assert!(r.suggestions.is_empty());
    }

    /// 整段組字：刪到還有字時照常更新清單，刪空就收起；只刪字根時清單不變。
    #[test]
    fn backspace_emptying_composition_closes_the_list() {
        let engine = CinEngine::new(CinTable::parse(TOY).unwrap()).buffered(true);
        let mut s = Session::new(Box::new(engine), "cin", Config::default(), None);
        s.set_assoc(toy_assoc());
        s.set_text_before(Some("日".into()));
        type_keys(&mut s, "a d ");
        assert_eq!(view(&s), ["木"]);
        type_keys(&mut s, "a");
        let r = s.handle_key(Key::Backspace, NONE);
        assert_eq!(r.engine.preedit, "日火");
        assert_eq!(view(&s), ["木"], "只刪字根");
        let r = s.handle_key(Key::Backspace, NONE);
        assert_eq!(r.engine.preedit, "日");
        assert_eq!(view(&s).len(), LOCAL_MAX, "還有字");
        let r = s.handle_key(Key::Backspace, NONE);
        assert!(r.engine.consumed);
        assert_eq!(r.engine.preedit, "");
        assert!(r.suggestions.is_empty(), "刪空");
    }

    #[test]
    fn punctuation_and_enter_close_the_list() {
        let mut s = session();
        s.set_assoc(toy_assoc());
        type_keys(&mut s, "a ");
        assert!(type_keys(&mut s, "，").suggestions.is_empty());
        assert!(!type_keys(&mut s, "a ").suggestions.is_empty());
        assert!(s.handle_key(Key::Space, NONE).suggestions.is_empty());

        let engine = CinEngine::new(CinTable::parse(TOY).unwrap()).buffered(true);
        let mut s = Session::new(Box::new(engine), "cin", Config::default(), None);
        s.set_assoc(toy_assoc());
        assert!(!type_keys(&mut s, "a ").suggestions.is_empty());
        let r = s.handle_key(Key::Enter, NONE);
        assert_eq!(r.engine.commit, "日");
        assert!(r.suggestions.is_empty(), "送出句子就收起");
        assert!(
            type_keys(&mut s, "d").suggestions.is_empty(),
            "文字沒變不再出現"
        );
    }

    /// Esc：有未完成的符號時交給引擎；否則先只收清單，再按才清組字區。
    #[test]
    fn esc_closes_list_before_clearing_composition() {
        let mut s = Session::new(bopomofo(), "bopomofo", Config::default(), None);
        s.set_assoc(assoc(&[("你好", -4.0), ("你好嗎", -4.5)]));
        assert_eq!(type_keys(&mut s, "su3cl3").suggestions.len(), 1);
        let r = s.handle_key(Key::Esc, NONE);
        assert!(r.engine.consumed && r.suggestions.is_empty());
        assert_eq!(r.engine.preedit, "你好");
        // 游標前文變了但使用者沒打字：不再出現。
        s.set_text_before(Some("嗨".into()));
        assert!(type_keys(&mut s, "a").suggestions.is_empty());
        let r = s.handle_key(Key::Esc, NONE);
        assert_eq!(r.engine.preedit, "", "清單收起後 Esc 交給引擎");
        assert!(r.suggestions.is_empty());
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
        // 清單收起後 Esc 交給引擎（沒在組字就不吃）。
        assert!(!s.handle_key(Key::Esc, NONE).engine.consumed);
    }

    /// 游標移到別處：舊清單收起，Option+N 不會送出不相干的詞，打完下一個字才列新的。
    #[test]
    fn moved_cursor_closes_the_list() {
        for moved in ["謝謝", "日\n"] {
            let mut s = session();
            s.set_assoc(toy_assoc());
            s.set_text_before(Some("今天".into()));
            type_keys(&mut s, "a ");
            s.handle_key(Key::Char('1'), OPT);
            assert_eq!(view(&s), ["木"]);
            s.set_text_before(Some(moved.into()));
            assert!(!s.handle_key(Key::Char('1'), OPT).engine.consumed);
            assert!(type_keys(&mut s, "a").suggestions.is_empty(), "{moved:?}");
            assert!(!s.handle_key(Key::Space, NONE).suggestions.is_empty());
        }
    }

    /// 前文相同時清單留著，Option+N 可以連續帶入；讀不到、外殼只讀到結尾一段，或原本讀不到而用快取
    /// （和 App 中的文字長度不同）也一樣。
    #[test]
    fn same_text_before_keeps_the_list() {
        let long = "今".repeat(400);
        let tail = "今".repeat(298);
        for (first, second, third) in [
            (Some("今天"), Some("今天日"), Some("今天日火")),
            (Some("昨天\n"), Some("昨天\n日"), Some("昨天\n日火")),
            (
                Some(&long),
                Some(&format!("{tail}日")),
                Some(&format!("{tail}日火")),
            ),
            (None, None, None),
            (None, Some("日"), Some("日火")),
            (Some("今天"), None, None),
        ] as [(Option<&str>, Option<&str>, Option<&str>); 6]
        {
            let mut s = session();
            s.set_assoc(toy_assoc());
            type_keys(&mut s, "c "); // 快取中先有「木」
            s.clear_suggestions();
            s.set_text_before(first.map(Into::into));
            type_keys(&mut s, "a ");
            s.set_text_before(second.map(Into::into));
            assert_eq!(s.handle_key(Key::Char('1'), OPT).engine.commit, "火");
            s.set_text_before(third.map(Into::into));
            assert_eq!(s.handle_key(Key::Char('1'), OPT).engine.commit, "木");
        }
    }

    /// 游標移到別處時，進行中的 AI 結果作廢；前文相同時照常接上。
    #[tokio::test(start_paused = true)]
    async fn moved_cursor_drops_pending_ai_result() {
        for (now, kept) in [("今天日", true), ("謝謝", false)] {
            let (mut s, _, _) = mock_session(&["甲"]);
            s.set_text_before(Some("今天".into()));
            type_keys(&mut s, "a ");
            let g = s.generation();
            s.set_text_before(Some(now.into()));
            let r = s.on_suggestions(g, Ok(vec!["甲".into()]));
            assert_eq!(r.is_some(), kept, "{now}");
        }
    }

    /// 安全輸入與黑名單 App 不列清單（本機的也不列）。
    #[test]
    fn excluded_fields_show_no_list() {
        let config = Config::parse("[privacy]\napp_blocklist = [\"pw\"]\n").unwrap();
        for (app, secure, listed) in [
            ("ok", false, true),
            ("ok", true, false),
            ("pw", false, false),
        ] {
            let engine = CinEngine::new(CinTable::parse(TOY).unwrap()).buffered(true);
            let mut s = Session::new(Box::new(engine), "cin", config.clone(), None);
            s.set_assoc(toy_assoc());
            s.set_app(app, secure);
            let r = type_keys(&mut s, "a ");
            assert_eq!(r.engine.preedit, "日");
            assert_eq!(!r.suggestions.is_empty(), listed, "{app} {secure}");
        }
    }

    /// 有未完成的符號或候選窗開著時，Esc 先交給引擎，不是只收清單。
    #[test]
    fn esc_goes_to_engine_first_when_unfinished_or_choosing() {
        let new = || {
            let mut s = Session::new(bopomofo(), "bopomofo", Config::default(), None);
            s.set_assoc(assoc(&[("你好", -4.0), ("你好嗎", -4.5)]));
            assert_eq!(type_keys(&mut s, "su3cl3").suggestions.len(), 1);
            s
        };
        let mut s = new();
        assert_ne!(
            type_keys(&mut s, "a").engine.preedit,
            "你好",
            "有未完成的符號"
        );
        s.handle_key(Key::Esc, NONE);
        assert_eq!(s.preedit, "", "注音引擎的 Esc 一次清掉整個組字區");

        let mut s = new();
        let r = s.handle_key(Key::Down, NONE);
        assert!(!r.engine.candidates.is_empty() && r.engine.preedit == "你好");
        let r = s.handle_key(Key::Esc, NONE);
        assert!(r.engine.candidates.is_empty(), "引擎關掉候選窗");
        assert!(!s.candidates_open);
        assert_eq!(r.engine.preedit, "你好");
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
            s.on_suggestions(s.generation() + 1, Ok(vec!["好".into()]))
                .is_none()
        );
    }

    type Results = Arc<Mutex<Vec<(u64, Result<Vec<String>, AiError>)>>>;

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

    /// 打字 → debounce → mock provider → callback → on_suggestions → Option+1 帶入。
    #[tokio::test(start_paused = true)]
    async fn end_to_end_with_mock_provider() {
        let (mut s, results, calls) = mock_session(&["火木", "火"]);
        s.handle_key(Key::Char('a'), NONE);
        s.handle_key(Key::Space, NONE); // 送出「日」
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert_eq!(calls.lock().unwrap()[0].context, "日");
        // 字根表的字根不是組好的文字，不送。
        assert_eq!(calls.lock().unwrap()[0].preedit, "");
        let (g, r) = results.lock().unwrap().pop().unwrap();
        let shown = s.on_suggestions(g, r).unwrap();
        assert_eq!(shown.suggestions, [ai_item("", "火木"), ai_item("", "火")]);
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

    /// 沒打過字，只在已有文字的欄位按 Backspace：不列清單，也不送 AI 請求。
    #[tokio::test(start_paused = true)]
    async fn idle_backspace_lists_nothing() {
        let (mut s, _, calls) = mock_session(&["火"]);
        s.set_assoc(toy_assoc());
        for text in ["日日日", "日日", "日"] {
            s.set_text_before(Some(text.into()));
            let r = s.handle_key(Key::Backspace, NONE);
            assert!(!r.engine.consumed);
            assert!(r.suggestions.is_empty(), "{text}");
            tokio::time::sleep(Duration::from_millis(1000)).await;
        }
        assert!(calls.lock().unwrap().is_empty());
    }

    /// Backspace 取消等待中的請求；已經回來的舊結果也不再打開清單。
    #[tokio::test(start_paused = true)]
    async fn backspace_cancels_ai_request() {
        let (mut s, results, calls) = mock_session(&["火"]);
        type_keys(&mut s, "a a ");
        s.handle_key(Key::Backspace, NONE);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(calls.lock().unwrap().is_empty());
        type_keys(&mut s, "a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let (g, r) = results.lock().unwrap().pop().unwrap();
        s.handle_key(Key::Backspace, NONE);
        assert!(s.on_suggestions(g, r).is_none());
        assert!(s.suggestions.is_empty());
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
            s.handle_key(Key::Esc, NONE); // preedit 清空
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
        assert_eq!(s.ai_status(), "AI：p（m）・上次：0.7 秒，1 個詞");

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
        s.on_suggestions(g - 1, Ok(vec!["火".into()]));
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

    /// 注音工作階段，打好「你好」並放入接在它之後的關聯詞。
    fn bopomofo_with_suggestion(text: &str) -> Session {
        let mut s = Session::new(bopomofo(), "bopomofo", Config::default(), None);
        assert_eq!(type_keys(&mut s, "su3cl3").engine.preedit, "你好");
        s.suggestions = vec![ai_item("", text)];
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

    /// Enter 送出句子、Esc 收起清單後，進行中的請求作廢，晚回來的結果不顯示。
    #[tokio::test(start_paused = true)]
    async fn late_ai_result_is_not_shown_after_closing() {
        for key in [Key::Enter, Key::Esc] {
            let (mut s, results, calls) = mock_session_with(bopomofo(), "bopomofo", &["嗎"]);
            s.set_assoc(assoc(&[("你好", -4.0), ("你好嗎", -4.5)]));
            type_keys(&mut s, "su3cl3");
            let g = s.generation();
            tokio::time::sleep(Duration::from_millis(350)).await; // 已送出，等待回應中
            s.handle_key(key, NONE);
            tokio::time::sleep(Duration::from_millis(1000)).await;
            assert_eq!(calls.lock().unwrap().len(), 1);
            assert!(results.lock().unwrap().is_empty(), "已取消");
            // 取消與送出之間有競爭時，結果可能照樣交回來。
            assert!(s.on_suggestions(g, Ok(vec!["呀".into()])).is_none());
            assert!(s.suggestions.is_empty(), "{key:?}");
        }
    }

    // ---- 學習 ----

    /// 學習紀錄中和 `typed` 相關的 `(text, accepted, typed)`。
    fn learned(s: &Session, typed: &str) -> Vec<(String, u32, u32)> {
        let mut v: Vec<_> = s
            .learn
            .lock()
            .unwrap()
            .lookup(typed, unix_now())
            .into_iter()
            .map(|h| (h.text, h.accepted, h.typed))
            .collect();
        v.sort();
        v
    }

    fn row(text: &str, a: u32, t: u32) -> (String, u32, u32) {
        (text.to_string(), a, t)
    }

    /// 顯示關聯詞並記入回合（略過 AI），如同 AI 結果剛回來。
    fn show(s: &mut Session, texts: &[&str]) {
        s.suggestions = texts.iter().map(|t| ai_item("", t)).collect();
        let typed = s.typed();
        s.note_shown(&typed);
    }

    fn remember(s: &Session, prefix: &str, text: &str, signal: Signal) {
        s.learn
            .lock()
            .unwrap()
            .record(prefix, text, signal, true, unix_now());
    }

    #[test]
    fn pick_is_recorded_immediately_and_others_are_not() {
        let mut s = session();
        type_keys(&mut s, "a a "); // 日日
        show(&mut s, &["火", "木木"]);
        assert_eq!(s.handle_key(Key::Char('1'), OPT).engine.commit, "火");
        // 1 個字的詞也記；沒選的「木木」不記。
        assert_eq!(learned(&s, "日日"), [row("火", 1, 0)]);
        assert_eq!(s.learn.lock().unwrap().len(), 1);
    }

    #[test]
    fn typing_is_recorded_until_sentence_end() {
        let mut s = session();
        type_keys(&mut s, "a a "); // 日日
        show(&mut s, &["火火"]);
        type_keys(&mut s, "c a ");
        assert!(learned(&s, "日日").is_empty(), "句末之前還在收集");
        type_keys(&mut s, "。x");
        assert_eq!(learned(&s, "日日"), [row("木日。", 0, 1)]);
    }

    /// 清單每打一個字就換一次：收集不中斷，回合只算一次，沒選的詞不記。
    #[test]
    fn new_lists_do_not_cut_the_round() {
        let mut s = session();
        s.set_assoc(toy_assoc());
        type_keys(&mut s, "c a "); // 木日
        assert_eq!(view(&s).len(), LOCAL_MAX);
        for keys in ["d ", "a ", "d ", "a "] {
            type_keys(&mut s, keys);
            assert!(!s.suggestions.is_empty(), "每個字都有新的清單");
        }
        type_keys(&mut s, "。");
        assert_eq!(learned(&s, "木日"), [row("火日火日。", 0, 1)]);
        assert_eq!(s.learn.lock().unwrap().len(), 1);
        assert_eq!((stats(&s).local_shown, stats(&s).local_adopted), (1, 0));
    }

    /// 第一個字就有清單：起點延到 2 個字，紀錄才查得到。
    #[test]
    fn round_starting_at_first_char_is_still_recorded() {
        let mut s = session();
        s.set_assoc(toy_assoc());
        type_keys(&mut s, "a d a a 。"); // 日火日日。
        assert_eq!(learned(&s, "日火"), [row("日日。", 0, 1)]);
    }

    /// 點選前後自己打的內容分開記，點選的詞不會重複記成自行輸入。
    #[test]
    fn typing_around_a_pick_is_recorded_separately() {
        let mut s = session();
        type_keys(&mut s, "a a ");
        show(&mut s, &["火"]);
        type_keys(&mut s, "c c ");
        show(&mut s, &["東"]);
        s.handle_key(Key::Char('1'), OPT);
        type_keys(&mut s, "a d 。");
        assert_eq!(learned(&s, "日日"), [row("木木", 0, 1)]);
        assert_eq!(learned(&s, "木木"), [row("東", 1, 0)]);
        assert_eq!(learned(&s, "木東"), [row("日火。", 0, 1)]);
        // 一回合點選多次也只算一次。
        assert_eq!((stats(&s).ai_shown, stats(&s).ai_adopted), (1, 1));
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

    /// 游標移到別處：前後打的內容不接成同一筆；沒移動、讀不到時照常收集。
    #[test]
    fn moved_cursor_ends_episode() {
        for (first, now, text) in [
            (Some("今天"), Some("謝謝"), "木日"),
            (Some("今天"), Some("今天日日木日\n"), "木日"),
            (None, Some("謝謝"), "木日"),
            (Some("今天"), Some("今天日日木日"), "木日火火。"),
            (None, Some("日日木日"), "木日火火。"),
            (Some("今天"), None, "木日火火。"),
        ] {
            let mut s = session();
            s.set_text_before(first.map(Into::into));
            type_keys(&mut s, "a a ");
            show(&mut s, &["東東"]);
            type_keys(&mut s, "c a ");
            s.set_text_before(now.map(Into::into));
            type_keys(&mut s, "d d 。");
            let typed = format!("{}日日", first.unwrap_or(""));
            assert_eq!(learned(&s, &typed), [row(text, 0, 1)], "{first:?} {now:?}");
        }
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
        assert_eq!(learned(&s, "日日"), [row("木日", 0, 1)]);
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
            // 不記錄也不使用：清單沒有學到的詞。
            assert!(s.suggestions.is_empty(), "{app}");
            assert_eq!(
                s.learn.lock().unwrap().lookup("日日日日", unix_now()).len(),
                1,
                "{app}"
            );
        }
    }

    #[test]
    fn learned_words_show_without_ai_profile() {
        let mut s = session();
        assert!(s.ai.is_none());
        remember(&s, "日日日日", "木火", Signal::Accepted);
        remember(&s, "日日日日", "木木", Signal::Typed); // 只打過 1 次：不夠
        type_keys(&mut s, "a a a ");
        assert!(s.suggestions.is_empty(), "共同後綴不足 4 字");
        let r = type_keys(&mut s, "a ");
        assert_eq!(r.suggestions, [local_item("", "木火")]);
        // 帶入學到的詞也會學習。
        s.handle_key(Key::Char('1'), OPT);
        assert!(learned(&s, "日日日日").contains(&row("木火", 2, 0)));
    }

    /// prefix 本身不到 4 字（在開頭就點選）時，整個相同就算。
    #[test]
    fn short_learned_prefix_matches_as_a_whole() {
        let mut s = session();
        remember(&s, "日木", "火", Signal::Accepted);
        type_keys(&mut s, "a a c ");
        assert_eq!(view(&s), ["火"]);
    }

    /// 學習紀錄在詞庫前面，和詞庫重複的只列一次，合計最多 5 個。
    #[test]
    fn learned_words_come_before_dictionary() {
        let mut s = session();
        s.set_assoc(toy_assoc());
        remember(&s, "木日", "果", Signal::Accepted);
        type_keys(&mut s, "c a ");
        assert_eq!(view(&s), ["果", "火", "木", "東", "菓"]);
    }

    /// 自己打的內容與舊版的整句只取第一個詞；標點開頭的不顯示。
    #[test]
    fn long_learned_text_is_cut_to_first_word() {
        let mut s = session();
        s.set_assoc(assoc(&[("會議", -3.7), ("會議室", -4.7), ("在", -2.4)]));
        remember(&s, "日日日日", "會議室在三樓的最裡面", Signal::Accepted);
        remember(&s, "日日日日", "，好的", Signal::Accepted);
        for _ in 0..2 {
            remember(&s, "日日日日", "會議在", Signal::Typed);
        }
        type_keys(&mut s, "a a a a ");
        let mut shown = view(&s);
        shown.sort();
        assert_eq!(shown, ["會議", "會議室"]);
    }

    /// 自己打的內容取出來全是虛字時不列；點選過的照列。
    #[test]
    fn typed_function_words_are_not_listed() {
        for (signal, want) in [(Signal::Typed, vec![]), (Signal::Accepted, vec!["的"])] {
            let mut s = session();
            s.set_assoc(assoc(&[("的", -1.5), ("會議", -3.7)]));
            let text = match signal {
                Signal::Typed => "的會議",
                Signal::Accepted => "的",
            };
            for _ in 0..2 {
                remember(&s, "日日日日", text, signal);
            }
            type_keys(&mut s, "a a a a ");
            assert_eq!(view(&s), want);
        }
    }

    #[test]
    fn esc_dismisses_list_until_text_changes() {
        let mut s = session();
        remember(&s, "日日日日", "木火", Signal::Accepted);
        type_keys(&mut s, "a a a a ");
        assert_eq!(view(&s), ["木火"]);
        s.handle_key(Key::Esc, NONE);
        // 組字（字根）不改已輸入文字，清單不再出現。
        type_keys(&mut s, "a");
        assert!(s.suggestions.is_empty());
        s.handle_key(Key::Esc, NONE);
        type_keys(&mut s, "a a a a ");
        assert_eq!(view(&s), ["木火"]);
    }

    #[tokio::test]
    async fn paused_ai_shows_no_list() {
        let (mut s, _, _) = mock_session(&[]);
        remember(&s, "日日日日", "木火", Signal::Accepted);
        s.set_ai_paused(true);
        type_keys(&mut s, "a a a a ");
        assert!(s.suggestions.is_empty());
    }

    /// AI 的結果只接在後面：不重排、不重複，本機已滿 5 個時仍有 2 格。
    #[tokio::test(start_paused = true)]
    async fn ai_words_are_appended_without_reordering() {
        let (mut s, results, _) = mock_session(&["乙", "火", "日甲", "，", "木火", "東東"]);
        s.set_assoc(toy_assoc());
        let before = type_keys(&mut s, "a ").suggestions;
        assert_eq!(before.len(), LOCAL_MAX, "AI 回來前就出現");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let (g, r) = results.lock().unwrap().pop().unwrap();
        let shown = s.on_suggestions(g, r).unwrap().suggestions;
        assert_eq!(shown.len(), MAX_SHOWN);
        assert_eq!(shown[..LOCAL_MAX], before);
        // 「火」已經有了；「日甲」去掉和已輸入重疊的「日」。
        assert_eq!(
            shown[LOCAL_MAX..],
            [ai_item("日", "乙"), ai_item("日", "甲")]
        );
        assert_eq!(s.handle_key(Key::Char('6'), OPT).engine.commit, "乙");
    }

    /// AI 給的都已經在清單裡：沒有新狀態，清單照舊。
    #[tokio::test(start_paused = true)]
    async fn ai_result_without_new_words_changes_nothing() {
        let (mut s, results, _) = mock_session(&["火", "木"]);
        s.set_assoc(toy_assoc());
        type_keys(&mut s, "a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let (g, r) = results.lock().unwrap().pop().unwrap();
        assert!(s.on_suggestions(g, r).is_none());
        assert_eq!(s.suggestions.len(), LOCAL_MAX);
        assert!(s.ai_status().ends_with("模型有回應但沒有新的詞"));
    }

    #[tokio::test(start_paused = true)]
    async fn ai_words_are_capped_to_candidates() {
        let (mut s, results, _) = mock_session(&["火", "木", "火木", "木火", "日火"]);
        type_keys(&mut s, "a a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let (g, r) = results.lock().unwrap().pop().unwrap();
        s.on_suggestions(g, r).unwrap();
        assert_eq!(view(&s), ["火", "木", "火木"], "candidates 預設 3");
    }

    #[tokio::test(start_paused = true)]
    async fn ai_result_for_older_text_is_dropped() {
        let (mut s, results, _) = mock_session(&["甲"]);
        s.set_assoc(toy_assoc());
        type_keys(&mut s, "a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let (g, r) = results.lock().unwrap().pop().unwrap();
        type_keys(&mut s, "d "); // 又打了一個字
        assert!(s.on_suggestions(g, r).is_none());
        assert_eq!(view(&s), ["木"]);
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

    /// 共同結尾不足 MIN_EXAMPLE_COMMON 字的紀錄不當範例。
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

    /// 在不可用雲端的 App 中學到的紀錄：本機 profile 的範例與清單照常使用，雲端範例不帶。
    #[tokio::test(start_paused = true)]
    async fn learned_in_cloud_disabled_app_is_not_sent_to_cloud() {
        let (mut s, _, calls) = mock_session(&[]);
        s.config.privacy.cloud_disabled_apps = vec!["secret".into()];
        s.set_app("secret", false);
        type_keys(&mut s, "a a a a ");
        show(&mut s, &["木火"]);
        s.handle_key(Key::Char('1'), OPT);
        assert_eq!(learned(&s, "日日日日"), [row("木火", 1, 0)]);

        s.set_app("other", false);
        let r = type_keys(&mut s, "a a a a ");
        assert_eq!(r.suggestions, [local_item("", "木火")], "清單照常出現");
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
    fn stats_count_pick_on_local_word() {
        let mut s = session();
        remember(&s, "日日日日", "木火", Signal::Accepted);
        type_keys(&mut s, "a a a a ");
        assert_eq!(view(&s), ["木火"]);
        s.handle_key(Key::Char('1'), OPT);
        s.reset(); // 回合結束時才累計
        let st = stats(&s);
        assert_eq!((st.local_shown, st.local_adopted), (1, 1));
        assert_eq!((st.ai_shown, st.ai_adopted), (0, 0));
        assert_eq!(st.recorded_accepted, 2, "含 remember 的一次");
    }

    /// 打的字剛好和清單相同不算採用。
    #[test]
    fn stats_typing_the_same_word_is_not_adopted() {
        let mut s = session();
        type_keys(&mut s, "a a ");
        show(&mut s, &["火木"]);
        type_keys(&mut s, "d c 。");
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
        assert_eq!(s.handle_key(Key::Left, NONE).focus, None);
        let r = s.handle_key(Key::Down, NONE);
        assert_eq!(r.focus, Some((0, 1)));
        assert_eq!(session().handle_key(Key::Tab, NONE).focus, None);
        assert!(!r.inline);
        s.set_app("com.apple.Terminal", false);
        assert!(s.handle_key(Key::Left, NONE).inline, "預設名單中的終端機");
    }

    #[test]
    fn response_carries_dead_code() {
        let engine = CinEngine::new(CinTable::parse(TOY).unwrap()).buffered(true);
        let mut s = Session::new(Box::new(engine), "cin", Config::default(), None);
        // 打到最長碼長為止（多的鍵忽略）。
        let r = type_keys(&mut s, "a dddddd");
        let len = r.engine.preedit.chars().count() - 1;
        assert_eq!(r.dead_code, Some((1, len)));
        assert_eq!(s.handle_key(Key::Backspace, NONE).dead_code, None);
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

    fn typo(from: &str, to: &str) -> Habit {
        Habit {
            from: from.into(),
            to: to.into(),
            ..Default::default()
        }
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
        s.set_assoc(assoc(&[("日火", -4.0), ("日火東", -4.5)]));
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
        assert_eq!(
            r.suggestions,
            [local_item("日火", "東")],
            "清單依修正後的句子重算"
        );
        // 修正處理完，Enter 照常送出句子。
        let r = s.handle_key(Key::Enter, NONE);
        assert_eq!(r.engine.commit, "日火");
        assert_eq!(s.context.recent("", Instant::now()), "日火");
    }

    /// ㄣ／ㄥ 不分：字根表與注音都標示「因該→應該」並能套用。
    #[test]
    fn nasal_typo_is_marked_in_table_and_bopomofo() {
        use crate::engine::bopomofo::{BopomofoEngine, Dictionary};
        let dict =
            || Dictionary::parse("ㄧㄣ 因 -3.0\nㄧㄥ 應 -3.2\nㄍㄞ 該 -3.0\nㄧㄥ-ㄍㄞ 應該 -3.1\n");
        let table = "%selkey 123\n%keyname begin\na 甲\nb 乙\nc 丙\n%keyname end\n\
            %chardef begin\na 因\nbbb 應\nc 該\n%chardef end\n";
        let cin = CinEngine::new(CinTable::parse(table).unwrap())
            .buffered(true)
            .homophones(Some(Arc::new(Homophones::from_dictionary(&dict()))));
        let engines: [(Box<dyn Engine>, &str, &str); 2] = [
            (Box::new(cin), "cin", "a c "),
            (Box::new(BopomofoEngine::new(dict())), "bopomofo", "up e9 "),
        ];
        for (engine, ime, keys) in engines {
            let config = Config::parse("[correction]\nenabled = true\n").unwrap();
            let mut s = Session::new(engine, ime, config, None);
            s.set_phrases(Arc::new(PhraseSet::from_dictionary(&dict())));
            let r = type_keys(&mut s, keys);
            assert_eq!(r.engine.preedit, "因該", "{ime}");
            assert_eq!(r.marks, [mark(0, 1, "應")], "{ime}");
            s.handle_key(Key::Tab, NONE);
            assert_eq!(s.handle_key(Key::Enter, NONE).engine.preedit, "應該");
            assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "應該");
        }
    }

    /// 漏改送出過的「因該」仍要標；詞語檔收了，或反方向的常修正詞組生效後就不再標。
    #[test]
    fn sent_homophone_typo_is_marked_until_the_user_confirms_it() {
        use crate::engine::bopomofo::{BopomofoEngine, Dictionary, USER_WORD_SCORE};
        use crate::words::{WordFilter, WordList};
        let table = "%selkey 123\n%keyname begin\na 甲\nb 乙\nc 丙\n%keyname end\n\
            %chardef begin\na 因\nbbb 應\nc 該\n%chardef end\n";
        // （詞語檔，修正 2 次的詞組，標不標）
        let cases = [
            ("", None, true),
            ("因該\n", None, false),
            ("", Some(("應該", "因該")), false),
            ("", Some(("應為", "因為")), true), // 同一對字，但詞組不同
        ];
        for (user_words, habit, marked) in cases {
            let dict = || {
                let mut dict = Dictionary::parse(
                    "ㄧㄣ 因 -3.0\nㄧㄥ 應 -3.2\nㄍㄞ 該 -3.0\nㄧㄥ-ㄍㄞ 應該 -2.9\n",
                );
                let words = WordList::parse(user_words, &WordFilter::default());
                dict.add_words(&words, USER_WORD_SCORE);
                dict
            };
            let cin = CinEngine::new(CinTable::parse(table).unwrap())
                .buffered(true)
                .homophones(Some(Arc::new(Homophones::from_dictionary(&dict()))));
            let engines: [(Box<dyn Engine>, &str, &str); 2] = [
                (Box::new(cin), "cin", "a c "),
                (Box::new(BopomofoEngine::new(dict())), "bopomofo", "up e9 "),
            ];
            for (engine, ime, keys) in engines {
                let case = format!("{ime} {user_words:?} {habit:?}");
                let config = Config::parse("[correction]\nenabled = true\n").unwrap();
                let mut s = Session::new(engine, ime, config, None);
                s.set_phrases(Arc::new(PhraseSet::from_dictionary(&dict())));
                remember(&s, "今天天氣", "因該", Signal::Typed);
                if let Some((from, to)) = habit {
                    for _ in 0..2 {
                        let mut store = s.learn.lock().unwrap();
                        store.record_fix(&typo(from, to), true, unix_now());
                    }
                }
                let r = type_keys(&mut s, keys);
                assert_eq!(r.engine.preedit, "因該", "{case}");
                if !marked {
                    assert!(r.marks.is_empty(), "{case}");
                    continue;
                }
                assert_eq!(r.marks, [mark(0, 1, "應")], "{case}");
                assert!(s.handle_key(Key::Esc, NONE).marks.is_empty(), "{case}");
                assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "因該");
                assert_eq!(type_keys(&mut s, keys).marks, [mark(0, 1, "應")], "{case}");
            }
        }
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
        assert!(
            s.episode
                .as_ref()
                .is_some_and(|ep| ep.adopted_local.is_none()),
            "修正不算點選"
        );
        type_keys(&mut s, "a a 。");
        assert_eq!(learned(&s, "日木"), [row("日日。", 0, 1)]);
        assert_eq!((stats(&s).ai_shown, stats(&s).ai_adopted), (1, 0));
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

    /// 注音工作階段，詞庫有「因該／應該」與可以接在後面的詞；`config` 是 `[correction]` 的其他設定。
    fn rejecting_session(config: &str) -> Session {
        use crate::engine::bopomofo::{BopomofoEngine, Dictionary};
        let dict =
            Dictionary::parse("ㄧㄣ 因 -3.0\nㄧㄥ 應 -3.2\nㄍㄞ 該 -3.0\nㄧㄥ-ㄍㄞ 應該 -3.1\n");
        let phrases = PhraseSet::from_dictionary(&dict);
        let config = Config::parse(&format!("[correction]\nenabled = true\n{config}")).unwrap();
        let engine = Box::new(BopomofoEngine::new(dict));
        let mut s = Session::new(engine, "bopomofo", config, None);
        s.set_phrases(Arc::new(phrases));
        s
    }

    /// 有錯字標示時打出查不到的音節（ㄌㄜˋ）：標示留著，Tab、Esc 先交給引擎，刪掉它之後才又能選修正。
    #[test]
    fn rejected_syllable_keeps_marks_until_removed() {
        let new = || {
            let mut s = rejecting_session("");
            let r = type_keys(&mut s, "up e9 xk4");
            assert_eq!(r.engine.preedit, "因該ㄌㄜˋ");
            assert_eq!(r.dead_code, Some((2, 3)));
            assert_eq!(r.marks, [mark(0, 1, "應")]);
            s
        };
        let mut s = new();
        let r = s.handle_key(Key::Tab, NONE);
        assert!(!r.engine.consumed);
        assert_eq!(r.fix_selected, None);
        assert_eq!(r.dead_code, Some((2, 3)));
        // 刪聲調、ㄜ、ㄌ。
        let r = s.handle_key(Key::Backspace, NONE);
        assert_eq!((r.engine.preedit.as_str(), r.dead_code), ("因該ㄌㄜ", None));
        s.handle_key(Key::Backspace, NONE);
        let r = s.handle_key(Key::Backspace, NONE);
        assert_eq!(r.engine.preedit, "因該");
        assert_eq!(r.marks, [mark(0, 1, "應")]);
        assert_eq!(s.handle_key(Key::Tab, NONE).fix_selected, Some(0));

        // 和打到一半的音節一樣，Esc 一次清掉整句。
        let r = new().handle_key(Key::Esc, NONE);
        assert!(r.engine.consumed);
        assert_eq!((r.engine.preedit.as_str(), r.dead_code), ("", None));
        assert!(r.marks.is_empty());
    }

    /// 紅字在標示的字前面時，標示跟著往後移，包含聲調符號。
    #[test]
    fn marks_shift_past_rejected_syllable() {
        let mut s = rejecting_session("");
        type_keys(&mut s, "up e9 ");
        s.handle_key(Key::Left, NONE);
        s.handle_key(Key::Left, NONE);
        let r = type_keys(&mut s, "xk4");
        assert_eq!(r.engine.preedit, "ㄌㄜˋ因該");
        assert_eq!(r.dead_code, Some((0, 3)));
        assert_eq!(r.marks, [mark(3, 1, "應")]);
    }

    /// 自動改過字之後打出查不到的音節：改過的標記留著，刪掉紅字後 Esc 仍可改回來。
    #[test]
    fn rejected_syllable_keeps_auto_corrections() {
        let new = || {
            let mut s = rejecting_session("auto_rules = [\"因該→應該\"]");
            let r = type_keys(&mut s, "up e9 x ");
            assert_eq!(r.engine.preedit, "應該ㄌ");
            assert_eq!(r.dead_code, Some((2, 1)));
            assert_eq!(r.auto, [auto(0, 1, "因")]);
            s
        };
        let mut s = new();
        assert!(!s.handle_key(Key::Tab, NONE).engine.consumed);
        let r = s.handle_key(Key::Backspace, NONE);
        assert_eq!((r.engine.preedit.as_str(), r.dead_code), ("應該", None));
        assert_eq!(r.auto, [auto(0, 1, "因")]);
        assert_eq!(s.handle_key(Key::Esc, NONE).engine.preedit, "因該");

        let r = new().handle_key(Key::Esc, NONE);
        assert_eq!((r.engine.preedit.as_str(), r.dead_code), ("", None));
        assert!(r.auto.is_empty());
    }

    /// 有關聯字詞時打出查不到的音節：句子沒變，清單留著；Option+1 送出句子和選的詞，丟掉紅字。
    #[test]
    fn rejected_syllable_keeps_the_list_and_is_dropped_by_option_number() {
        let new = |config: &str| {
            let config = Config::parse(config).unwrap();
            let mut s = Session::new(bopomofo(), "bopomofo", config, None);
            s.set_assoc(assoc(&[("你好", -4.0), ("你好嗎", -4.5)]));
            let r = type_keys(&mut s, "su3cl3xk4");
            assert_eq!(r.engine.preedit, "你好ㄌㄜˋ");
            assert_eq!(r.dead_code, Some((2, 3)));
            assert_eq!(r.suggestions, [local_item("你好", "嗎")]);
            s
        };
        let mut s = new("");
        let r = s.handle_key(Key::Char('1'), OPT);
        assert!(r.engine.consumed);
        assert_eq!(r.engine.commit, "你好嗎");
        assert_eq!((r.engine.preedit.as_str(), r.dead_code), ("", None));

        let r = new("").handle_key(Key::Backspace, NONE);
        assert_eq!((r.engine.preedit.as_str(), r.dead_code), ("你好ㄌㄜ", None));
        assert_eq!(r.suggestions, [local_item("你好", "嗎")]);
        // 設定 Backspace 後不列時照樣收起。
        let mut s = new("[display]\nsuggest_after_backspace = false\n");
        assert!(s.handle_key(Key::Backspace, NONE).suggestions.is_empty());

        let r = new("").handle_key(Key::Tab, NONE);
        assert!(!r.engine.consumed && r.engine.commit.is_empty());
        let r = new("").handle_key(Key::Esc, NONE);
        assert_eq!((r.engine.preedit.as_str(), r.dead_code), ("", None));
        assert!(r.suggestions.is_empty());
    }

    /// 補救模式：玩具字根表的 ac 查不到字，差一步的有木、日（分數較高）與果、東。
    const RESCUED: [&str; 4] = ["木", "日", "果", "東"];

    /// 有錯字標示時進補救模式：標示留著，Tab、Esc、Backspace 先交給引擎，碼清掉之後才又能選修正。
    #[test]
    fn rescue_keeps_marks_until_code_is_gone() {
        for key in [Key::Esc, Key::Backspace] {
            let mut s = fixing_session("");
            let r = type_keys(&mut s, "a c ac ");
            assert_eq!(r.engine.candidates, RESCUED);
            assert_eq!(r.engine.preedit, "日木甲丙");
            assert_eq!((r.dead_code, r.select_keys.as_str()), (None, "123456789"));
            assert_eq!(r.marks, [mark(1, 1, "火")]);
            let r = s.handle_key(Key::Tab, NONE);
            assert!(!r.engine.consumed);
            assert_eq!(
                (r.fix_selected, r.select_keys.as_str()),
                (None, "123456789")
            );
            let r = s.handle_key(key, NONE);
            assert!(r.engine.consumed && r.engine.candidates.is_empty());
            assert_eq!(r.engine.preedit, "日木甲丙");
            assert_eq!((r.dead_code, r.select_keys.as_str()), (Some((2, 2)), "123"));
            assert_eq!(r.marks, [mark(1, 1, "火")]);
            // 紅字還在時 Tab 也不選修正。
            assert!(!s.handle_key(Key::Tab, NONE).engine.consumed);
            let r = s.handle_key(Key::Esc, NONE);
            assert_eq!((r.engine.preedit.as_str(), r.dead_code), ("日木", None));
            assert_eq!(r.marks, [mark(1, 1, "火")]);
            assert_eq!(s.handle_key(Key::Tab, NONE).fix_selected, Some(0));
        }
    }

    /// 自動改過字之後進補救模式：Esc 依序關清單、清碼，第三次才把自動改的字改回來。
    #[test]
    fn rescue_keeps_auto_corrections() {
        let mut s = fixing_session("auto_rules = [\"日木→日火\"]");
        let r = type_keys(&mut s, "a c ac ");
        assert_eq!(r.engine.preedit, "日火甲丙");
        assert_eq!(r.engine.candidates, RESCUED);
        assert_eq!(r.auto, [auto(1, 1, "木")]);
        assert!(!s.handle_key(Key::Tab, NONE).engine.consumed);
        let r = s.handle_key(Key::Esc, NONE);
        assert_eq!(r.engine.preedit, "日火甲丙");
        assert_eq!(r.dead_code, Some((2, 2)));
        assert_eq!(r.auto, [auto(1, 1, "木")]);
        assert_eq!(s.handle_key(Key::Esc, NONE).engine.preedit, "日火");
        assert_eq!(s.handle_key(Key::Esc, NONE).engine.preedit, "日木");
    }

    /// 有關聯字詞時進補救模式：句子沒變，清單留著；Option+1 送出句子和選的詞，丟掉錯碼。
    #[test]
    fn rescue_keeps_the_list_and_code_is_dropped_by_option_number() {
        let new = |config: &str| {
            let mut s = fixing_session(config);
            s.set_assoc(toy_assoc());
            let r = type_keys(&mut s, "a d ac ");
            assert_eq!(r.engine.preedit, "日火甲丙");
            assert_eq!(r.engine.candidates, RESCUED);
            assert_eq!(view(&s), ["木"]);
            s
        };
        let sent = |r: SessionResponse| {
            assert_eq!(r.engine.commit, "日火木");
            assert_eq!((r.engine.preedit.as_str(), r.dead_code), ("", None));
            assert!(r.engine.candidates.is_empty());
            assert_eq!(r.select_keys, "123");
        };
        sent(new("").handle_key(Key::Char('1'), OPT));
        for key in [Key::Esc, Key::Backspace] {
            let mut s = new("");
            let r = s.handle_key(key, NONE);
            assert_eq!(r.dead_code, Some((2, 2)));
            assert_eq!(view(&s), ["木"]);
            sent(s.handle_key(Key::Char('1'), OPT));
        }
        // 設定 Backspace 後不列時照樣收起。
        let mut s = new("[display]\nsuggest_after_backspace = false\n");
        let r = s.handle_key(Key::Backspace, NONE);
        assert_eq!(r.dead_code, Some((2, 2)));
        assert!(r.suggestions.is_empty());
        // 沒按 Option 的數字選候選字。
        let r = new("").handle_key(Key::Char('2'), NONE);
        assert_eq!(
            (r.engine.preedit.as_str(), r.engine.commit.as_str()),
            ("日火日", "")
        );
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
    fn fixes_are_learned_from_the_sent_sentence() {
        let phrases = |s: &Session| -> Vec<(String, String)> {
            let store = s.learn.lock().unwrap();
            let all = store.habits().all();
            all.iter().map(|h| (h.from.clone(), h.to.clone())).collect()
        };
        // 改選「果→菓」之後才打「日」：學到的詞組有後面的字。
        let mut s = fixing_session("");
        for _ in 0..2 {
            type_keys(&mut s, "ab ");
            s.handle_key(Key::Down, NONE);
            s.handle_key(Key::Select(1), NONE);
            type_keys(&mut s, "a ");
            assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "菓日");
        }
        assert_eq!(phrases(&s), [("果日".into(), "菓日".into())]);
        // 改了又改回來、或清掉沒送出：不學。
        let mut s = fixing_session("");
        for _ in 0..2 {
            type_keys(&mut s, "ab ");
            s.handle_key(Key::Down, NONE);
            s.handle_key(Key::Select(1), NONE);
            s.handle_key(Key::Down, NONE);
            s.handle_key(Key::Select(0), NONE);
            type_keys(&mut s, "a ");
            assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "果日");
            type_keys(&mut s, "ab ");
            s.handle_key(Key::Down, NONE);
            s.handle_key(Key::Select(1), NONE);
            s.reset();
        }
        assert!(phrases(&s).is_empty());
    }

    /// 只學、也只請 AI 斷真正送出的文字：修好後刪掉重打、換 App 都不算；失焦送出算；前面插字時跟著移動。
    #[tokio::test(start_paused = true)]
    async fn only_sent_fixes_are_learned() {
        let (mut s, _, _) = ai_fixing_session(vec![], "");
        let mock = MockProvider::new(100, &[]);
        let sent = mock.segmented.clone();
        let profile = s.config.profiles["p"].clone();
        s.ai = s.start_ai("p".into(), profile, Arc::new(mock));
        let fix = |s: &mut Session| {
            type_keys(s, "a ab ");
            s.handle_key(Key::Down, NONE);
            s.handle_key(Key::Select(1), NONE);
        };
        let wait = || tokio::time::sleep(Duration::from_millis(200));
        // 修好的字刪掉，再打別的才送出。
        fix(&mut s);
        s.handle_key(Key::Backspace, NONE);
        s.handle_key(Key::Backspace, NONE);
        type_keys(&mut s, "a a ");
        assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "日日");
        // 還沒送出就換 App。
        fix(&mut s);
        s.set_app("com.other", false);
        s.flush();
        wait().await;
        assert!(sent.lock().unwrap().is_empty());
        assert!(s.learn.lock().unwrap().habits().is_empty());
        // 失焦送出，同一句兩個修正只斷詞一次；修好後在最前面插字。
        let (mut s, _, _) = ai_fixing_session(vec![], "");
        let mock = MockProvider::new(100, &[]);
        let sent = mock.segmented.clone();
        let profile = s.config.profiles["p"].clone();
        s.ai = s.start_ai("p".into(), profile, Arc::new(mock));
        for _ in 0..2 {
            fix(&mut s);
            fix(&mut s);
            for _ in 0..4 {
                s.handle_key(Key::Left, NONE);
            }
            type_keys(&mut s, "a ");
            assert_eq!(s.flush(), "日日菓日菓");
            wait().await;
        }
        assert_eq!(*sent.lock().unwrap(), ["日日菓日菓", "日日菓日菓"]);
        assert!(habit(&s, "果", "菓"));
    }

    /// AI 斷詞決定詞組；結果不對時用詞庫斷詞；斷詞期間清除學習紀錄就不寫入。
    #[tokio::test(start_paused = true)]
    async fn ai_words_decide_the_learned_phrase() {
        let run = |segments: &'static str, clear: bool| async move {
            let (mut s, _, _) = ai_fixing_session(vec![], "");
            let mut mock = MockProvider::new(100, &[]);
            mock.segments = segments.into();
            let profile = s.config.profiles["p"].clone();
            s.ai = s.start_ai("p".into(), profile, Arc::new(mock));
            for _ in 0..2 {
                type_keys(&mut s, "a ab ");
                s.handle_key(Key::Down, NONE);
                s.handle_key(Key::Select(1), NONE);
                type_keys(&mut s, "a ");
                assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "日菓日");
                if clear {
                    s.learn.lock().unwrap().clear().unwrap();
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            let store = s.learn.lock().unwrap();
            let all = store.habits().all();
            all.iter().map(|h| h.to.clone()).collect::<Vec<_>>()
        };
        assert_eq!(run("日/菓日", false).await, ["菓日"]);
        assert_eq!(run("日/菓", false).await, ["日菓日"], "漏字：用詞庫");
        assert!(run("日/菓日", true).await.is_empty());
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
                .record_fix(&typo("日東", "菓東"), true, unix_now());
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
            s.handle_key(Key::Down, NONE);
            s.handle_key(Key::Select(1), NONE);
            type_keys(&mut s, "a ");
            assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "菓日");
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
                .record_fix(&typo("日東", "菓東"), true, unix_now());
        }
        assert!(
            type_keys(&mut s, "a abc ")
                .marks
                .iter()
                .all(|m| !m.habit && m.to != "菓")
        );
    }

    /// 「木」和「火」的碼只差一鍵，讀音無關。`words` 是單字以外的詞庫內容。
    fn near_code_session(words: &str) -> Session {
        let table = "%selkey 123\n%keyname begin\na 甲\ns 乙\nd 丙\n%keyname end\n\
            %chardef begin\na 日\nds 木\ndd 火\n%chardef end\n";
        let dict = crate::engine::bopomofo::Dictionary::parse(&format!(
            "ㄖˋ 日 -3.0\nㄇㄨˋ 木 -3.0\nㄏㄨㄛˇ 火 -4.0\n{words}"
        ));
        let engine = CinEngine::new(CinTable::parse(table).unwrap())
            .buffered(true)
            .homophones(Some(Arc::new(Homophones::from_dictionary(&dict))));
        let config = Config::parse("[correction]\nenabled = true").unwrap();
        let mut s = Session::new(Box::new(engine), "cin", config, None);
        s.set_phrases(Arc::new(PhraseSet::from_dictionary(&dict)));
        s
    }

    /// 詞庫沒有「日火」，只在學習紀錄裡：刪字重打學會後也要標，就算送出過錯的「日木」。
    #[test]
    fn near_code_habit_uses_learned_words() {
        for typo_sent in [false, true] {
            let mut s = near_code_session("");
            remember(&s, "今天天氣", "日火", Signal::Typed);
            if typo_sent {
                remember(&s, "今天天氣", "日木", Signal::Typed);
            }
            for _ in 0..2 {
                assert!(type_keys(&mut s, "a ds ").marks.is_empty(), "還沒學會");
                s.handle_key(Key::Backspace, NONE);
                type_keys(&mut s, "dd ");
                assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "日火");
            }
            let want = Mark {
                habit: true,
                ..mark(1, 1, "火")
            };
            let r = type_keys(&mut s, "a ds ");
            assert_eq!(r.marks, [want], "送出過錯字：{typo_sent}");
        }
    }

    /// 學習紀錄裡已有打錯的「日木」。
    #[test]
    fn near_code_typo_is_marked_fixed_and_then_corrected_automatically() {
        let mut s = near_code_session("ㄖˋ-ㄏㄨㄛˇ 日火 -2.5\n");
        remember(&s, "今天天氣", "日木", Signal::Typed);
        type_keys(&mut s, "a ds ");
        let r = s.handle_key(Key::Enter, NONE);
        assert_eq!(r.engine.commit, "日木", "沒選修正就照常送出");
        for n in 1..=3 {
            let r = type_keys(&mut s, "a ds ");
            let want = Mark {
                habit: n == 3,
                ..mark(1, 1, "火")
            };
            assert_eq!(r.marks, [want], "第 {n} 次");
            assert!(r.auto.is_empty());
            s.handle_key(Key::Tab, NONE);
            assert_eq!(s.handle_key(Key::Enter, NONE).engine.preedit, "日火");
            assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "日火");
        }
        let r = type_keys(&mut s, "a ds ");
        assert_eq!(r.engine.preedit, "日火", "第 4 次自動改");
        assert_eq!(r.auto, [auto(1, 1, "木")]);
        assert_eq!(s.handle_key(Key::Esc, NONE).engine.preedit, "日木");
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
                .record_fix(&typo(from, to), true, unix_now());
        }
        type_keys(&mut s, "a c ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let calls = calls.lock().unwrap().clone();
        // 「果→菓」和這句的位置無關，不附。
        let habits = &calls[0].habits;
        assert_eq!(habits.len(), 1);
        assert_eq!(habits[0].from, "日木");
        assert_eq!(habits[0].to, "日火");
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
                    .record_fix(&typo("日木", "日火"), true, unix_now());
            }
        };
        // 關閉：只標示。
        let mut s = fixing_session("auto_learned = false");
        learn(&s, 3);
        let r = type_keys(&mut s, "a c ");
        assert!(r.auto.is_empty() && r.marks.len() == 1);
        // 預設開啟，但只套用 2 次：只標示。
        let mut s = fixing_session("");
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

    // ---- 自動選字 ----

    fn buffered_toy() -> Session {
        let engine = CinEngine::new(CinTable::parse(TOY).unwrap()).buffered(true);
        Session::new(Box::new(engine), "cin", Config::default(), None)
    }

    #[test]
    fn frequent_pick_becomes_default() {
        let mut s = session();
        type_keys(&mut s, "ab2ab2");
        assert_eq!(type_keys(&mut s, "ab ").engine.commit, "果", "還不到 3 次");
        type_keys(&mut s, "ab2");
        let r = type_keys(&mut s, "ab");
        assert_eq!(r.engine.candidates, ["果", "菓"]);
        assert_eq!(r.default_candidate, 1);
        assert_eq!(s.handle_key(Key::Space, NONE).engine.commit, "菓");
        // 別張表不受影響。
        s.set_ime("cin:other");
        assert_eq!(type_keys(&mut s, "ab ").engine.commit, "果");
    }

    /// 送出、失焦收尾、帶入關聯詞都計次，Esc 清掉的不計；同一次組字中不換預設。
    #[test]
    fn picks_count_when_text_is_sent() {
        let ways: [fn(&mut Session); 3] = [
            |s| assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "菓"),
            |s| assert_eq!(s.flush(), "菓"),
            |s| {
                show(s, &["火"]);
                let r = s.handle_key(Key::Char('1'), OPT);
                assert_eq!(r.engine.commit, "菓火");
            },
        ];
        for send in ways {
            let mut s = buffered_toy();
            for _ in 0..3 {
                type_keys(&mut s, "ab2");
                s.handle_key(Key::Esc, NONE);
            }
            assert_eq!(type_keys(&mut s, "ab").default_candidate, 0, "Esc 不計");
            s.handle_key(Key::Esc, NONE);
            for _ in 0..3 {
                type_keys(&mut s, "ab2");
                send(&mut s);
            }
            assert_eq!(type_keys(&mut s, "ab").default_candidate, 1);
        }
        let mut s = buffered_toy();
        type_keys(&mut s, "ab2ab2ab2");
        assert_eq!(type_keys(&mut s, "ab").default_candidate, 0, "還沒送出");
    }

    /// 學習關閉、排除的 App、密碼欄位時不記錄也不套用；之後在一般欄位也不會補記。
    #[test]
    fn picks_are_not_learned_or_used_when_learning_off() {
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
            s.set_config(config);
            s.set_app(app, secure);
            type_keys(&mut s, "ab2ab2ab2");
            assert_eq!(type_keys(&mut s, "ab ").engine.commit, "果", "{app}");
            s.set_config(Config::default());
            s.set_app("ok", false);
            assert_eq!(type_keys(&mut s, "ab ").engine.commit, "果", "{app}");
            type_keys(&mut s, "ab2ab2ab2");
            assert_eq!(type_keys(&mut s, "ab").default_candidate, 1, "{app}");
            s.handle_key(Key::Esc, NONE);
            if secure {
                s.set_app(app, true);
                assert_eq!(type_keys(&mut s, "ab ").engine.commit, "果", "{app}");
            }
        }
    }

    /// 注音：選「她」3 次後直接組出「她」。改選過程學到的常錯字（他→她）和自動改字開著，也不會把它改回「他」。
    #[test]
    fn learned_bopomofo_default_survives_correction() {
        use crate::engine::bopomofo::{BopomofoEngine, Dictionary};
        let dict = Dictionary::parse("ㄊㄚ 他 -2.0\nㄊㄚ 她 -3.0\n");
        let phrases = PhraseSet::from_dictionary(&dict);
        let config = Config::parse("[correction]\nenabled = true\nauto_learned = true\n").unwrap();
        let engine = Box::new(BopomofoEngine::new(dict));
        let mut s = Session::new(engine, "bopomofo", config, None);
        s.set_phrases(Arc::new(phrases));
        for _ in 0..3 {
            type_keys(&mut s, "w8  2");
            assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "她");
        }
        let r = type_keys(&mut s, "w8 ");
        assert_eq!(r.engine.preedit, "她");
        assert!(r.auto.is_empty() && r.marks.is_empty());
        assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, "她");
    }

    /// 組字途中別的工作階段學會了新的預設：組字中的句子不變，下次組字才換。
    #[test]
    fn default_does_not_change_while_composing() {
        let new = || {
            use crate::engine::bopomofo::{BopomofoEngine, Dictionary};
            let dict = Dictionary::parse("ㄊㄚ 他 -2.0\nㄊㄚ 她 -3.0\n");
            let engine = Box::new(BopomofoEngine::new(dict));
            Session::new(engine, "bopomofo", Config::default(), None)
        };
        let (mut a, mut b) = (new(), new());
        b.set_learn_store(a.learn.clone());
        assert_eq!(type_keys(&mut a, "w8 ").engine.preedit, "他");
        for _ in 0..3 {
            type_keys(&mut b, "w8  2");
            b.handle_key(Key::Enter, NONE);
        }
        assert_eq!(type_keys(&mut a, "w8 ").engine.preedit, "他他");
        assert_eq!(a.handle_key(Key::Enter, NONE).engine.commit, "他他");
        assert_eq!(type_keys(&mut a, "w8 ").engine.preedit, "她");
    }

    /// 只當候選的「台泥」選 3 次後直接組出來；改選「尼」到不再比較少時換回「台尼」。
    #[test]
    fn candidate_word_becomes_default_and_changes_back() {
        use crate::engine::bopomofo::{BopomofoEngine, Dictionary};
        use crate::words::WordList;
        let mut dict = Dictionary::parse("ㄊㄞˊ 台 -3.0\nㄋㄧˊ 尼 -4.0\nㄋㄧˊ 泥 -4.5\n");
        dict.add_candidate_words(&WordList::parse("台泥\n", &WordFilter::default()));
        let engine = Box::new(BopomofoEngine::new(dict));
        let mut s = Session::new(engine, "bopomofo", Config::default(), None);
        // 候選是「台泥、尼、泥」；每次先看預設組出什麼，再選第 `n` 個送出。
        for (n, shown, sent) in [('1', "台尼", "台泥"), ('2', "台泥", "台尼")] {
            for _ in 0..3 {
                assert_eq!(type_keys(&mut s, "w96su6").engine.preedit, shown);
                s.handle_key(Key::Down, NONE);
                s.handle_key(Key::Char(n), NONE);
                assert_eq!(s.handle_key(Key::Enter, NONE).engine.commit, sent);
            }
        }
        assert_eq!(type_keys(&mut s, "w96su6").engine.preedit, "台尼");
    }
}
