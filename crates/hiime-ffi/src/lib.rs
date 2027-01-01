//! HiIme 給 macOS 外殼（Swift）使用的 FFI 層，以 UniFFI（proc-macro）產生綁定。
//!
//! - 外殼每個輸入模式建立一個 [`ImeSession`]，所有 IMK controller 共用（詞庫只載入一次），
//!   每個按鍵呼叫 [`ImeSession::handle_key`]。
//! - AI 結果（關聯字詞與錯字修正）在 tokio 工作執行緒產生：先存進 session 內各自的暫存格，再呼叫外殼的
//!   [`SuggestionListener::suggestions_ready`]。外殼轉回主執行緒後呼叫 [`ImeSession::on_suggestions`]
//!   取出結果（關聯字詞清單與修正標示）。工作執行緒不碰核心的 `Session`，也不需要把 AI 結果型別暴露給 Swift。
//! - 關聯字詞索引，與錯字修正用的詞語、同音字索引都取自注音詞庫，所有 session 共用一份
//!   （見 [`lexicon_for`]）。
//! - 詞語檔（內建詞語與使用者詞語檔）加進注音詞庫，所有 session 共用一份（見 [`shared_words`]）；設定視窗以 [`word_stats`]、[`import_words`] 管理。
//! - Apple 內建模型由外殼實作 [`HostLanguageModel`]，啟動時以 [`register_host_provider`] 註冊。
//! - 學習紀錄所有 session 共用一份（見 [`learn_store`]），外殼以 [`clear_learning`]、
//!   [`learning_stats`] 管理。
//! - 設定 App 是另一個行程，透過 `control` 模組的私有本機通道請輸入法套用設定、清除學習紀錄等。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use hiime_core::ai::scheduler::{AiResult, OnResult};
use hiime_core::ai::{AiError, CompletionRequest, build_provider, clean_candidates};
use hiime_core::assoc::AssocIndex;
use hiime_core::config::{
    AiProfile, CinTableEntry, Config, Correction, DEFAULT_CONTEXT_CHARS, Display, Privacy,
    ProviderKind,
};
use hiime_core::correct::PhraseSet;
use hiime_core::engine::bopomofo::{BopomofoEngine, Dictionary, Homophones, USER_WORD_SCORE};
use hiime_core::engine::cin::{CinEngine, CinTable};
use hiime_core::engine::{Engine, Fix, Key};
use hiime_core::learn::LearnStore;
use hiime_core::session::{Modifiers, Session, SessionResponse};
use hiime_core::words::{WordFilter, WordList, read_optional};
use tokio::runtime::Runtime;

mod control;

uniffi::setup_scaffolding!();

#[derive(Debug, uniffi::Error)]
#[uniffi(flat_error)]
pub enum HiImeError {
    /// 詞庫或字根表無法載入（或設定沒有指定字根表）。
    Load(String),
    /// 設定檔無法讀寫、格式錯誤，或要儲存的設定沒通過驗證。
    Settings(String),
}

impl std::fmt::Display for HiImeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HiImeError::Load(m) | HiImeError::Settings(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for HiImeError {}

/// 外殼送進來的按鍵，對應核心的 [`Key`]。
#[derive(Debug, Clone, uniffi::Enum)]
pub enum ImeKey {
    /// 可列印字元；只取第一個 Unicode 字元，空字串視為不處理。
    Char {
        text: String,
    },
    Space,
    Enter,
    Backspace,
    Esc,
    Tab,
    Left,
    Right,
    Up,
    Down,
    /// 依候選清單索引（從 0 起）選字；外殼翻頁時送 `page * 每頁數量 + i`。
    Select {
        index: u32,
    },
}

/// 一次按鍵（或 AI 結果）之後外殼要呈現的狀態。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ImeResponse {
    /// `false` 時外殼要把原按鍵交給 App。
    pub consumed: bool,
    /// 要送出（上屏）的文字，空字串表示沒有。
    pub commit: String,
    /// 組字中的文字，空字串表示沒在組字。
    pub preedit: String,
    /// preedit 中的游標位置，單位是 UTF-16 code unit（可直接給 NSRange）。
    pub cursor_utf16: u32,
    /// 候選清單；空表示隱藏候選窗。
    pub candidates: Vec<String>,
    /// 按 Space 會選的候選索引；大於 0 表示常選的字取代了第一個，外殼要標示出來。
    pub default_candidate: u32,
    /// 目前的關聯字詞（最多 7 個，外殼顯示成下拉清單，第 N 個用 Option+N 帶入）；空表示不顯示清單。
    pub suggestions: Vec<ImeSuggestion>,
    /// 組字區中要標示的錯字修正（外殼在 preedit 中加上不同的底線），依位置排序。
    pub marks: Vec<ImeMark>,
    /// 組字區中自動改過的字（外殼加虛底線，候選窗列「已改：原→新」，Esc 復原），依位置排序。
    pub auto: Vec<ImeAutoMark>,
    /// Tab 選到的修正：依序攤開 `marks` 的每個修正與它的另一個選擇（有的話）後的索引；-1 表示還沒選。
    pub fix_selected: i32,
    /// preedit 中要特別標示的字（UTF-16 範圍，長度 0 表示沒有）：正在改選的字。
    pub focus_start_utf16: u32,
    pub focus_len_utf16: u32,
    /// preedit 中查不到字的字根（打滿了，或沒打滿就按 Space）或注音音節，含聲調符號
    /// （UTF-16 範圍，長度 0 表示沒有）；外殼用紅色提示。
    pub dead_start_utf16: u32,
    pub dead_len_utf16: u32,
    /// 候選窗的選字鍵，依序對應候選清單開頭（字根表是 `%selkey`，列出差一個字根的字時與注音是 1–9）。
    pub select_keys: String,
    /// 目前的 App 在 `[display] inline_apps` 中：游標不在最後時，在組字文字的游標處放「|」。
    pub inline: bool,
}

/// 關聯字詞清單的一項，顯示成「已輸入的部分＋要補上的部分」（例如「會議」＋「室」）。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ImeSuggestion {
    /// 已輸入的部分，只供顯示；沒有適合的詞時是空字串。
    pub typed: String,
    /// 要補上的部分，帶入時送出。
    pub text: String,
    /// 來自本機（學習紀錄或詞庫）；`false` 是 AI 補充的。
    pub local: bool,
}

/// 一個自動改過的字：preedit 中的 UTF-16 範圍與原本的字。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ImeAutoMark {
    pub start_utf16: u32,
    pub len_utf16: u32,
    pub from: String,
}

/// 一個錯字修正標示：preedit 中的 UTF-16 範圍（可直接給 NSRange）與修正後的文字；
/// `alt_*` 是修同一個錯的另一種改法（`alt_to` 空字串表示沒有），可能在另一個位置。
/// `habit`／`alt_habit`：是使用者常修正的錯字（外殼在後面標「常錯」）。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ImeMark {
    pub start_utf16: u32,
    pub len_utf16: u32,
    pub to: String,
    pub habit: bool,
    pub alt_start_utf16: u32,
    pub alt_len_utf16: u32,
    pub alt_to: String,
    pub alt_habit: bool,
}

/// 外殼實作：有新的 AI 結果時被呼叫（在 tokio 工作執行緒上）。外殼要轉回主執行緒再呼叫
/// [`ImeSession::on_suggestions`]。
#[uniffi::export(with_foreign)]
pub trait SuggestionListener: Send + Sync {
    fn suggestions_ready(&self);
}

/// 外殼實作的模型（Apple 內建模型，macOS 26 以上）：給指示與使用者訊息，回傳模型輸出的原始文字；
/// prompt 組法與回應解析在 Rust。在 tokio 工作執行緒上等待結果；[`test_profile`] 會在外殼的背景執行緒
/// 阻塞等待，實作不可以要求主執行緒，否則會死鎖。
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait HostLanguageModel: Send + Sync {
    async fn respond(
        &self,
        instructions: String,
        prompt: String,
        temperature: f32,
        max_tokens: u32,
    ) -> Result<String, HostModelError>;
}

/// 外殼模型的錯誤；`message` 直接顯示給使用者。
#[derive(Debug, uniffi::Error)]
pub enum HostModelError {
    Failed { message: String },
}

impl std::fmt::Display for HostModelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HostModelError::Failed { message } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for HostModelError {}

impl From<uniffi::UnexpectedUniFFICallbackError> for HostModelError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        HostModelError::Failed { message: e.reason }
    }
}

/// 註冊外殼的模型；只有第一次有效。外殼要在建立任何 session 之前呼叫。
#[uniffi::export]
pub fn register_host_provider(model: Arc<dyn HostLanguageModel>) {
    hiime_core::ai::apple::register(Arc::new(HostAdapter(model)));
}

/// 把外殼的模型接到核心的 [`hiime_core::ai::apple::HostModel`]。
struct HostAdapter(Arc<dyn HostLanguageModel>);

impl hiime_core::ai::apple::HostModel for HostAdapter {
    fn respond(
        &self,
        instructions: String,
        prompt: String,
        temperature: f32,
        max_tokens: u32,
    ) -> hiime_core::ai::BoxFuture<Result<String, AiError>> {
        let model = self.0.clone();
        Box::pin(async move {
            model
                .respond(instructions, prompt, temperature, max_tokens)
                .await
                .map_err(|e| AiError::Api(e.to_string()))
        })
    }
}

/// 最新一次 AI 關聯字詞結果：`(generation, 結果)`。
type Latest = Arc<Mutex<Option<(u64, Result<Vec<String>, AiError>)>>>;
/// 最新一次 AI 錯字修正結果：`(generation, 結果)`。
type LatestFix = Arc<Mutex<Option<(u64, Result<Vec<Fix>, AiError>)>>>;

#[derive(uniffi::Object)]
pub struct ImeSession {
    /// 外殼只在主執行緒呼叫，Mutex 只是為了滿足 UniFFI 物件的 Send + Sync，實際上不會互相等待。
    session: Mutex<Session>,
    latest: Latest,
    latest_fix: LatestFix,
    /// 設定檔路徑；字根表的相對路徑由它推導（見 [`table_path`]）。
    config_path: String,
    /// 注音詞庫路徑，用來取關聯字詞、錯字修正的詞語與同音字（見 [`lexicon_for`]）；內建詞語在它旁邊的 `words/`。
    dict_path: String,
    /// 目前使用的詞語檔；[`ImeSession::reload_config`] 用來判斷詞語檔有沒有改變。
    words: Mutex<Arc<Words>>,
}

#[uniffi::export]
impl ImeSession {
    /// 注音輸入法：`dict_path` 是 McBopomofo 格式詞庫，`config_path` 是設定檔
    /// （不存在或格式錯誤時 AI 停用，打字照常）。
    #[uniffi::constructor]
    pub fn new_bopomofo(
        dict_path: String,
        config_path: String,
        listener: Arc<dyn SuggestionListener>,
    ) -> Result<Arc<Self>, HiImeError> {
        let mut dict = Dictionary::load(Path::new(&dict_path))
            .map_err(|e| HiImeError::Load(format!("無法載入詞庫 {dict_path}：{e}")))?;
        let config = load_config(&config_path);
        let words = shared_words(&config_path, &config, &dict_path);
        words.add_to(&mut dict);
        let lexicon = lexicon_for(&config, &dict_path, Some(&dict), &words);
        Ok(Self::new(
            Box::new(BopomofoEngine::new(dict)),
            "bopomofo",
            config,
            config_path,
            dict_path,
            lexicon.as_ref(),
            words,
            listener,
        ))
    }

    /// 字根表輸入法：載入設定檔 `cin_tables` 中 id 為 `table_id` 的表；沒給 id 或 id 不存在時用
    /// 第一張。一張表都沒有或無法載入時回傳錯誤，外殼此時讓該模式不處理按鍵。
    /// `dict_path` 是注音詞庫（和注音 session 相同），用來取關聯字詞與錯字修正的詞語；讀不到時不用詞庫的
    /// 詞語，打字照常。
    #[uniffi::constructor]
    pub fn new_cin(
        config_path: String,
        dict_path: String,
        table_id: Option<String>,
        listener: Arc<dyn SuggestionListener>,
    ) -> Result<Arc<Self>, HiImeError> {
        let config = load_config(&config_path);
        let (id, table, buffered) = load_cin_table(&config_path, &config, table_id.as_deref())?;
        let words = shared_words(&config_path, &config, &dict_path);
        let lexicon = lexicon_for(&config, &dict_path, None, &words);
        Ok(Self::new(
            cin_engine(table, buffered, lexicon.as_ref()),
            &format!("cin:{id}"),
            config,
            config_path,
            dict_path,
            lexicon.as_ref(),
            words,
            listener,
        ))
    }

    /// 換到設定中 id 為 `id` 的字根表，AI 改用 `cin:<id>` 的綁定。找不到或無法載入時回傳錯誤，
    /// 維持原本的表；注音 session 呼叫也回傳錯誤。
    pub fn switch_cin_table(&self, id: String) -> Result<(), HiImeError> {
        let mut session = self.lock();
        if self.active_table(&session).is_none() {
            return Err(HiImeError::Load("不是字根表輸入法".into()));
        }
        let entry = session
            .config()
            .cin_tables
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| HiImeError::Load(format!("找不到字根表「{id}」")))?;
        let table = read_cin_table(&table_path(&self.config_path, &entry.file))?;
        let buffered = entry.buffered;
        let words = self.words.lock().unwrap().clone();
        let lexicon = lexicon_for(session.config(), &self.dict_path, None, &words);
        if let Some(lexicon) = &lexicon {
            lexicon.apply_to(&mut session);
        }
        session.set_engine(cin_engine(table, buffered, lexicon.as_ref()));
        session.set_ime(&format!("cin:{id}"));
        Ok(())
    }

    /// 目前使用的字根表 id；注音 session 回傳 `None`。
    pub fn active_cin_table(&self) -> Option<String> {
        self.active_table(&self.lock()).map(str::to_string)
    }

    pub fn handle_key(&self, key: ImeKey, shift: bool, option: bool) -> ImeResponse {
        let key = match key {
            ImeKey::Char { text } => match text.chars().next() {
                Some(c) => Key::Char(c),
                None => return ImeResponse::from(SessionResponse::default()),
            },
            ImeKey::Space => Key::Space,
            ImeKey::Enter => Key::Enter,
            ImeKey::Backspace => Key::Backspace,
            ImeKey::Esc => Key::Esc,
            ImeKey::Tab => Key::Tab,
            ImeKey::Left => Key::Left,
            ImeKey::Right => Key::Right,
            ImeKey::Up => Key::Up,
            ImeKey::Down => Key::Down,
            ImeKey::Select { index } => Key::Select(index as usize),
        };
        let r = self.lock().handle_key(key, Modifiers { shift, option });
        r.into()
    }

    /// 組字區是空的時候，外殼讀到的 App 中游標前的文字（最多約 300 個 UTF-16 單位）；讀不到、空字串
    /// 或安全輸入時傳 `None`，改用上下文快取。切換 App 或 [`ImeSession::reset`] 時清掉。
    pub fn set_text_before(&self, text: Option<String>) {
        self.lock().set_text_before(text);
    }

    /// 切換目前的 App（bundle id）與是否為安全輸入。
    pub fn set_app(&self, app: String, secure: bool) {
        self.lock().set_app(&app, secure);
    }

    /// 暫停或恢復 AI。
    pub fn set_ai_paused(&self, paused: bool) {
        self.lock().set_ai_paused(paused);
    }

    /// 清除上下文快取並收起清單。
    pub fn clear_context(&self) {
        self.lock().clear_context();
    }

    /// 學習紀錄清除後呼叫：丟掉進行中的學習回合並收起清單，上下文快取不動。
    pub fn discard_learning(&self) {
        self.lock().discard_learning();
    }

    /// 一行 AI 狀態給選單顯示：使用中的 profile 與最近一次結果，或沒有使用 AI 的原因。
    pub fn ai_status(&self) -> String {
        self.lock().ai_status()
    }

    /// 清除組字狀態與清單，不送出文字。
    pub fn reset(&self) {
        self.lock().reset();
    }

    /// 焦點離開時收尾：回傳要送進 App 的組好句子（不含未完成的符號或字根，可能是空字串），
    /// 並清除組字狀態；送出的文字記入上下文快取。外殼之後照常呼叫 [`ImeSession::reset`]。
    pub fn flush_composition(&self) -> String {
        self.lock().flush()
    }

    /// 設定視窗存檔後呼叫：重新讀設定檔並立即套用（AI profile、隱私規則、學習紀錄上限），同時清掉
    /// Keychain key 快取，讓新的 API key 生效，並立即儲存學習紀錄。設定檔不存在時視同預設（AI 停用）。
    ///
    /// - 注音：只換設定，不重載詞庫；詞語檔（含 `[words]` 設定）改變時才重載詞庫並加入新的詞語，
    ///   組字中的內容會清掉。
    /// - 關聯字詞與錯字修正的詞語還沒建立（之前讀不到、或剛開啟錯字修正），或詞語檔改變時，從注音詞庫建立。
    /// - 字根表：重新載入目前使用的表（檔案可能換了）；那張表已從設定移除時改用第一張。
    ///
    /// 錯誤處理：
    /// - 設定檔格式錯誤：回傳錯誤，什麼都不套用。
    /// - 一張表都沒有或載入失敗：新設定（隱私規則、AI profile）照樣套用，避免黑名單等隱私設定
    ///   因表的問題而沒生效；字根表維持舊表並回傳錯誤。外殼收到錯誤時應丟掉這個字根表 session，
    ///   改為顯示缺表提示。
    pub fn reload_config(&self, config_path: String) -> Result<(), HiImeError> {
        let config = read_config(Path::new(&config_path))?;
        let mut session = self.lock();
        let table = self
            .active_table(&session)
            .map(|id| load_cin_table(&config_path, &config, Some(id)));
        hiime_core::ai::claude::clear_keychain_cache();
        let mut words = shared_words(&config_path, &config, &self.dict_path);
        let mut words_changed = !Arc::ptr_eq(&self.words.lock().unwrap(), &words);
        // 注音的詞語要加進詞庫才打得出來：詞語檔改了就重載詞庫。重載失敗時維持舊的詞語，下次重新載入再試。
        let bopomofo_dict = if words_changed && table.is_none() {
            match Dictionary::load(Path::new(&self.dict_path)) {
                Ok(mut dict) => {
                    words.add_to(&mut dict);
                    Some(dict)
                }
                Err(e) => {
                    eprintln!(
                        "HiIme：無法重載詞庫 {}，新的詞語檔不生效：{e}",
                        self.dict_path
                    );
                    words = self.words.lock().unwrap().clone();
                    words_changed = false;
                    None
                }
            }
        } else {
            None
        };
        let lexicon = lexicon_for(&config, &self.dict_path, bopomofo_dict.as_ref(), &words);
        if let Some(lexicon) = &lexicon {
            lexicon.apply_to(&mut session);
        }
        if words_changed {
            session.set_word_filter(words.filter.clone());
            *self.words.lock().unwrap() = words;
        }
        if let Some(dict) = bopomofo_dict {
            session.set_engine(Box::new(BopomofoEngine::new(dict)));
        }
        session.set_config(config);
        // 新的上限可能淘汰了紀錄：立即存檔，不等延遲存檔。
        if let Err(e) = learn_store(&self.config_path).lock().unwrap().save() {
            eprintln!("HiIme：無法儲存學習紀錄：{e}");
        }
        if let Some(table) = table {
            let (id, table, buffered) = table?;
            session.set_engine(cin_engine(table, buffered, lexicon.as_ref()));
            session.set_ime(&format!("cin:{id}"));
        }
        Ok(())
    }

    /// 取出最新的 AI 結果（關聯字詞與錯字修正）交給核心。都過期或沒有可顯示的內容時回傳 `None`；
    /// 否則回傳新狀態，外殼更新關聯字詞清單與 preedit 的修正標示（`consumed` 為 `false`，不要拿來處理按鍵）。
    pub fn on_suggestions(&self) -> Option<ImeResponse> {
        let completion = self.latest.lock().unwrap().take();
        let correction = self.latest_fix.lock().unwrap().take();
        let mut session = self.lock();
        let mut out = None;
        if let Some((generation, result)) = correction {
            out = session.on_corrections(generation, result).or(out);
        }
        if let Some((generation, result)) = completion {
            out = session.on_suggestions(generation, result).or(out);
        }
        out.map(Into::into)
    }
}

impl ImeSession {
    #[allow(clippy::too_many_arguments, reason = "私有建構函式，兩種輸入法共用")]
    fn new(
        engine: Box<dyn Engine>,
        ime: &str,
        config: Config,
        config_path: String,
        dict_path: String,
        lexicon: Option<&Lexicon>,
        words: Arc<Words>,
        listener: Arc<dyn SuggestionListener>,
    ) -> Arc<Self> {
        let latest: Latest = Arc::default();
        let latest_fix: LatestFix = Arc::default();
        let (slot, fix_slot) = (latest.clone(), latest_fix.clone());
        let on_result: OnResult = Arc::new(move |generation, result| {
            match result {
                AiResult::Completion(r) => *slot.lock().unwrap() = Some((generation, r)),
                AiResult::Correction(r) => *fix_slot.lock().unwrap() = Some((generation, r)),
            }
            listener.suggestions_ready();
        });
        let handle = runtime().handle().clone();
        let mut session = Session::new(engine, ime, config, Some((handle, on_result)));
        session.set_learn_store(learn_store(&config_path));
        session.set_word_filter(words.filter.clone());
        if let Some(lexicon) = lexicon {
            lexicon.apply_to(&mut session);
        }
        Arc::new(Self {
            session: Mutex::new(session),
            latest,
            latest_fix,
            config_path,
            dict_path,
            words: Mutex::new(words),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Session> {
        self.session.lock().unwrap()
    }

    /// 字根表 session 的輸入法 id 是 `cin:<字根表 id>`；注音回傳 `None`。
    fn active_table<'a>(&self, session: &'a Session) -> Option<&'a str> {
        session.ime().strip_prefix("cin:")
    }
}

/// 所有 session 共用的 AI runtime。用多執行緒 runtime（1 個工作執行緒）讓它自己在背景執行，
/// 不必另開執行緒跑 `block_on`；AI 請求都是等網路，1 個執行緒就夠。
fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("hiime-ai")
            .enable_all()
            .build()
            .expect("無法建立 tokio runtime")
    })
}

/// 所有 session 共用的學習紀錄，存在設定檔旁的 `learning.bin`。第一次取用時讀檔並向 Keychain
/// 取金鑰（拿不到就只放記憶體，見 [`LearnStore::open`]）；外殼只用一個設定檔，之後的路徑不再理會。
fn learn_store(config_path: &str) -> Arc<Mutex<LearnStore>> {
    static STORE: OnceLock<Arc<Mutex<LearnStore>>> = OnceLock::new();
    STORE
        .get_or_init(|| {
            let path = Path::new(config_path)
                .parent()
                .unwrap_or(Path::new(""))
                .join("learning.bin");
            // 測試不碰真的 Keychain 與檔案，只放記憶體。
            let store = if cfg!(test) {
                LearnStore::in_memory()
            } else {
                LearnStore::open(path)
            };
            Arc::new(Mutex::new(store))
        })
        .clone()
}

/// 取自注音詞庫的索引。
#[derive(Clone)]
struct Lexicon {
    /// 關聯字詞。
    assoc: Arc<AssocIndex>,
    /// 錯字修正用的資料；沒開錯字修正時是 `None`。
    correction: Option<CorrectionData>,
}

/// 錯字修正用的已知詞語（本機規則）與同音、近音字索引（字根表的修正候選）。
#[derive(Clone)]
struct CorrectionData {
    phrases: Arc<PhraseSet>,
    homophones: Arc<Homophones>,
}

impl Lexicon {
    fn apply_to(&self, session: &mut Session) {
        session.set_assoc(self.assoc.clone());
        if let Some(c) = &self.correction {
            session.set_phrases(c.phrases.clone());
        }
    }
}

/// 取自注音詞庫的索引，所有 session 共用：第一次需要時才從注音詞庫建立（有已載入的詞庫就用它，否則讀
/// `dict_path`），詞庫都加上 `words` 的詞；外殼只用一個詞庫，建好後只在 `words` 換了（詞語檔改變）時重建。
/// `loaded` 必須已經加過 `words` 的詞。關聯字詞一律建立；錯字修正的資料在開啟後第一次需要時才建立。
/// 讀不到詞庫時回傳 `None` 且不記住，下次需要時再試（原因印到 stderr）。
fn lexicon_for(
    config: &Config,
    dict_path: &str,
    loaded: Option<&Dictionary>,
    words: &Arc<Words>,
) -> Option<Lexicon> {
    static LEXICON: Mutex<Option<(Arc<Words>, Lexicon)>> = Mutex::new(None);
    lexicon_cached(&LEXICON, config, dict_path, loaded, words)
}

fn lexicon_cached(
    cache: &Mutex<Option<(Arc<Words>, Lexicon)>>,
    config: &Config,
    dict_path: &str,
    loaded: Option<&Dictionary>,
    words: &Arc<Words>,
) -> Option<Lexicon> {
    let correcting = config.correction.enabled;
    let mut cached = cache.lock().unwrap();
    let built = cached
        .as_ref()
        .filter(|(built_with, _)| Arc::ptr_eq(built_with, words))
        .map(|(_, lexicon)| lexicon.clone());
    let lexicon = match built {
        Some(l) if l.correction.is_some() || !correcting => l,
        built => {
            let read;
            let dict = match loaded {
                Some(dict) => dict,
                None => {
                    let mut dict = Dictionary::load(Path::new(dict_path))
                        .inspect_err(|e| {
                            eprintln!(
                                "HiIme：無法載入詞庫 {dict_path}，關聯字詞與錯字修正不使用詞庫：{e}"
                            );
                        })
                        .ok()?;
                    words.add_to(&mut dict);
                    read = dict;
                    &read
                }
            };
            let lexicon = Lexicon {
                assoc: built
                    .map_or_else(|| Arc::new(AssocIndex::from_dictionary(dict)), |l| l.assoc),
                correction: correcting.then(|| CorrectionData {
                    phrases: Arc::new(PhraseSet::from_dictionary(dict)),
                    homophones: Arc::new(Homophones::from_dictionary(dict)),
                }),
            };
            *cached = Some((words.clone(), lexicon.clone()));
            lexicon
        }
    };
    Some(Lexicon {
        correction: lexicon.correction.filter(|_| correcting),
        ..lexicon
    })
}

/// 讀好的詞語檔：內建詞語（設定關閉時是空的）、使用者詞語檔，與過濾它們的拒收清單（AI 補充詞也用）。
#[derive(Debug, Default, PartialEq)]
struct Words {
    builtin: WordList,
    user: WordList,
    filter: Arc<WordFilter>,
}

impl Words {
    /// 讀詞語檔；讀不到的檔案印到 stderr，當空的。
    fn read(config_path: &str, config: &Config, dict_path: &str) -> Self {
        let report = |what: &str, e: std::io::Error| {
            eprintln!("HiIme：無法讀取{what}，不使用：{e}");
        };
        let dir = words_dir(dict_path);
        let filter = WordFilter::load(&dir).unwrap_or_else(|e| {
            report("拒收清單", e);
            WordFilter::default()
        });
        let builtin = if config.words.include_builtin {
            WordList::load_builtin(&dir, &filter).unwrap_or_else(|e| {
                report("內建詞語", e);
                WordList::default()
            })
        } else {
            WordList::default()
        };
        let user =
            WordList::load(&user_words_path(config_path, config), &filter).unwrap_or_else(|e| {
                report("使用者詞語檔", e);
                WordList::default()
            });
        Self {
            builtin,
            user,
            filter: Arc::new(filter),
        }
    }

    /// 加進注音詞庫：使用者詞參與組句，內建詞只當候選。先加使用者詞：同一個詞內建也有時以使用者詞為準。
    fn add_to(&self, dict: &mut Dictionary) {
        dict.add_words(&self.user, USER_WORD_SCORE);
        dict.add_candidate_words(&self.builtin);
    }
}

/// 所有 session 共用的詞語檔：每次都重讀檔案，內容和上次相同就沿用同一份（呼叫端用指標判斷有沒有改變）。
fn shared_words(config_path: &str, config: &Config, dict_path: &str) -> Arc<Words> {
    static WORDS: Mutex<Option<Arc<Words>>> = Mutex::new(None);
    let words = Words::read(config_path, config, dict_path);
    let mut cached = WORDS.lock().unwrap();
    match &*cached {
        Some(same) if **same == words => same.clone(),
        _ => {
            let words = Arc::new(words);
            *cached = Some(words.clone());
            words
        }
    }
}

/// 內建詞語、拒收清單與簡體字所在的目錄：注音詞庫旁的 `words/`。
fn words_dir(dict_path: &str) -> PathBuf {
    Path::new(dict_path)
        .parent()
        .unwrap_or(Path::new(""))
        .join("words")
}

/// 使用者詞語檔的實際路徑：`~/` 開頭展開家目錄，絕對路徑照用，其餘相對於設定檔所在目錄。
fn user_words_path(config_path: &str, config: &Config) -> PathBuf {
    resolve_path(config_dir(config_path), &config.words.file)
}

/// 設定視窗最多顯示幾個略過的詞。
const SKIPPED_EXAMPLES: usize = 5;

/// 略過的詞與原因（例如「大陸用語」）。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct SkippedWord {
    pub word: String,
    pub reason: String,
}

fn skipped_examples(list: &WordList) -> Vec<SkippedWord> {
    list.skipped
        .iter()
        .take(SKIPPED_EXAMPLES)
        .map(|(word, skip)| SkippedWord {
            word: word.clone(),
            reason: skip.to_string(),
        })
        .collect()
}

/// 詞語檔統計，給設定視窗顯示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct WordStats {
    /// 內建詞語數（不論設定有沒有開啟）。
    pub builtin: u64,
    /// 使用者詞語檔收下的詞數。
    pub user: u64,
    /// 使用者詞語檔略過的詞數與前幾個例子。
    pub skipped: u64,
    pub skipped_examples: Vec<SkippedWord>,
    /// 使用者詞語檔的完整路徑（設定視窗「在 Finder 顯示」用），檔案不一定存在。
    pub path: String,
}

/// 詞語檔統計。`dict_path` 是注音詞庫（內建詞語在它旁邊的 `words/`）。檔案不存在時算 0；
/// 設定檔格式錯誤或詞語檔無法讀取時回傳錯誤。
#[uniffi::export]
pub fn word_stats(config_path: String, dict_path: String) -> Result<WordStats, HiImeError> {
    let config = read_config(Path::new(&config_path))?;
    let dir = words_dir(&dict_path);
    let filter = WordFilter::load(&dir).map_err(|e| read_error("拒收清單", e))?;
    let builtin = WordList::load_builtin(&dir, &filter).map_err(|e| read_error("內建詞語", e))?;
    let path = user_words_path(&config_path, &config);
    let user = WordList::load(&path, &filter).map_err(|e| read_error("使用者詞語檔", e))?;
    Ok(WordStats {
        builtin: builtin.words.len() as u64,
        user: user.words.len() as u64,
        skipped: user.skipped.len() as u64,
        skipped_examples: skipped_examples(&user),
        path: path.display().to_string(),
    })
}

/// 匯入詞語的結果。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct WordImport {
    /// 新加進使用者詞語檔的詞數。
    pub added: u64,
    /// 使用者詞語檔已經有的詞數（沒有重複加入）。
    pub existing: u64,
    /// 略過的詞數（大陸用語、簡體字、讀音不符）與前幾個例子。
    pub skipped: u64,
    pub skipped_examples: Vec<SkippedWord>,
}

/// 匯入詞語：讀 `src_path`（格式同使用者詞語檔），過濾後把使用者詞語檔還沒有的詞（連同讀音覆蓋）附加到檔尾；
/// 使用者詞語檔不存在時建立。`dict_path` 是注音詞庫（拒收清單在它旁邊的 `words/`）。
/// 輸入法在設定變更通知（[`ImeSession::reload_config`]）後生效。
#[uniffi::export]
pub fn import_words(
    config_path: String,
    dict_path: String,
    src_path: String,
) -> Result<WordImport, HiImeError> {
    let config = read_config(Path::new(&config_path))?;
    let filter = WordFilter::load(&words_dir(&dict_path)).map_err(|e| read_error("拒收清單", e))?;
    let src = std::fs::read_to_string(expand_home(&src_path))
        .map_err(|e| read_error(&format!("詞語檔 {src_path}"), e))?;
    let list = WordList::parse(&src, &filter);
    let path = user_words_path(&config_path, &config);
    let mut text = read_optional(&path).map_err(|e| read_error("使用者詞語檔", e))?;
    let have: std::collections::HashSet<String> = WordList::parse(&text, &WordFilter::default())
        .words
        .into_iter()
        .map(|w| w.text)
        .collect();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let mut added = 0;
    for word in list.words.iter().filter(|w| !have.contains(&w.text)) {
        added += 1;
        text.push_str(&word.text);
        if let Some(reading) = &word.reading {
            text.push(' ');
            text.push_str(reading);
        }
        text.push('\n');
    }
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, text))
        .map_err(|e| HiImeError::Settings(format!("無法寫入詞語檔 {}：{e}", path.display())))?;
    Ok(WordImport {
        added,
        existing: list.words.len() as u64 - added,
        skipped: list.skipped.len() as u64,
        skipped_examples: skipped_examples(&list),
    })
}

fn read_error(what: &str, e: std::io::Error) -> HiImeError {
    HiImeError::Load(format!("無法讀取{what}：{e}"))
}

/// 清除所有學習紀錄（所有輸入模式共用）並立即存檔。
#[uniffi::export]
pub fn clear_learning(config_path: String) -> Result<(), HiImeError> {
    learn_store(&config_path)
        .lock()
        .unwrap()
        .clear()
        .map_err(|e| HiImeError::Settings(format!("無法清除學習紀錄：{e}")))
}

/// 學習紀錄筆數與統計（從上次清除起累計），給設定視窗顯示。欄位意義見 [`hiime_core::learn::LearnStats`]。
#[derive(Debug, Clone, PartialEq, uniffi::Record, serde::Serialize, serde::Deserialize)]
pub struct LearningStats {
    pub entries: u64,
    pub recorded_accepted: u64,
    pub recorded_typed: u64,
    pub local_shown: u64,
    pub local_adopted: u64,
    pub ai_shown: u64,
    pub ai_adopted: u64,
}

#[uniffi::export]
pub fn learning_stats(config_path: String) -> LearningStats {
    let store = learn_store(&config_path);
    let store = store.lock().unwrap();
    let s = store.stats();
    LearningStats {
        entries: store.len() as u64,
        recorded_accepted: s.recorded_accepted,
        recorded_typed: s.recorded_typed,
        local_shown: s.local_shown,
        local_adopted: s.local_adopted,
        ai_shown: s.ai_shown,
        ai_adopted: s.ai_adopted,
    }
}

/// 一個學到的常修正錯字（已生效的），記成詞組（例如「再家」→「在家」），列在設定視窗的規則表。
#[derive(Debug, Clone, PartialEq, uniffi::Record, serde::Serialize, serde::Deserialize)]
pub struct LearnedFix {
    pub from: String,
    pub to: String,
    pub accepted: u32,
    pub rejected: u32,
    /// 夠可靠，可以直接改（還要開啟「學到的常錯字直接改」）。
    pub auto_ready: bool,
}

/// 已生效的常修正錯字，套用次數多的在前。
#[uniffi::export]
pub fn learned_fixes(config_path: String) -> Vec<LearnedFix> {
    let store = learn_store(&config_path);
    let store = store.lock().unwrap();
    let all = store.habits().all().into_iter();
    all.map(|h| LearnedFix {
        from: h.from.clone(),
        to: h.to.clone(),
        accepted: h.accepted,
        rejected: h.rejected,
        auto_ready: h.is_proven(),
    })
    .collect()
}

/// 改寫一個學到的詞組（前後的空白不算）並立即存檔，次數保留。
#[uniffi::export]
pub fn edit_learned_fix(
    config_path: String,
    from: String,
    to: String,
    new_from: String,
    new_to: String,
) -> Result<(), HiImeError> {
    learn_store(&config_path)
        .lock()
        .unwrap()
        .edit_fix((&from, &to), (new_from.trim(), new_to.trim()))
        .map_err(|e| HiImeError::Settings(format!("無法修改「{from}→{to}」：{e}")))
}

/// 改寫後的詞組不能用的原因；可以用時回傳 `None`。
#[uniffi::export]
pub fn check_learned_fix(from: String, to: String) -> Option<String> {
    hiime_core::learn::check_phrase(from.trim(), to.trim()).err()
}

/// 刪掉一個學到的常修正錯字並立即存檔。
#[uniffi::export]
pub fn remove_learned_fix(config_path: String, from: String, to: String) -> Result<(), HiImeError> {
    learn_store(&config_path)
        .lock()
        .unwrap()
        .remove_fix(&from, &to)
        .map_err(|e| HiImeError::Settings(format!("無法刪除學到的修正：{e}")))
}

/// 讀設定檔；不存在或格式錯誤時用預設值（不使用 AI），格式錯誤印到 stderr。
fn load_config(path: &str) -> Config {
    read_config(Path::new(path)).unwrap_or_else(|e| {
        eprintln!("HiIme：{e}，AI 停用");
        Config::default()
    })
}

/// 讀設定檔；不存在時回傳預設值，無法讀取或格式錯誤時回傳錯誤。
///
/// 舊格式只有 `cin_table` 時轉成一筆 `cin_tables`（檔案路徑照舊，不複製），只在記憶體裡轉，
/// 下次存檔才寫成新格式。名稱取該表的 `%cname`；表讀不到時用檔名，不讓設定讀取失敗。
fn read_config(path: &Path) -> Result<Config, HiImeError> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let mut config = Config::load(path)
        .map_err(|e| HiImeError::Settings(format!("設定檔 {} 有誤：{e}", path.display())))?;
    if let Some(file) = config.cin_table.take()
        && config.cin_tables.is_empty()
    {
        let stem = file_stem(Path::new(&file));
        let cname = read_cin_table(&table_path(&path.to_string_lossy(), &file))
            .map(|t| t.cname)
            .unwrap_or_default();
        config.cin_tables.push(CinTableEntry {
            id: ascii_id(&stem),
            name: name_or(cname, stem),
            file,
            buffered: false,
        });
    }
    Ok(config)
}

/// 設定檔所在目錄。
fn config_dir(config_path: &str) -> &Path {
    Path::new(config_path).parent().unwrap_or(Path::new(""))
}

/// 設定檔所在目錄下的 `tables/`：匯入的字根表複製到這裡。
fn tables_dir(config_path: &str) -> PathBuf {
    config_dir(config_path).join("tables")
}

/// 設定中字根表 `file` 的實際路徑：`~/` 開頭展開家目錄，絕對路徑照用，其餘相對於 [`tables_dir`]。
fn table_path(config_path: &str, file: &str) -> PathBuf {
    resolve_path(&tables_dir(config_path), file)
}

/// 設定中的檔案路徑：`~/` 開頭展開家目錄，絕對路徑照用，其餘相對於 `dir`。
fn resolve_path(dir: &Path, file: &str) -> PathBuf {
    let file = PathBuf::from(expand_home(file));
    if file.is_absolute() {
        file
    } else {
        dir.join(file)
    }
}

/// 載入設定中 id 為 `id` 的字根表；沒給 id 或 id 不存在時用第一張。回傳實際使用的 id、表與
/// 是否整段組字。
fn load_cin_table(
    config_path: &str,
    config: &Config,
    id: Option<&str>,
) -> Result<(String, CinTable, bool), HiImeError> {
    let entry = config
        .cin_tables
        .iter()
        .find(|t| Some(t.id.as_str()) == id)
        .or(config.cin_tables.first())
        .ok_or_else(|| HiImeError::Load("設定檔沒有任何字根表（cin_tables）".into()))?;
    let table = read_cin_table(&table_path(config_path, &entry.file))?;
    Ok((entry.id.clone(), table, entry.buffered))
}

fn cin_engine(table: CinTable, buffered: bool, lexicon: Option<&Lexicon>) -> Box<dyn Engine> {
    let homophones = lexicon
        .and_then(|l| l.correction.as_ref())
        .map(|c| c.homophones.clone());
    Box::new(
        CinEngine::new(table)
            .buffered(buffered)
            .homophones(homophones),
    )
}

fn read_cin_table(path: &Path) -> Result<CinTable, HiImeError> {
    CinTable::load(path)
        .map_err(|e| HiImeError::Load(format!("無法載入字根表 {}：{e}", path.display())))
}

/// 檢查字根表能否載入（支援 `~/` 開頭）；成功時回傳 `%chardef` 的條目數（同碼多字各算一筆）。
#[uniffi::export]
pub fn check_cin_table(path: String) -> Result<u64, HiImeError> {
    Ok(read_cin_table(Path::new(&expand_home(&path)))?.entry_count() as u64)
}

/// 一張字根表（選單、匯入結果與設定視窗共用），欄位對應設定檔的 `[[cin_tables]]`。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CinTableInfo {
    /// 穩定 id（ASCII），AI 綁定用輸入法 id `cin:<id>`。
    pub id: String,
    /// 顯示名稱。
    pub name: String,
    /// 相對路徑相對於設定檔旁的 `tables/`；也可以是絕對路徑或 `~/` 開頭。
    pub file: String,
    /// 整段組字：選好的字先留在組字區，按 Enter 才送出。
    pub buffered: bool,
}

impl From<CinTableEntry> for CinTableInfo {
    fn from(t: CinTableEntry) -> Self {
        Self {
            id: t.id,
            name: t.name,
            file: t.file,
            buffered: t.buffered,
        }
    }
}

/// 設定中的字根表，依設定檔的順序（給選單用）。設定檔不存在或有誤時回傳空清單。
#[uniffi::export]
pub fn list_cin_tables(config_path: String) -> Vec<CinTableInfo> {
    read_config(Path::new(&config_path))
        .map(|c| c.cin_tables.into_iter().map(Into::into).collect())
        .unwrap_or_default()
}

/// 匯入字根表：驗證後複製到設定檔旁的 `tables/<id>.cin`，回傳新的一筆。**不寫設定檔**，
/// 由呼叫端加進清單後存檔（設定視窗沒存就取消時，複本在下次存檔時清掉）。
///
/// - id 由檔名產生（ASCII 小寫），和設定中的 id 或 `tables/` 已有的檔案重複時加 `-2`、`-3`…。
/// - 名稱取 `%cname`，沒有就用檔名。
#[uniffi::export]
pub fn import_cin_table(config_path: String, src_path: String) -> Result<CinTableInfo, HiImeError> {
    let src = PathBuf::from(expand_home(&src_path));
    let table = read_cin_table(&src)?;
    let config = read_config(Path::new(&config_path))?;
    let ids: Vec<&str> = config.cin_tables.iter().map(|t| t.id.as_str()).collect();
    let dir = tables_dir(&config_path);
    let stem = file_stem(&src);
    let id = unique_table_id(&ascii_id(&stem), &ids, &dir);
    let file = format!("{id}.cin");
    std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::copy(&src, dir.join(&file)))
        .map_err(|e| HiImeError::Load(format!("無法複製字根表到 {}：{e}", dir.display())))?;
    Ok(CinTableInfo {
        id,
        name: name_or(table.cname, stem),
        file,
        buffered: false,
    })
}

/// 檔名去掉副檔名。
fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `name` 空白時改用 `fallback`。
fn name_or(name: String, fallback: String) -> String {
    let name = name.trim();
    if name.is_empty() {
        fallback
    } else {
        name.to_string()
    }
}

/// 把檔名轉成 ASCII id：英數字轉小寫（APFS 預設不分大小寫），其他字元換成 `-`，頭尾的 `-` 去掉；
/// 什麼都不剩時用 `table`。
fn ascii_id(stem: &str) -> String {
    let id: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let id = id.trim_matches('-');
    if id.is_empty() {
        "table".into()
    } else {
        id.to_string()
    }
}

/// `base` 與 `taken` 或 `dir/<id>.cin` 已有的檔案重複時，依序加 `-2`、`-3`…。
fn unique_table_id(base: &str, taken: &[&str], dir: &Path) -> String {
    let free = |id: &str| !taken.contains(&id) && !dir.join(format!("{id}.cin")).exists();
    if free(base) {
        return base.to_string();
    }
    (2..)
        .map(|n| format!("{base}-{n}"))
        .find(|id| free(id))
        .unwrap()
}

// ---- 設定視窗用的設定讀寫 ----

/// 整份設定，欄位對應核心的 [`Config`]。表格（profile、綁定）改成依名稱排序的清單。
/// 選填的文字欄位給空白字串視同未設定。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct Settings {
    /// 字根表清單，順序就是選單與循環切換的順序。
    pub cin_tables: Vec<CinTableInfo>,
    pub privacy: PrivacySettings,
    pub profiles: Vec<ProfileSettings>,
    /// 輸入法 id（`bopomofo`、`cin`、`cin:<字根表 id>`）→ profile 名稱。
    pub ime: Vec<AppBinding>,
    /// App bundle id → profile 名稱，優先於輸入法綁定。
    pub apps: Vec<AppBinding>,
    pub correction: CorrectionSettings,
    /// 這些 App（bundle id）在組字文字的游標處放「|」（終端機不畫組字中的游標）。
    pub inline_apps: Vec<String>,
    /// 組字中按 Backspace、組字區還有內容時照常列出關聯字詞。
    pub suggest_after_backspace: bool,
    pub words: WordSettings,
}

/// 詞語檔，對應核心的 [`hiime_core::config::Words`]。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct WordSettings {
    /// 使用隨 app 附的內建詞語（公司簡稱、台灣用語）。
    pub include_builtin: bool,
    /// 使用者詞語檔。設定 App 沒有這個欄位的 UI，存檔時照原值帶回。
    pub file: String,
}

/// 組字區錯字修正，對應核心的 [`Correction`]。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CorrectionSettings {
    pub enabled: bool,
    /// 也用 AI 判斷（需要輸入法有綁定 AI profile）。
    pub use_ai: bool,
    /// 學到的常修正詞組套用夠多次又沒被拒絕過時直接改。
    pub auto_learned: bool,
    /// 自己定義的自動改字，一行一組「錯的→對的」。
    pub auto_rules: Vec<String>,
}

/// 檢查自動改字規則，回傳每條格式不對的規則的錯誤訊息（空行略過）；設定視窗顯示用。
#[uniffi::export]
pub fn check_auto_rules(lines: Vec<String>) -> Vec<String> {
    lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| hiime_core::correct::AutoRule::parse(l).err())
        .collect()
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PrivacySettings {
    pub context_ttl_secs: u64,
    pub context_max_chars: u64,
    pub app_blocklist: Vec<String>,
    pub allow_cloud: bool,
    pub cloud_disabled_apps: Vec<String>,
    pub learning: bool,
    pub learning_to_cloud: bool,
    pub learning_max_entries: u64,
    pub learning_retention_days: u64,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record, serde::Serialize, serde::Deserialize)]
pub struct ProfileSettings {
    pub name: String,
    pub provider: Provider,
    pub endpoint: Option<String>,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    /// AI 最多補充幾個關聯詞。
    pub candidates: u32,
    pub debounce_ms: u64,
    pub timeout_ms: u64,
    /// `None`：沒寫（Claude 一律雲端，Ollama 與 Apple 視為本機）。
    pub cloud: Option<bool>,
    pub api_key_env: Option<String>,
    /// Keychain 一般密碼項目的服務名稱（帳號固定 `hiime`）。
    pub api_key_keychain: Option<String>,
    pub effort: Option<String>,
    /// 送給模型的上下文最多幾個字。設定 App 沒有這個欄位的 UI，存檔時照原值帶回。
    /// 控制通道（JSON）缺這個欄位時（設定 App 與輸入法版本不同）用預設值。
    #[serde(default = "default_context_chars")]
    pub context_chars: u32,
}

fn default_context_chars() -> u32 {
    DEFAULT_CONTEXT_CHARS as u32
}

/// 綁定：`key` 是輸入法 id 或 App bundle id。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AppBinding {
    pub key: String,
    pub profile: String,
}

#[derive(Debug, Clone, Copy, PartialEq, uniffi::Enum, serde::Serialize, serde::Deserialize)]
pub enum Provider {
    Ollama,
    Claude,
    /// Apple 內建模型；`model`、`endpoint`、API key、`effort` 都不使用。
    Apple,
}

/// 新 profile 的預設值（與手寫設定檔省略欄位時相同）；`model` 是空字串，Apple 以外要使用者填。
#[uniffi::export]
pub fn default_profile_settings(provider: Provider) -> ProfileSettings {
    let provider_name = match provider {
        Provider::Ollama => "ollama",
        Provider::Claude => "claude",
        Provider::Apple => "apple",
    };
    let text = format!("[profiles.p]\nprovider = \"{provider_name}\"\nmodel = \"\"\n");
    let config = Config::parse(&text).expect("內建的 profile 範本一定能解析");
    let mut p = Settings::from(config).profiles.remove(0);
    p.name = String::new();
    p
}

/// 讀設定檔給設定視窗。檔案不存在時回傳預設值；格式錯誤時回傳錯誤（視窗不可拿預設值覆寫原檔）。
#[uniffi::export]
pub fn load_settings(path: String) -> Result<Settings, HiImeError> {
    Ok(read_config(Path::new(&path))?.into())
}

/// 驗證後寫回設定檔（原檔的註解不保留）。存檔成功後刪掉設定檔旁 `tables/` 裡沒有被任何字根表
/// 引用的 `.cin`（移除的表、匯入後又取消的複本）；清理失敗不影響存檔結果。
#[uniffi::export]
pub fn save_settings(path: String, settings: Settings) -> Result<(), HiImeError> {
    let config = Config::try_from(settings).map_err(HiImeError::Settings)?;
    config
        .save(Path::new(&path))
        .map_err(|e| HiImeError::Settings(format!("無法寫入設定檔 {path}：{e}")))?;
    remove_unused_tables(&path, &config);
    Ok(())
}

/// 只動 `tables/` 目錄裡（不遞迴）的 `.cin` 一般檔。用檔案身分（裝置與 inode）判斷有沒有被引用，
/// 設定裡的路徑大小寫不同（APFS 不分大小寫）、經過 `..` 或 symlink 指向同一個檔案都算引用。
fn remove_unused_tables(config_path: &str, config: &Config) {
    use std::os::unix::fs::MetadataExt;
    let Ok(dir) = std::fs::read_dir(tables_dir(config_path)) else {
        return;
    };
    let used: Vec<(u64, u64)> = config
        .cin_tables
        .iter()
        .filter_map(|t| std::fs::metadata(table_path(config_path, &t.file)).ok())
        .map(|m| (m.dev(), m.ino()))
        .collect();
    for entry in dir.flatten() {
        let path = entry.path();
        let is_cin = path.extension().is_some_and(|e| e == "cin");
        let unused = entry
            .metadata()
            .is_ok_and(|m| m.is_file() && !used.contains(&(m.dev(), m.ino())));
        if is_cin
            && unused
            && let Err(e) = std::fs::remove_file(&path)
        {
            eprintln!("HiIme：無法刪除未使用的字根表 {}：{e}", path.display());
        }
    }
}

impl From<Config> for Settings {
    fn from(c: Config) -> Self {
        let bindings = |m: std::collections::BTreeMap<String, String>| {
            m.into_iter()
                .map(|(key, profile)| AppBinding { key, profile })
                .collect()
        };
        Self {
            cin_tables: c.cin_tables.into_iter().map(Into::into).collect(),
            privacy: PrivacySettings {
                context_ttl_secs: c.privacy.context_ttl_secs,
                context_max_chars: c.privacy.context_max_chars as u64,
                app_blocklist: c.privacy.app_blocklist,
                allow_cloud: c.privacy.allow_cloud,
                cloud_disabled_apps: c.privacy.cloud_disabled_apps,
                learning: c.privacy.learning,
                learning_to_cloud: c.privacy.learning_to_cloud,
                learning_max_entries: c.privacy.learning_max_entries as u64,
                learning_retention_days: c.privacy.learning_retention_days,
            },
            profiles: c
                .profiles
                .into_iter()
                .map(|(name, p)| ProfileSettings {
                    name,
                    provider: match p.provider {
                        ProviderKind::Ollama => Provider::Ollama,
                        ProviderKind::Claude => Provider::Claude,
                        ProviderKind::Apple => Provider::Apple,
                    },
                    endpoint: p.endpoint,
                    model: p.model,
                    temperature: p.temperature,
                    max_tokens: p.max_tokens,
                    candidates: p.candidates as u32,
                    debounce_ms: p.debounce_ms,
                    timeout_ms: p.timeout_ms,
                    cloud: p.cloud,
                    api_key_env: p.api_key_env,
                    api_key_keychain: p.api_key_keychain,
                    effort: p.effort,
                    context_chars: p.context_chars as u32,
                })
                .collect(),
            ime: bindings(c.ime),
            apps: bindings(c.apps),
            correction: CorrectionSettings {
                enabled: c.correction.enabled,
                use_ai: c.correction.use_ai,
                auto_learned: c.correction.auto_learned,
                auto_rules: c.correction.auto_rules,
            },
            inline_apps: c.display.inline_apps,
            suggest_after_backspace: c.display.suggest_after_backspace,
            words: WordSettings {
                include_builtin: c.words.include_builtin,
                file: c.words.file,
            },
        }
    }
}

/// 轉成核心設定並驗證；錯誤訊息直接顯示給使用者。
impl TryFrom<Settings> for Config {
    type Error = String;

    fn try_from(s: Settings) -> Result<Self, String> {
        let mut profiles = std::collections::BTreeMap::new();
        for p in s.profiles {
            let (name, profile) = to_ai_profile(p)?;
            if profiles.insert(name.clone(), profile).is_some() {
                return Err(format!("AI profile 名稱「{name}」重複"));
            }
        }
        let bindings = |list: Vec<AppBinding>, what: &str| {
            let mut map = std::collections::BTreeMap::new();
            for b in list {
                let key = b.key.trim().to_string();
                let profile = b.profile.trim().to_string();
                if key.is_empty() {
                    return Err(format!("{what}不可空白"));
                }
                if !profiles.contains_key(&profile) {
                    return Err(format!(
                        "{what}「{key}」綁定的 AI profile「{profile}」不存在"
                    ));
                }
                if map.insert(key.clone(), profile).is_some() {
                    return Err(format!("{what}「{key}」重複綁定"));
                }
            }
            Ok(map)
        };
        let mut cin_tables: Vec<CinTableEntry> = Vec::new();
        for t in s.cin_tables {
            let id = t.id.trim().to_string();
            let name = t.name.trim().to_string();
            let file = t.file.trim().to_string();
            if id.is_empty() || file.is_empty() {
                return Err(format!("字根表「{name}」的 id 或檔案不可空白"));
            }
            if name.is_empty() {
                return Err(format!("字根表「{id}」的名稱不可空白"));
            }
            if cin_tables.iter().any(|e| e.id == id) {
                return Err(format!("字根表 id「{id}」重複"));
            }
            cin_tables.push(CinTableEntry {
                id,
                name,
                file,
                buffered: t.buffered,
            });
        }
        let ime = bindings(s.ime, "輸入法")?;
        for key in ime.keys() {
            if let Some(id) = key.strip_prefix("cin:")
                && !cin_tables.iter().any(|t| t.id == id)
            {
                return Err(format!("輸入法「{key}」綁定的字根表「{id}」不存在"));
            }
        }
        let apps = bindings(s.apps, "App")?;
        // 0 會在套用時淘汰所有學習紀錄並立即存檔，無法復原。
        if s.privacy.learning_max_entries == 0 || s.privacy.learning_retention_days == 0 {
            return Err("學習紀錄的保留天數與筆數上限至少要 1".into());
        }
        Ok(Config {
            cin_table: None,
            cin_tables,
            privacy: Privacy {
                context_ttl_secs: s.privacy.context_ttl_secs,
                context_max_chars: s.privacy.context_max_chars as usize,
                app_blocklist: s.privacy.app_blocklist,
                allow_cloud: s.privacy.allow_cloud,
                cloud_disabled_apps: s.privacy.cloud_disabled_apps,
                learning: s.privacy.learning,
                learning_to_cloud: s.privacy.learning_to_cloud,
                learning_max_entries: s.privacy.learning_max_entries as usize,
                learning_retention_days: s.privacy.learning_retention_days,
            },
            profiles,
            ime,
            apps,
            correction: Correction {
                enabled: s.correction.enabled,
                use_ai: s.correction.use_ai,
                auto_learned: s.correction.auto_learned,
                auto_rules: s
                    .correction
                    .auto_rules
                    .iter()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect(),
            },
            display: Display {
                inline_apps: s
                    .inline_apps
                    .iter()
                    .map(|a| a.trim().to_string())
                    .filter(|a| !a.is_empty())
                    .collect(),
                suggest_after_backspace: s.suggest_after_backspace,
            },
            words: hiime_core::config::Words {
                include_builtin: s.words.include_builtin,
                file: s.words.file,
            },
        })
    }
}

/// 驗證並轉換一個 profile，回傳 trim 過的名稱。
fn to_ai_profile(p: ProfileSettings) -> Result<(String, AiProfile), String> {
    let name = p.name.trim().to_string();
    if name.is_empty() {
        return Err("AI profile 名稱不可空白".into());
    }
    if p.provider != Provider::Apple && p.model.trim().is_empty() {
        return Err(format!("AI profile「{name}」的模型不可空白"));
    }
    if !p.temperature.is_finite() {
        return Err(format!("AI profile「{name}」的數值無效"));
    }
    if p.candidates == 0 {
        return Err(format!("AI profile「{name}」的 AI 補充數至少要 1"));
    }
    let profile = AiProfile {
        provider: match p.provider {
            Provider::Ollama => ProviderKind::Ollama,
            Provider::Claude => ProviderKind::Claude,
            Provider::Apple => ProviderKind::Apple,
        },
        endpoint: non_blank(p.endpoint),
        model: p.model.trim().to_string(),
        temperature: p.temperature,
        max_tokens: p.max_tokens,
        candidates: p.candidates as usize,
        debounce_ms: p.debounce_ms,
        timeout_ms: p.timeout_ms,
        cloud: p.cloud,
        api_key_env: non_blank(p.api_key_env),
        api_key_keychain: non_blank(p.api_key_keychain),
        effort: non_blank(p.effort),
        context_chars: p.context_chars as usize,
        length: Default::default(),
        min_confidence: Default::default(),
    };
    Ok((name, profile))
}

/// 設定視窗「測試」按鈕送出的範例句子（固定文字，不含使用者打過的內容）。
/// 不可和 prompt 例子中的句子相同，否則模型照抄例子也會看起來正常。
const TEST_CONTEXT: &str = "我們明天去";

/// 測試結果：模型給的關聯詞（和打字時一樣過濾過，可能是空的）與實際耗時。
#[derive(Debug, Clone, PartialEq, uniffi::Record, serde::Serialize, serde::Deserialize)]
pub struct ProfileTest {
    pub suggestions: Vec<String>,
    pub millis: u64,
    /// 這個 profile 的逾時設定；`millis` 超過它時，打字時的請求會被丟棄。
    pub timeout_ms: u64,
}

/// 用設定視窗目前的 profile 內容（可以是還沒存的）送一次範例請求，最多等 60 秒。
/// 會阻塞到有結果，外殼要在背景執行緒呼叫。Claude 讀的是 Keychain 裡已存的 key；
/// Apple 走外殼註冊的模型（見 [`HostLanguageModel`]）。
#[uniffi::export]
pub fn test_profile(profile: ProfileSettings) -> Result<ProfileTest, HiImeError> {
    let mut profile = profile;
    if profile.name.trim().is_empty() {
        profile.name = "測試".into();
    }
    let (_, profile) = to_ai_profile(profile).map_err(HiImeError::Settings)?;
    hiime_core::ai::claude::clear_keychain_cache();
    let provider = build_provider(&profile).map_err(|e| HiImeError::Settings(e.to_string()))?;
    let req = CompletionRequest {
        background: String::new(),
        context: TEST_CONTEXT.into(),
        preedit: String::new(),
        n: profile.candidates,
        examples: Vec::new(),
    };
    let start = std::time::Instant::now();
    let result = runtime().block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(60), provider.complete(req)).await
    });
    let millis = start.elapsed().as_millis() as u64;
    let raw = result
        .unwrap_or(Err(AiError::Timeout))
        .map_err(|e| match e {
            AiError::Timeout => HiImeError::Settings("等了 60 秒仍沒有回應".into()),
            e => HiImeError::Settings(e.to_string()),
        })?;
    // 固定的範例句子，不需要詞庫判斷一個字的回聲。這裡不知道詞語目錄，不過濾簡體字與大陸用語。
    let mut suggestions = clean_candidates(
        raw,
        TEST_CONTEXT,
        &AssocIndex::default(),
        &WordFilter::default(),
    );
    suggestions.truncate(profile.candidates);
    Ok(ProfileTest {
        suggestions,
        millis,
        timeout_ms: profile.timeout_ms,
    })
}

/// 空白字串視同未設定（Swift 文字欄位清空時給的是空字串）。
fn non_blank(s: Option<String>) -> Option<String> {
    s.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// 把開頭的 `~/` 換成家目錄。
fn expand_home(path: &str) -> String {
    match (path.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => format!("{home}/{rest}"),
        _ => path.to_string(),
    }
}

/// 把以 Unicode 字元計的游標換成 UTF-16 code unit。
fn utf16_cursor(text: &str, chars: usize) -> u32 {
    text.chars().take(chars).map(char::len_utf16).sum::<usize>() as u32
}

impl From<SessionResponse> for ImeResponse {
    fn from(r: SessionResponse) -> Self {
        let range = |m: &hiime_core::session::Mark| {
            let start = utf16_cursor(&r.engine.preedit, m.start);
            (
                start,
                utf16_cursor(&r.engine.preedit, m.start + m.len) - start,
            )
        };
        let marks = r
            .marks
            .iter()
            .map(|m| {
                let (start_utf16, len_utf16) = range(m);
                let (alt_start_utf16, alt_len_utf16) = m.alt.as_deref().map_or((0, 0), range);
                ImeMark {
                    start_utf16,
                    len_utf16,
                    to: m.to.clone(),
                    habit: m.habit,
                    alt_start_utf16,
                    alt_len_utf16,
                    alt_to: m.alt.as_ref().map_or(String::new(), |a| a.to.clone()),
                    alt_habit: m.alt.as_ref().is_some_and(|a| a.habit),
                }
            })
            .collect();
        let auto = r
            .auto
            .iter()
            .map(|a| {
                let start = utf16_cursor(&r.engine.preedit, a.start);
                ImeAutoMark {
                    start_utf16: start,
                    len_utf16: utf16_cursor(&r.engine.preedit, a.start + a.len) - start,
                    from: a.from.clone(),
                }
            })
            .collect();
        let optional_range = |range: Option<(usize, usize)>| match range {
            Some((start, len)) => {
                let s = utf16_cursor(&r.engine.preedit, start);
                (s, utf16_cursor(&r.engine.preedit, start + len) - s)
            }
            None => (0, 0),
        };
        let (focus_start_utf16, focus_len_utf16) = optional_range(r.focus);
        let (dead_start_utf16, dead_len_utf16) = optional_range(r.dead_code);
        Self {
            marks,
            auto,
            fix_selected: r.fix_selected.map_or(-1, |i| i as i32),
            focus_start_utf16,
            focus_len_utf16,
            dead_start_utf16,
            dead_len_utf16,
            select_keys: r.select_keys,
            inline: r.inline,
            consumed: r.engine.consumed,
            cursor_utf16: utf16_cursor(&r.engine.preedit, r.engine.cursor),
            commit: r.engine.commit,
            preedit: r.engine.preedit,
            candidates: r.engine.candidates,
            default_candidate: r.default_candidate as u32,
            suggestions: r
                .suggestions
                .into_iter()
                .map(|s| ImeSuggestion {
                    typed: s.typed,
                    text: s.text,
                    local: s.local,
                })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoopListener;

    impl SuggestionListener for NoopListener {
        fn suggestions_ready(&self) {}
    }

    const DICT: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../data/bpmf/mcbopomofo-data.txt"
    );

    fn bopomofo() -> Arc<ImeSession> {
        ImeSession::new_bopomofo(
            DICT.into(),
            "/nonexistent/hiime/config.toml".into(),
            Arc::new(NoopListener),
        )
        .unwrap()
    }

    fn type_keys(s: &ImeSession, keys: &str) -> ImeResponse {
        let mut last = None;
        for c in keys.chars() {
            last = Some(s.handle_key(ImeKey::Char { text: c.into() }, false, false));
        }
        last.unwrap()
    }

    #[test]
    fn bopomofo_commits_sentence() {
        let s = bopomofo();
        let r = type_keys(&s, "su3cl3");
        assert!(r.consumed);
        assert_eq!(r.preedit, "你好");
        assert_eq!(r.cursor_utf16, 2);
        let r = s.handle_key(ImeKey::Enter, false, false);
        assert_eq!(r.commit, "你好");
        assert!(r.preedit.is_empty());
        // 送出句子後收起清單；沒有設定檔：AI 停用。
        assert!(r.suggestions.is_empty());
        assert!(s.on_suggestions().is_none());
    }

    #[test]
    fn reset_discards_composition() {
        let s = bopomofo();
        type_keys(&s, "su3");
        s.reset();
        // 已清空：Enter 不再被吃。
        let r = s.handle_key(ImeKey::Enter, false, false);
        assert!(!r.consumed);
        assert!(r.commit.is_empty());
    }

    struct ChannelListener(Mutex<std::sync::mpsc::Sender<()>>);

    impl SuggestionListener for ChannelListener {
        fn suggestions_ready(&self) {
            self.0.lock().unwrap().send(()).unwrap();
        }
    }

    /// AI 結果經工作執行緒通知外殼，再由 on_suggestions 取出（這裡連不上服務，結果是錯誤，不顯示）。
    #[test]
    fn ai_result_reaches_listener() {
        let dir = std::env::temp_dir().join(format!("hiime-ffi-ai-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        std::fs::write(
            &config,
            "[profiles.p]\nprovider = \"ollama\"\nendpoint = \"http://127.0.0.1:1\"\n\
             model = \"m\"\ndebounce_ms = 0\n[ime]\nbopomofo = \"p\"\n",
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let s = ImeSession::new_bopomofo(
            DICT.into(),
            config.display().to_string(),
            Arc::new(ChannelListener(Mutex::new(tx))),
        )
        .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        type_keys(&s, "su3cl3");
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        assert!(s.latest.lock().unwrap().is_some());
        assert!(s.on_suggestions().is_none());
        assert!(s.latest.lock().unwrap().is_none());
    }

    #[test]
    fn cursor_is_converted_to_utf16() {
        assert_eq!(utf16_cursor("a😀b", 0), 0);
        assert_eq!(utf16_cursor("a😀b", 2), 3);
        assert_eq!(utf16_cursor("a😀b", 3), 4);
        assert_eq!(utf16_cursor("你好", 1), 1);
        // 超過長度時停在結尾。
        assert_eq!(utf16_cursor("😀", 5), 2);
    }

    #[test]
    fn cin_without_table_is_error() {
        let r = ImeSession::new_cin(
            "/nonexistent/config.toml".into(),
            DICT.into(),
            None,
            Arc::new(NoopListener),
        );
        assert!(matches!(r, Err(HiImeError::Load(_))));
    }

    /// 舊格式的 `cin_table` 遷移成一筆：id 取檔名、名稱取 `%cname`。
    #[test]
    fn cin_loads_legacy_cin_table() {
        let dir = temp_dir("legacy");
        let config = dir.join("config.toml");
        let config_path = config.display().to_string();
        std::fs::write(&config, format!("cin_table = \"{TOY}\"\n")).unwrap();
        let s = ImeSession::new_cin(
            config_path.clone(),
            DICT.into(),
            None,
            Arc::new(NoopListener),
        )
        .unwrap();
        let tables = list_cin_tables(config_path.clone());
        let settings = load_settings(config_path.clone()).unwrap();
        // 表讀不到時名稱用檔名，設定照樣讀得進來。
        std::fs::write(&config, "cin_table = \"/nonexistent/My Table.cin\"\n").unwrap();
        let missing = list_cin_tables(config_path);
        std::fs::remove_dir_all(&dir).unwrap();
        type_keys(&s, "a");
        let r = s.handle_key(ImeKey::Space, false, false);
        assert_eq!(r.commit, "日");
        assert_eq!(s.active_cin_table().as_deref(), Some("toy"));
        let want = CinTableInfo {
            id: "toy".into(),
            name: "玩具".into(),
            file: TOY.into(),
            buffered: false,
        };
        assert_eq!(tables, std::slice::from_ref(&want));
        assert_eq!(settings.cin_tables, [want]);
        assert_eq!(
            missing,
            [CinTableInfo {
                id: "my-table".into(),
                name: "My Table".into(),
                file: "/nonexistent/My Table.cin".into(),
                buffered: false,
            }]
        );
    }

    /// 另一張玩具表：`a` 打出「月」。
    const OTHER_CIN: &str =
        "%cname 另一張\n%keyname begin\na 甲\n%keyname end\n%chardef begin\na 月\n%chardef end\n";

    /// 設定檔：`toy`（絕對路徑）與 `b`（tables/ 下的相對路徑）兩張表，各自綁不同的 profile。
    fn two_tables(test: &str) -> (std::path::PathBuf, String) {
        let dir = temp_dir(test);
        std::fs::create_dir_all(dir.join("tables")).unwrap();
        std::fs::write(dir.join("tables/b.cin"), OTHER_CIN).unwrap();
        let config = dir.join("config.toml");
        std::fs::write(
            &config,
            format!(
                "[[cin_tables]]\nid = \"toy\"\nname = \"玩具\"\nfile = \"{TOY}\"\n\
                 [[cin_tables]]\nid = \"b\"\nname = \"B\"\nfile = \"b.cin\"\n\
                 [profiles.p]\nprovider = \"ollama\"\nmodel = \"m\"\n\
                 [profiles.q]\nprovider = \"ollama\"\nmodel = \"m2\"\n\
                 [ime]\ncin = \"p\"\n\"cin:b\" = \"q\"\n"
            ),
        )
        .unwrap();
        let path = config.display().to_string();
        (dir, path)
    }

    fn first_char(s: &ImeSession) -> String {
        type_keys(s, "a");
        s.handle_key(ImeKey::Space, false, false).commit
    }

    #[test]
    fn new_cin_picks_table_by_id() {
        let (dir, config) = two_tables("pick");
        let open = |id: Option<&str>| {
            ImeSession::new_cin(
                config.clone(),
                DICT.into(),
                id.map(Into::into),
                Arc::new(NoopListener),
            )
            .unwrap()
        };
        let b = open(Some("b"));
        let unknown = open(Some("nope"));
        let none = open(None);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(first_char(&b), "月");
        assert_eq!(b.active_cin_table().as_deref(), Some("b"));
        assert!(
            b.ai_status().starts_with("AI：q（m2）"),
            "{}",
            b.ai_status()
        );
        for s in [unknown, none] {
            assert_eq!(first_char(&s), "日");
            assert_eq!(s.active_cin_table().as_deref(), Some("toy"));
            assert!(s.ai_status().starts_with("AI：p（m）"), "{}", s.ai_status());
        }
    }

    #[test]
    fn switch_cin_table_changes_table_and_ai_binding() {
        let (dir, config) = two_tables("switch");
        let s = ImeSession::new_cin(config, DICT.into(), None, Arc::new(NoopListener)).unwrap();
        s.switch_cin_table("b".into()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(s.active_cin_table().as_deref(), Some("b"));
        assert_eq!(first_char(&s), "月");
        assert!(
            s.ai_status().starts_with("AI：q（m2）"),
            "{}",
            s.ai_status()
        );
        // 找不到：回報錯誤，維持原表。
        assert!(matches!(
            s.switch_cin_table("nope".into()),
            Err(HiImeError::Load(_))
        ));
        assert_eq!(first_char(&s), "月");
        s.switch_cin_table("toy".into()).unwrap();
        assert_eq!(first_char(&s), "日");
        assert!(s.ai_status().starts_with("AI：p（m）"), "{}", s.ai_status());
        // 注音 session 不能換表。
        assert!(bopomofo().switch_cin_table("toy".into()).is_err());
        assert_eq!(bopomofo().active_cin_table(), None);
    }

    #[test]
    fn list_cin_tables_keeps_order() {
        let (dir, config) = two_tables("list");
        let tables = list_cin_tables(config);
        std::fs::remove_dir_all(&dir).unwrap();
        let ids: Vec<_> = tables.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["toy", "b"]);
        assert_eq!(tables[1].file, "b.cin");
        assert!(list_cin_tables("/nonexistent/config.toml".into()).is_empty());
    }

    #[test]
    fn import_cin_table_copies_and_dedupes_id() {
        let (dir, config) = two_tables("import");
        // id「toy」已在設定中 → toy-2；沒存檔再匯入一次，tables/toy-2.cin 已存在 → toy-3。
        let first = import_cin_table(config.clone(), TOY.into()).unwrap();
        let second = import_cin_table(config.clone(), TOY.into()).unwrap();
        // 沒有 %cname 的表用檔名當名稱；非 ASCII 字元不進 id。
        let src = dir.join("我的 Array30.cin");
        std::fs::write(&src, OTHER_CIN.replace("%cname 另一張\n", "")).unwrap();
        let third = import_cin_table(config.clone(), src.display().to_string()).unwrap();
        let copied = std::fs::read_to_string(dir.join("tables/toy-2.cin")).unwrap();
        let has_third = dir.join("tables/array30.cin").exists();
        // 無效的表不複製。
        let bad = dir.join("bad.cin");
        std::fs::write(&bad, "%chardef begin\n%chardef end\n").unwrap();
        let r = import_cin_table(config.clone(), bad.display().to_string());
        let bad_copied = dir.join("tables/bad.cin").exists();
        std::fs::remove_dir_all(&dir).unwrap();
        let info = |id: &str, name: &str| CinTableInfo {
            id: id.into(),
            name: name.into(),
            file: format!("{id}.cin"),
            buffered: false,
        };
        assert_eq!(first, info("toy-2", "玩具"));
        assert_eq!(second, info("toy-3", "玩具"));
        assert_eq!(third, info("array30", "我的 Array30"));
        assert_eq!(copied, std::fs::read_to_string(TOY).unwrap());
        assert!(has_third);
        assert!(matches!(r, Err(HiImeError::Load(_))));
        assert!(!bad_copied);
    }

    /// 設定的路徑和實際檔名寫法不同（大小寫、經過 `..`），指向同一個檔案就不刪。
    #[test]
    fn save_settings_keeps_tables_referenced_by_other_spelling() {
        let (dir, config) = two_tables("cleanup-spelling");
        std::fs::write(dir.join("tables/upper.cin"), OTHER_CIN).unwrap();
        let mut s = load_settings(config.clone()).unwrap();
        s.cin_tables[1].file = "../tables/b.cin".into();
        s.cin_tables.push(CinTableInfo {
            id: "upper".into(),
            name: "U".into(),
            file: "UPPER.cin".into(),
            buffered: false,
        });
        // 分大小寫的檔案系統上 UPPER.cin 找不到，upper.cin 就沒有被引用。
        let case_insensitive = dir.join("tables/UPPER.cin").exists();
        save_settings(config, s).unwrap();
        let b_left = dir.join("tables/b.cin").exists();
        let upper_left = dir.join("tables/upper.cin").exists();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(b_left);
        assert_eq!(upper_left, case_insensitive);
    }

    #[test]
    fn ascii_ids() {
        assert_eq!(ascii_id("Array30"), "array30");
        assert_eq!(ascii_id("行列 30 版"), "30");
        assert_eq!(ascii_id("my table!"), "my-table");
        assert_eq!(ascii_id("行列"), "table");
    }

    #[test]
    fn save_settings_removes_unused_tables() {
        let (dir, config) = two_tables("cleanup");
        let imported = import_cin_table(config.clone(), TOY.into()).unwrap();
        std::fs::write(dir.join("tables/notes.txt"), "keep").unwrap();
        let mut s = load_settings(config.clone()).unwrap();
        // 匯入的表加進清單，移除 b：tables/b.cin 沒有被引用，存檔後刪掉。
        s.cin_tables.retain(|t| t.id != "b");
        s.ime.retain(|b| b.key != "cin:b");
        s.cin_tables.push(imported.clone());
        save_settings(config.clone(), s.clone()).unwrap();
        let b_left = dir.join("tables/b.cin").exists();
        let imported_left = dir.join("tables").join(&imported.file).exists();
        let notes_left = dir.join("tables/notes.txt").exists();
        let back = load_settings(config).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!b_left);
        assert!(imported_left && notes_left);
        // 絕對路徑的表不在 tables/，不受影響。
        assert!(Path::new(TOY).exists());
        assert_eq!(back, s);
    }

    /// 測試專用的暫存目錄（名稱含測試名稱，平行執行不互相干擾）。
    fn temp_dir(test: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hiime-ffi-{test}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const TOY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/toy.cin");
    const EXAMPLE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config.example.toml");

    #[test]
    fn load_settings_missing_file_is_default() {
        let s = load_settings("/nonexistent/hiime/config.toml".into()).unwrap();
        assert_eq!(s, Settings::from(Config::default()));
        assert!(s.profiles.is_empty());
        assert!(!s.privacy.allow_cloud);
    }

    #[test]
    fn load_settings_bad_file_is_error() {
        let dir = temp_dir("load-bad");
        let path = dir.join("config.toml");
        std::fs::write(&path, "[privacy\n").unwrap();
        let r = load_settings(path.display().to_string());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(r, Err(HiImeError::Settings(_))));
    }

    #[test]
    fn settings_round_trip_through_file() {
        let dir = temp_dir("round-trip");
        let path = dir.join("nested/config.toml").display().to_string();
        let example = load_settings(EXAMPLE.into()).unwrap();
        assert_eq!(example.profiles.len(), 3);
        save_settings(path.clone(), example.clone()).unwrap();
        let back = load_settings(path.clone()).unwrap();
        let core = Config::load(Path::new(&path)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(back, example);
        assert_eq!(core, Config::load(Path::new(EXAMPLE)).unwrap());
    }

    /// 設定 App 沒有 context_chars 的 UI：讀進來再存回去，手寫的值要保留。
    #[test]
    fn context_chars_survives_load_and_save() {
        let dir = temp_dir("context-chars");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "[profiles.p]\nprovider = \"apple\"\ncontext_chars = 800\n",
        )
        .unwrap();
        let path = path.display().to_string();
        let s = load_settings(path.clone()).unwrap();
        assert_eq!(s.profiles[0].context_chars, 800);
        save_settings(path.clone(), s).unwrap();
        let core = Config::load(Path::new(&path)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(core.profiles["p"].context_chars, 800);
    }

    #[test]
    fn profile_json_without_context_chars_uses_default() {
        let mut v = serde_json::to_value(default_profile_settings(Provider::Apple)).unwrap();
        v.as_object_mut().unwrap().remove("context_chars");
        let p: ProfileSettings = serde_json::from_value(v).unwrap();
        assert_eq!(p.context_chars, 300);
    }

    #[test]
    fn learning_settings_round_trip() {
        let dir = temp_dir("learning");
        let path = dir.join("config.toml").display().to_string();
        let mut s = load_settings(EXAMPLE.into()).unwrap();
        s.privacy.learning = false;
        s.privacy.learning_to_cloud = true;
        s.privacy.learning_max_entries = 10;
        s.privacy.learning_retention_days = 7;
        save_settings(path.clone(), s.clone()).unwrap();
        let back = load_settings(path.clone()).unwrap();
        let core = Config::load(Path::new(&path)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(back, s);
        assert!(!core.privacy.learning);
        assert!(core.privacy.learning_to_cloud);
        assert_eq!(core.privacy.learning_max_entries, 10);
        assert_eq!(core.privacy.learning_retention_days, 7);
    }

    /// 其他測試也共用這份紀錄、同時在跑：累計到 100 次再清除，只看有沒有歸零重算。
    #[test]
    fn clear_learning_empties_shared_store() {
        const PREFIX: &str = "今天天氣很好";
        for _ in 0..100 {
            let store = learn_store("");
            let mut store = store.lock().unwrap();
            store.record(
                PREFIX,
                "我們去公園",
                hiime_core::learn::Signal::Accepted,
                true,
                1_800_000_000,
            );
            store.count_round(true, true, Some(true));
        }
        let counts = || {
            let s = learning_stats(String::new());
            [
                s.recorded_accepted,
                s.local_shown,
                s.local_adopted,
                s.ai_shown,
            ]
        };
        assert!(learning_stats(String::new()).entries >= 1);
        assert!(counts().iter().all(|n| *n >= 100));
        clear_learning(String::new()).unwrap();
        assert!(counts().iter().all(|n| *n < 100));
        let hits = learn_store("")
            .lock()
            .unwrap()
            .lookup(PREFIX, 1_800_000_000);
        assert!(hits.is_empty());
    }

    #[test]
    fn focus_and_dead_code_are_converted_to_utf16() {
        let r = ImeResponse::from(SessionResponse {
            engine: hiime_core::engine::EngineResponse {
                preedit: "😀日木".into(),
                ..Default::default()
            },
            focus: Some((1, 1)),
            dead_code: Some((1, 2)),
            select_keys: "0123".into(),
            ..Default::default()
        });
        assert_eq!((r.focus_start_utf16, r.focus_len_utf16), (2, 1));
        assert_eq!((r.dead_start_utf16, r.dead_len_utf16), (2, 2));
        assert_eq!(r.select_keys, "0123");
        assert_eq!(
            ImeResponse::from(SessionResponse::default()).focus_len_utf16,
            0
        );
    }

    /// 注音的紅字前面有非 BMP 字元（「𢻷」佔 2 個 UTF-16 單位）時，範圍與游標照樣對得上。
    #[test]
    fn rejected_syllable_after_non_bmp_char_is_in_utf16() {
        let s = bopomofo();
        type_keys(&s, "18");
        s.handle_key(ImeKey::Space, false, false);
        let list = s.handle_key(ImeKey::Down, false, false).candidates;
        let index = list.iter().position(|c| c == "𢻷").unwrap() as u32;
        let r = s.handle_key(ImeKey::Select { index }, false, false);
        assert_eq!((r.preedit.as_str(), r.dead_len_utf16), ("𢻷", 0));
        // ㄅㄧㄥˊ：只有聲調不對。
        let r = type_keys(&s, "1u/6");
        assert_eq!(r.preedit, "𢻷ㄅㄧㄥˊ");
        assert_eq!((r.dead_start_utf16, r.dead_len_utf16), (2, 4));
        assert_eq!(r.cursor_utf16, 6);
        assert_eq!(s.flush_composition(), "𢻷");
    }

    /// 字根表：短碼按 Space 後的紅字與補救清單，前面有非 BMP 字元時範圍照樣對得上。
    #[test]
    fn missed_code_after_non_bmp_char_is_in_utf16() {
        let (dir, config, dict) = words_fixture("cin-rescue", None);
        let table = "%selkey abc\n%keyname begin\nx 😀\ny 乙\nz 丙\n%keyname end\n\
            %chardef begin\nx 𢻷\nzyx 台\n%chardef end\n";
        std::fs::create_dir(dir.join("tables")).unwrap();
        std::fs::write(dir.join("tables/t.cin"), table).unwrap();
        // 錯字修正關閉時沒有單字分數，只有紅字；開啟時另外列出差一個字根的「台」。
        for (enabled, want) in [(false, vec![]), (true, vec!["台".to_string()])] {
            let text = format!(
                "[correction]\nenabled = {enabled}\n\
                 [[cin_tables]]\nid = \"t\"\nname = \"t\"\nfile = \"t.cin\"\nbuffered = true\n"
            );
            std::fs::write(&config, text).unwrap();
            let listener = Arc::new(NoopListener);
            let s = ImeSession::new_cin(config.clone(), dict.clone(), None, listener).unwrap();
            type_keys(&s, "x");
            s.handle_key(ImeKey::Space, false, false);
            assert_eq!(type_keys(&s, "yx").dead_len_utf16, 0, "還沒打滿");
            let mut r = s.handle_key(ImeKey::Space, false, false);
            assert_eq!(r.candidates, want);
            if enabled {
                assert_eq!((r.select_keys.as_str(), r.dead_len_utf16), ("123456789", 0));
                r = s.handle_key(ImeKey::Esc, false, false);
                assert!(r.candidates.is_empty());
            }
            assert_eq!(r.select_keys, "abc");
            assert_eq!(r.preedit, "𢻷乙😀");
            assert_eq!((r.dead_start_utf16, r.dead_len_utf16), (2, 3));
            assert_eq!(r.cursor_utf16, 5);
            assert_eq!(s.flush_composition(), "𢻷");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn response_carries_default_candidate() {
        let r = ImeResponse::from(SessionResponse {
            default_candidate: 2,
            ..Default::default()
        });
        assert_eq!(r.default_candidate, 2);
    }

    #[test]
    fn response_carries_suggestions() {
        let item = |typed: &str, text: &str, local| hiime_core::session::ListItem {
            typed: typed.into(),
            text: text.into(),
            local,
        };
        let r = ImeResponse::from(SessionResponse {
            suggestions: vec![item("會議", "室", true), item("", "改期", false)],
            ..Default::default()
        });
        let want = |typed: &str, text: &str, local| ImeSuggestion {
            typed: typed.into(),
            text: text.into(),
            local,
        };
        assert_eq!(
            r.suggestions,
            [want("會議", "室", true), want("", "改期", false)]
        );
    }

    /// 沒有設定檔（錯字修正關閉、沒有 AI）時，注音照樣有本機的關聯詞，Option+N 帶入。
    #[test]
    fn suggestions_work_without_correction_or_ai() {
        let s = bopomofo();
        let r = type_keys(&s, "cjo4u4"); // 會議
        assert_eq!(r.preedit, "會議");
        assert_eq!(
            (
                r.suggestions[0].typed.as_str(),
                r.suggestions[0].text.as_str()
            ),
            ("會議", "室")
        );
        let r = s.handle_key(ImeKey::Char { text: "1".into() }, false, true);
        assert_eq!(r.commit, "會議室");
    }

    #[test]
    fn save_settings_blank_optional_text_is_none() {
        let dir = temp_dir("blank");
        let path = dir.join("config.toml").display().to_string();
        let mut s = load_settings(EXAMPLE.into()).unwrap();
        s.profiles[0].endpoint = Some(String::new());
        s.profiles[0].effort = Some("".into());
        save_settings(path.clone(), s).unwrap();
        let back = load_settings(path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(back.profiles[0].endpoint, None);
        assert_eq!(back.profiles[0].effort, None);
    }

    #[test]
    fn save_settings_rejects_invalid() {
        let dir = temp_dir("invalid");
        let path = dir.join("config.toml").display().to_string();
        let mut base = load_settings(EXAMPLE.into()).unwrap();
        base.cin_tables.push(CinTableInfo {
            id: "a".into(),
            name: "A".into(),
            file: "a.cin".into(),
            buffered: false,
        });
        type Mutate = fn(&mut Settings);
        let cases: Vec<(&str, Mutate)> = vec![
            ("名稱不可空白", |s| s.profiles[0].name = " ".into()),
            ("重複", |s| {
                s.profiles[1].name = s.profiles[0].name.clone()
            }),
            ("模型不可空白", |s| s.profiles[0].model = " ".into()),
            ("AI 補充數", |s| s.profiles[0].candidates = 0),
            ("數值無效", |s| s.profiles[0].temperature = f32::NAN),
            ("不存在", |s| s.ime[0].profile = "nope".into()),
            ("不存在", |s| s.apps[0].profile = "nope".into()),
            ("不可空白", |s| s.apps[0].key = "".into()),
            ("重複綁定", |s| {
                let dup = s.ime[0].clone();
                s.ime.push(dup);
            }),
            ("字根表「a」的名稱不可空白", |s| {
                s.cin_tables[0].name = " ".into()
            }),
            ("id 或檔案不可空白", |s| {
                s.cin_tables[0].file = "".into()
            }),
            ("字根表 id「a」重複", |s| {
                let dup = s.cin_tables[0].clone();
                s.cin_tables.push(dup);
            }),
            ("字根表「x」不存在", |s| {
                let profile = s.profiles[0].name.clone();
                s.ime.push(AppBinding {
                    key: "cin:x".into(),
                    profile,
                });
            }),
            ("至少要 1", |s| s.privacy.learning_max_entries = 0),
            ("至少要 1", |s| s.privacy.learning_retention_days = 0),
        ];
        for (want, mutate) in cases {
            let mut s = base.clone();
            mutate(&mut s);
            match save_settings(path.clone(), s) {
                Err(HiImeError::Settings(m)) => assert!(m.contains(want), "{m}"),
                other => panic!("應該失敗（{want}）：{other:?}"),
            }
        }
        // 驗證失敗時不寫檔。
        assert!(!dir.join("config.toml").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn check_cin_table_counts_entries() {
        assert_eq!(check_cin_table(TOY.into()).unwrap(), 6);
        assert!(matches!(
            check_cin_table("/nonexistent/x.cin".into()),
            Err(HiImeError::Load(_))
        ));
        let dir = temp_dir("bad-cin");
        let bad = dir.join("bad.cin");
        std::fs::write(&bad, "%chardef begin\n%chardef end\n").unwrap();
        let r = check_cin_table(bad.display().to_string());
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(r, Err(HiImeError::Load(_))));
    }

    #[test]
    fn reload_config_swaps_cin_table() {
        let (dir, config_path) = two_tables("reload-cin");
        let config = Path::new(&config_path);
        let s = ImeSession::new_cin(
            config_path.clone(),
            DICT.into(),
            Some("b".into()),
            Arc::new(NoopListener),
        )
        .unwrap();
        assert_eq!(first_char(&s), "月");

        // 目前的表換了檔案內容：重新載入。
        std::fs::write(dir.join("tables/b.cin"), OTHER_CIN.replace("a 月", "a 星")).unwrap();
        s.reload_config(config_path.clone()).unwrap();
        assert_eq!(first_char(&s), "星");

        // 目前的表被移除：改用第一張，AI 綁定跟著換。
        let toy_only = format!("[[cin_tables]]\nid = \"toy\"\nname = \"玩具\"\nfile = \"{TOY}\"\n");
        std::fs::write(config, &toy_only).unwrap();
        s.reload_config(config_path.clone()).unwrap();
        assert_eq!(s.active_cin_table().as_deref(), Some("toy"));
        assert_eq!(first_char(&s), "日");
        assert!(s.ai_status().starts_with("AI 未使用"), "{}", s.ai_status());

        // 新表載入失敗：回報錯誤，保留舊表。
        std::fs::write(config, toy_only.replace(TOY, "/nonexistent/x.cin")).unwrap();
        assert!(matches!(
            s.reload_config(config_path.clone()),
            Err(HiImeError::Load(_))
        ));
        // 設定檔格式錯誤：回報錯誤，保留舊狀態。
        std::fs::write(config, "cin_tables = \n").unwrap();
        assert!(matches!(
            s.reload_config(config_path),
            Err(HiImeError::Settings(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(first_char(&s), "日");
        assert_eq!(s.active_cin_table().as_deref(), Some("toy"));
    }

    /// 字根表沒設定或載入失敗時，新的隱私設定仍立即套用（黑名單、allow_cloud = false）。
    #[test]
    fn reload_config_applies_privacy_even_if_cin_table_fails() {
        let dir = temp_dir("reload-cin-privacy");
        let config = dir.join("config.toml");
        let config_path = config.display().to_string();
        let ai = |extra: &str| {
            format!(
                "{extra}\n[profiles.p]\nprovider = \"ollama\"\nendpoint = \"http://127.0.0.1:1\"\n\
                 model = \"m\"\ndebounce_ms = 0\ncloud = true\n[ime]\ncin = \"p\"\n"
            )
        };
        let allow_cloud = "[privacy]\nallow_cloud = true";
        std::fs::write(
            &config,
            ai(&format!("cin_table = \"{TOY}\"\n{allow_cloud}")),
        )
        .unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let s = ImeSession::new_cin(
            config_path.clone(),
            DICT.into(),
            None,
            Arc::new(ChannelListener(Mutex::new(tx))),
        )
        .unwrap();
        s.set_app("com.x".into(), false);
        let wait = std::time::Duration::from_secs(10);
        let quiet = std::time::Duration::from_millis(500);
        let type_char = || {
            type_keys(&s, "a");
            s.handle_key(ImeKey::Space, false, false);
        };
        type_char();
        rx.recv_timeout(wait).unwrap();

        // 表載入失敗＋新黑名單：回報錯誤，但黑名單已生效，不再送 AI 請求。
        std::fs::write(
            &config,
            ai("cin_table = \"/nonexistent/x.cin\"\n[privacy]\nallow_cloud = true\napp_blocklist = [\"com.x\"]"),
        )
        .unwrap();
        assert!(matches!(
            s.reload_config(config_path.clone()),
            Err(HiImeError::Load(_))
        ));
        type_char();
        assert!(rx.recv_timeout(quiet).is_err());

        // 清空字根表＋關閉雲端：回報錯誤，但雲端 profile 已停用。
        std::fs::write(&config, ai("")).unwrap();
        assert!(matches!(
            s.reload_config(config_path),
            Err(HiImeError::Load(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
        type_char();
        assert!(rx.recv_timeout(quiet).is_err());
        // 舊表保留，打字照常。
        type_keys(&s, "a");
        assert_eq!(s.handle_key(ImeKey::Space, false, false).commit, "日");
    }

    #[test]
    fn ai_status_says_why_ai_is_off() {
        let dir = std::env::temp_dir().join(format!("hiime-ffi-status-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        let table = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/toy.cin");
        // profile 只綁注音，字根表 session 不使用 AI。
        std::fs::write(
            &config,
            format!(
                "cin_table = \"{table}\"\n[profiles.p]\nprovider = \"ollama\"\nmodel = \"m\"\n[ime]\nbopomofo = \"p\"\n"
            ),
        )
        .unwrap();
        let s = ImeSession::new_cin(
            config.display().to_string(),
            DICT.into(),
            None,
            Arc::new(NoopListener),
        )
        .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            s.ai_status(),
            "AI 未使用：輸入法與 App 都沒有綁定 AI profile"
        );
    }

    #[test]
    fn test_profile_reports_validation_and_connection_errors() {
        let mut p = default_profile_settings(Provider::Ollama);
        let Err(HiImeError::Settings(m)) = test_profile(p.clone()) else {
            panic!("空白模型應該被擋下");
        };
        assert!(m.contains("模型不可空白"), "{m}");
        // 名稱空白也能測；連不上服務時回傳連線錯誤，不會卡住。
        p.model = "m".into();
        p.endpoint = Some("http://127.0.0.1:9".into());
        let Err(HiImeError::Settings(m)) = test_profile(p) else {
            panic!("連不上應該回錯誤");
        };
        assert!(m.starts_with("連線失敗"), "{m}");
    }

    /// 模擬外殼的模型：回傳 Apple 模型常見的 ```json 包住的陣列。
    struct FakeAppleModel;

    #[async_trait::async_trait]
    impl HostLanguageModel for FakeAppleModel {
        async fn respond(
            &self,
            instructions: String,
            prompt: String,
            _temperature: f32,
            _max_tokens: u32,
        ) -> Result<String, HostModelError> {
            assert!(instructions.contains("關聯詞助手"));
            assert_eq!(prompt, format!("「{TEST_CONTEXT}」→"));
            Ok("```json\n[\"明天去公園\", \"公園\", \"吃飯。\", \"爬山\", \"看電影\"]\n```".into())
        }
    }

    /// 這個測試會註冊全域的外殼模型；本檔其他測試都不用 Apple profile，不受影響。
    #[test]
    fn test_profile_uses_registered_apple_model() {
        register_host_provider(Arc::new(FakeAppleModel));
        let p = default_profile_settings(Provider::Apple);
        assert!(p.model.is_empty());
        let r = test_profile(p).unwrap();
        assert_eq!(r.suggestions, ["公園", "吃飯", "爬山"]);
    }

    #[test]
    fn apple_profile_saves_without_model() {
        let dir = temp_dir("apple");
        let path = dir.join("config.toml").display().to_string();
        let mut s = load_settings(path.clone()).unwrap();
        let mut p = default_profile_settings(Provider::Apple);
        p.name = "mac".into();
        s.profiles.push(p);
        save_settings(path.clone(), s.clone()).unwrap();
        assert_eq!(load_settings(path).unwrap(), s);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn default_profile_settings_match_core_defaults() {
        let p = default_profile_settings(Provider::Claude);
        assert_eq!(p.provider, Provider::Claude);
        assert!(p.name.is_empty() && p.model.is_empty());
        assert_eq!((p.temperature, p.max_tokens, p.candidates), (0.3, 1024, 3));
        assert_eq!(
            (p.debounce_ms, p.timeout_ms, p.context_chars),
            (300, 5000, 300)
        );
        assert_eq!((p.endpoint, p.cloud, p.effort), (None, None, None));
        assert_eq!(
            default_profile_settings(Provider::Ollama).provider,
            Provider::Ollama
        );
    }

    /// 注音 reload：設定檔不存在不報錯；改成有 profile 的設定後 AI 立即生效（連不上服務，
    /// 但 listener 會收到結果）。
    #[test]
    fn reload_config_enables_ai_for_bopomofo() {
        let (tx, rx) = std::sync::mpsc::channel();
        let dir = temp_dir("reload-bpmf");
        let config = dir.join("config.toml");
        let config_path = config.display().to_string();
        let s = ImeSession::new_bopomofo(
            DICT.into(),
            config_path.clone(),
            Arc::new(ChannelListener(Mutex::new(tx))),
        )
        .unwrap();
        s.reload_config(config_path.clone()).unwrap();
        std::fs::write(
            &config,
            "[profiles.p]\nprovider = \"ollama\"\nendpoint = \"http://127.0.0.1:1\"\n\
             model = \"m\"\ndebounce_ms = 0\n[ime]\nbopomofo = \"p\"\n",
        )
        .unwrap();
        s.reload_config(config_path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        type_keys(&s, "su3cl3");
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        // 詞庫沒有重載，打字照常。
        s.reset();
        assert_eq!(type_keys(&s, "su3cl3").preedit, "你好");
    }

    #[test]
    fn expands_home() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(expand_home("~/a.cin"), format!("{home}/a.cin"));
        assert_eq!(expand_home("/x/a.cin"), "/x/a.cin");
    }

    #[test]
    fn buffered_and_correction_settings_round_trip() {
        let (dir, config) = two_tables("buffered-settings");
        let defaults = std::fs::read_to_string(&config).unwrap();
        let mut s = load_settings(config.clone()).unwrap();
        assert!(!s.cin_tables[0].buffered);
        assert_eq!(
            s.correction,
            CorrectionSettings {
                enabled: false,
                use_ai: true,
                auto_learned: true,
                auto_rules: Vec::new(),
            }
        );
        // 預設值存檔後不寫出。
        save_settings(config.clone(), s.clone()).unwrap();
        let written = std::fs::read_to_string(&config).unwrap();
        s.cin_tables[1].buffered = true;
        s.correction = CorrectionSettings {
            enabled: true,
            use_ai: false,
            auto_learned: true,
            auto_rules: vec!["我再家→我在家".into()],
        };
        assert!(s.suggest_after_backspace);
        s.suggest_after_backspace = false;
        s.inline_apps = vec![" x.term ".into(), "".into()];
        save_settings(config.clone(), s.clone()).unwrap();
        let back = load_settings(config.clone()).unwrap();
        s.inline_apps = vec!["x.term".into()];
        let core = Config::load(Path::new(&config)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!defaults.contains("buffered") && !written.contains("buffered"));
        assert!(!written.contains("correction"), "{written}");
        assert!(!written.contains("inline_apps"), "{written}");
        assert_eq!(back, s);
        assert!(core.cin_tables[1].buffered && !core.cin_tables[0].buffered);
        assert!(core.correction.enabled && !core.correction.use_ai);
        assert!(core.correction.auto_learned);
        assert!(!core.display.suggest_after_backspace);
        assert_eq!(core.correction.auto_rules, ["我再家→我在家"]);
    }

    #[test]
    fn check_auto_rules_reports_bad_lines() {
        let errors = check_auto_rules(vec!["我再家→我在家".into(), " ".into(), "再→在家".into()]);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("再→在家"), "{errors:?}");
    }

    #[test]
    fn reload_config_applies_buffered_table() {
        let (dir, config_path) = two_tables("reload-buffered");
        let s = ImeSession::new_cin(
            config_path.clone(),
            DICT.into(),
            None,
            Arc::new(NoopListener),
        )
        .unwrap();
        assert_eq!(first_char(&s), "日", "沒開整段組字：選字就送出");
        let mut settings = load_settings(config_path.clone()).unwrap();
        settings.cin_tables[0].buffered = true;
        save_settings(config_path.clone(), settings).unwrap();
        s.reload_config(config_path.clone()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        type_keys(&s, "a");
        let r = s.handle_key(ImeKey::Space, false, false);
        assert!(r.commit.is_empty());
        assert_eq!(r.preedit, "日");
        // 失焦收尾：送出組好的字，不送字根。
        type_keys(&s, "a");
        assert_eq!(s.flush_composition(), "日");
        assert!(!s.handle_key(ImeKey::Enter, false, false).consumed);
    }

    #[test]
    fn switch_cin_table_applies_buffered() {
        let (dir, config_path) = two_tables("switch-buffered");
        let mut settings = load_settings(config_path.clone()).unwrap();
        settings.cin_tables[1].buffered = true;
        save_settings(config_path.clone(), settings).unwrap();
        let s =
            ImeSession::new_cin(config_path, DICT.into(), None, Arc::new(NoopListener)).unwrap();
        s.switch_cin_table("b".into()).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        type_keys(&s, "a");
        assert_eq!(s.handle_key(ImeKey::Space, false, false).preedit, "月");
        assert_eq!(s.handle_key(ImeKey::Enter, false, false).commit, "月");
    }

    /// 關聯字詞一律建立；錯字修正的資料看開關，之後開啟時只補建它。讀不到詞庫不記住，下次再試。
    #[test]
    fn lexicon_always_has_assoc_and_correction_data_only_when_on() {
        let cache = Mutex::new(None);
        let words = Arc::new(Words::default());
        let mut config = Config::default();
        for bad in ["", "/nonexistent/dict.txt"] {
            assert!(lexicon_cached(&cache, &config, bad, None, &words).is_none());
            assert!(cache.lock().unwrap().is_none(), "讀不到不記住：{bad:?}");
        }
        let off = lexicon_cached(&cache, &config, DICT, None, &words).unwrap();
        assert!(off.assoc.contains("你好"));
        assert!(off.correction.is_none(), "沒開錯字修正");
        config.correction.enabled = true;
        let on = lexicon_cached(&cache, &config, DICT, None, &words).unwrap();
        assert!(on.correction.unwrap().phrases.contains("你好"));
        assert!(Arc::ptr_eq(&on.assoc, &off.assoc));
        // 又關掉：資料留著，但不給字根表當修正候選。
        config.correction.enabled = false;
        let off = lexicon_cached(&cache, &config, "", None, &words).unwrap();
        assert!(off.correction.is_none());
    }

    /// 詞語檔測試用的目錄：`dict/dict.txt`（台、尼、泥）與 `dict/words/` 的內建詞語、拒收清單、簡體字，
    /// 設定檔開啟錯字修正，使用者詞語檔是 `user`（`None` 表示不建立）。回傳（目錄, 設定檔, 詞庫）。
    fn words_fixture(test: &str, user: Option<&str>) -> (PathBuf, String, String) {
        let dir = temp_dir(test);
        std::fs::create_dir_all(dir.join("dict/words")).unwrap();
        std::fs::write(
            dir.join("dict/dict.txt"),
            "ㄊㄞˊ 台 -3.0\nㄋㄧˊ 尼 -3.5\nㄋㄧˊ 泥 -4.5\nㄏㄠˇ 好 -3.0\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("dict/words/tw-companies.txt"),
            "# 公司簡稱\n台泥\n",
        )
        .unwrap();
        std::fs::write(dir.join("dict/words/tw-phrases.txt"), "隨身碟\n").unwrap();
        std::fs::write(dir.join("dict/words/mainland-terms.txt"), "短信\n").unwrap();
        std::fs::write(dir.join("dict/words/simplified-chars.txt"), "软\n").unwrap();
        std::fs::write(dir.join("config.toml"), "[correction]\nenabled = true\n").unwrap();
        if let Some(user) = user {
            std::fs::write(dir.join("words.txt"), user).unwrap();
        }
        let config = dir.join("config.toml").display().to_string();
        let dict = dir.join("dict/dict.txt").display().to_string();
        (dir, config, dict)
    }

    /// AI 補充詞用詞語目錄的拒收清單過濾；清單改了，重新載入設定後用新的。
    #[test]
    fn ai_words_are_filtered_and_filter_follows_reload() {
        let (dir, config, dict) = words_fixture("ai-filter", None);
        let ai = "[profiles.p]\nprovider = \"ollama\"\nmodel = \"m\"\ndebounce_ms = 60000\n\
                  [ime]\nbopomofo = \"p\"\n";
        std::fs::write(&config, ai).unwrap();
        let s = ImeSession::new_bopomofo(dict, config.clone(), Arc::new(NoopListener)).unwrap();
        // 打一個字，直接放入 AI 結果（不等請求），回傳清單中 AI 的詞。
        let ai_words = || -> Vec<String> {
            s.reset();
            type_keys(&s, "w96");
            let mut session = s.lock();
            let generation = session.generation();
            let raw = ["软體", "短信", "便當"].map(String::from).to_vec();
            let r = session.on_suggestions(generation, Ok(raw)).unwrap();
            let ai = r.suggestions.into_iter().filter(|s| !s.local);
            ai.map(|s| s.text).collect()
        };
        let before = ai_words();
        std::fs::write(dir.join("dict/words/mainland-terms.txt"), "便當\n").unwrap();
        s.reload_config(config).unwrap();
        let after = ai_words();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(before, ["便當"]);
        assert_eq!(after, ["短信"]);
    }

    #[test]
    fn lexicon_is_rebuilt_with_words() {
        let (dir, config_path, dict) = words_fixture("lexicon-words", Some("台G\n"));
        let config = read_config(Path::new(&config_path)).unwrap();
        let cache = Mutex::new(None);
        let none = Arc::new(Words::default());
        let words = Arc::new(Words::read(&config_path, &config, &dict));
        let before = lexicon_cached(&cache, &config, &dict, None, &none).unwrap();
        let after = lexicon_cached(&cache, &config, &dict, None, &words).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let phrases = |l: &Lexicon| l.correction.as_ref().unwrap().phrases.clone();
        assert!(!phrases(&before).contains("台泥") && !before.assoc.contains("台泥"));
        assert!(phrases(&after).contains("台泥") && after.assoc.contains("台泥"));
        // 打不出來的使用者詞也認得。
        assert!(phrases(&after).contains("台G") && after.assoc.contains("台G"));
    }

    #[test]
    fn word_stats_counts_builtin_user_and_skipped() {
        let (dir, config, dict) = words_fixture("word-stats", Some("台泥\n好好\n短信\n软体\n"));
        let stats = word_stats(config, dict).unwrap();
        let path = dir.join("words.txt").display().to_string();
        std::fs::remove_dir_all(&dir).unwrap();
        let skipped = |word: &str, reason: &str| SkippedWord {
            word: word.into(),
            reason: reason.into(),
        };
        assert_eq!(
            stats,
            WordStats {
                builtin: 2,
                user: 2,
                skipped: 2,
                skipped_examples: vec![
                    skipped("短信", "大陸用語"),
                    skipped("软体", "含簡體字「软」")
                ],
                path,
            }
        );
    }

    #[test]
    fn word_stats_treats_missing_files_as_empty() {
        let stats = word_stats(
            "/nonexistent/hiime/config.toml".into(),
            "/nonexistent/hiime/dict.txt".into(),
        )
        .unwrap();
        assert_eq!((stats.builtin, stats.user, stats.skipped), (0, 0, 0));
    }

    #[test]
    fn import_words_appends_new_words_and_creates_file() {
        let (dir, config, dict) = words_fixture("import-words", None);
        let src = dir.join("src.txt");
        std::fs::write(&src, "台泥 ㄊㄞˊ-ㄋㄧˊ\n短信\n软件\n好好\n").unwrap();
        let src = src.display().to_string();
        let first = import_words(config.clone(), dict.clone(), src.clone()).unwrap();
        let created = std::fs::read_to_string(dir.join("words.txt")).unwrap();
        // 沒有換行結尾的使用者詞語檔：補上換行再附加。
        std::fs::write(dir.join("words.txt"), "好好").unwrap();
        let second = import_words(config.clone(), dict.clone(), src).unwrap();
        let appended = std::fs::read_to_string(dir.join("words.txt")).unwrap();
        let missing = import_words(config, dict, "/nonexistent/hiime/src.txt".into());
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((first.added, first.existing, first.skipped), (2, 0, 2));
        assert_eq!(first.skipped_examples[0].reason, "大陸用語");
        assert_eq!(created, "台泥 ㄊㄞˊ-ㄋㄧˊ\n好好\n");
        assert_eq!((second.added, second.existing), (1, 1));
        assert_eq!(appended, "好好\n台泥 ㄊㄞˊ-ㄋㄧˊ\n");
        assert!(matches!(missing, Err(HiImeError::Load(_))));
    }

    #[test]
    fn save_settings_keeps_words_section() {
        let dir = temp_dir("save-words");
        let path = dir.join("config.toml").display().to_string();
        std::fs::write(
            &path,
            "[words]\ninclude_builtin = false\nfile = \"my.txt\"\n",
        )
        .unwrap();
        let mut settings = load_settings(path.clone()).unwrap();
        assert!(!settings.words.include_builtin);
        save_settings(path.clone(), settings.clone()).unwrap();
        let kept = read_config(Path::new(&path)).unwrap().words;
        // 設定視窗只改開關，詞語檔路徑照原值帶回。
        settings.words.include_builtin = true;
        save_settings(path.clone(), settings).unwrap();
        let toggled = read_config(Path::new(&path)).unwrap().words;
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!kept.include_builtin);
        assert_eq!(kept.file, "my.txt");
        assert!(toggled.include_builtin);
        assert_eq!(toggled.file, "my.txt");
    }

    #[test]
    fn bopomofo_uses_words_and_reload_applies_changes() {
        let (dir, config, dict) = words_fixture("bopomofo-words", Some("尼好\n"));
        let s =
            ImeSession::new_bopomofo(dict.clone(), config.clone(), Arc::new(NoopListener)).unwrap();
        // ㄊㄞˊ ㄋㄧˊ 的候選（打完再按 ↓）。
        let candidates = || {
            type_keys(&s, "w96su6");
            let c = s.handle_key(ImeKey::Down, false, false).candidates;
            s.reset();
            c
        };
        // 內建詞語「台泥」只當候選，預設組句仍是「台尼」；使用者詞「尼好」參與組句。
        let composed = type_keys(&s, "w96su6").preedit;
        s.reset();
        let before = candidates();
        let ni_hao = type_keys(&s, "su6cl3").preedit;
        s.reset();
        // 關掉內建詞語、重新載入設定。詞庫重載失敗時維持舊的詞語，下次重新載入再試。
        std::fs::write(
            &config,
            "[correction]\nenabled = true\n[words]\ninclude_builtin = false\n",
        )
        .unwrap();
        let moved = format!("{dict}.moved");
        std::fs::rename(&dict, &moved).unwrap();
        s.reload_config(config.clone()).unwrap();
        let failed = candidates();
        std::fs::rename(&moved, &dict).unwrap();
        s.reload_config(config).unwrap();
        let after = candidates();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(composed, "台尼");
        assert!(before.contains(&"台泥".to_string()), "{before:?}");
        assert_eq!(ni_hao, "尼好");
        assert!(failed.contains(&"台泥".to_string()), "{failed:?}");
        assert!(!after.contains(&"台泥".to_string()), "{after:?}");
    }

    /// 字根表 session：錯字修正關閉也有關聯詞；詞語檔改了重新載入就用新的，換表後仍在。
    #[test]
    fn cin_suggestions_follow_words_reload_and_table_switch() {
        let (dir, config, dict) = words_fixture("cin-assoc", Some("日台\n"));
        for (id, ch) in [("a", "日"), ("b", "台")] {
            std::fs::write(
                dir.join(format!("{id}.cin")),
                format!(
                    "%keyname begin\na 甲\n%keyname end\n%chardef begin\na {ch}\n%chardef end\n"
                ),
            )
            .unwrap();
        }
        let table = |id: &str| {
            format!(
                "[[cin_tables]]\nid = \"{id}\"\nname = \"{id}\"\nfile = \"{}\"\n",
                dir.join(format!("{id}.cin")).display()
            )
        };
        std::fs::write(&config, table("a") + &table("b")).unwrap();
        let s = ImeSession::new_cin(config.clone(), dict, None, Arc::new(NoopListener)).unwrap();
        // 打一個字（選字就送出）後的關聯詞；清掉前文，免得和上一次接在一起。
        let list = || -> Vec<String> {
            s.clear_context();
            type_keys(&s, "a");
            let r = s.handle_key(ImeKey::Space, false, false);
            r.suggestions.into_iter().map(|s| s.text).collect()
        };
        let before = list();
        std::fs::write(dir.join("words.txt"), "日泥\n台好\n").unwrap();
        s.reload_config(config).unwrap();
        let after = list();
        s.switch_cin_table("b".into()).unwrap();
        let switched = list();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(before, ["台"]);
        assert_eq!(after, ["泥"]);
        assert_eq!(switched, ["好"]);
    }

    #[test]
    fn marks_are_converted_to_utf16() {
        let r = ImeResponse::from(SessionResponse {
            engine: hiime_core::engine::EngineResponse {
                preedit: "😀日木".into(),
                ..Default::default()
            },
            marks: vec![
                hiime_core::session::Mark {
                    start: 0,
                    len: 1,
                    to: "好".into(),
                    alt: None,
                    habit: false,
                },
                hiime_core::session::Mark {
                    start: 2,
                    len: 1,
                    to: "火".into(),
                    alt: Some(Box::new(hiime_core::session::Mark {
                        start: 0,
                        len: 1,
                        to: "你".into(),
                        alt: None,
                        habit: true,
                    })),
                    habit: false,
                },
            ],
            ..Default::default()
        });
        assert_eq!(
            r.marks,
            [
                ImeMark {
                    start_utf16: 0,
                    len_utf16: 2,
                    to: "好".into(),
                    habit: false,
                    alt_start_utf16: 0,
                    alt_len_utf16: 0,
                    alt_to: String::new(),
                    alt_habit: false,
                },
                ImeMark {
                    start_utf16: 3,
                    len_utf16: 1,
                    to: "火".into(),
                    habit: false,
                    alt_start_utf16: 0,
                    alt_len_utf16: 2,
                    alt_to: "你".into(),
                    alt_habit: true,
                },
            ]
        );
    }
}
