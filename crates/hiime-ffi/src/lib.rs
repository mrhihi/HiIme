//! HiIme 給 macOS 外殼（Swift）使用的 FFI 層，以 UniFFI（proc-macro）產生綁定。
//!
//! - 外殼每個輸入模式建立一個 [`ImeSession`]，所有 IMK controller 共用（詞庫只載入一次），
//!   每個按鍵呼叫 [`ImeSession::handle_key`]。
//! - AI 結果在 tokio 工作執行緒產生：先存進 session 內的暫存格，再呼叫外殼的
//!   [`SuggestionListener::suggestions_ready`]。外殼轉回主執行緒後呼叫 [`ImeSession::on_suggestions`]
//!   取出結果。工作執行緒不碰核心的 `Session`，也不需要把 AI 結果型別暴露給 Swift。
//! - Apple 內建模型由外殼實作 [`HostLanguageModel`]，啟動時以 [`register_host_provider`] 註冊。

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use hiime_core::ai::scheduler::OnResult;
use hiime_core::ai::{AiError, CompletionRequest, Suggestion, build_provider};
use hiime_core::config::{AiProfile, Config, LengthPref, Privacy, ProviderKind};
use hiime_core::engine::bopomofo::{BopomofoEngine, Dictionary};
use hiime_core::engine::cin::{CinEngine, CinTable};
use hiime_core::engine::{Engine, Key};
use hiime_core::session::{Modifiers, Session, SessionResponse};
use tokio::runtime::Runtime;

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
    /// 目前的建議，每個建議是尚未帶入的分段，第一段就是 Tab 會帶入的下一段；空表示隱藏建議浮窗。
    pub suggestions: Vec<Vec<String>>,
    /// 目前選中的建議索引。
    pub selected: u32,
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

/// 最新一次 AI 結果：`(generation, 結果)`。
type Latest = Arc<Mutex<Option<(u64, Result<Vec<Suggestion>, AiError>)>>>;

#[derive(uniffi::Object)]
pub struct ImeSession {
    /// 外殼只在主執行緒呼叫，Mutex 只是為了滿足 UniFFI 物件的 Send + Sync，實際上不會互相等待。
    session: Mutex<Session>,
    latest: Latest,
    /// 輸入法 id（`bopomofo` 或 `cin`），[`ImeSession::reload_config`] 依此決定要不要換表。
    ime: &'static str,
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
        let dict = Dictionary::load(Path::new(&dict_path))
            .map_err(|e| HiImeError::Load(format!("無法載入詞庫 {dict_path}：{e}")))?;
        let config = load_config(&config_path);
        Ok(Self::new(
            Box::new(BopomofoEngine::new(dict)),
            "bopomofo",
            config,
            listener,
        ))
    }

    /// 字根表輸入法：字根表路徑取自設定檔的 `cin_table`；沒有設定或無法載入時回傳錯誤，
    /// 外殼此時讓該模式不處理按鍵。
    #[uniffi::constructor]
    pub fn new_cin(
        config_path: String,
        listener: Arc<dyn SuggestionListener>,
    ) -> Result<Arc<Self>, HiImeError> {
        let config = load_config(&config_path);
        let table = load_cin_table(&config)?;
        Ok(Self::new(
            Box::new(CinEngine::new(table)),
            "cin",
            config,
            listener,
        ))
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

    /// 切換目前的 App（bundle id）與是否為安全輸入。
    pub fn set_app(&self, app: String, secure: bool) {
        self.lock().set_app(&app, secure);
    }

    /// 暫停或恢復 AI。
    pub fn set_ai_paused(&self, paused: bool) {
        self.lock().set_ai_paused(paused);
    }

    /// 清除上下文快取與目前的建議。
    pub fn clear_context(&self) {
        self.lock().clear_context();
    }

    /// 一行 AI 狀態給選單顯示：使用中的 profile 與最近一次結果，或沒有使用 AI 的原因。
    pub fn ai_status(&self) -> String {
        self.lock().ai_status()
    }

    /// 清除組字狀態與建議，不送出文字。
    pub fn reset(&self) {
        self.lock().reset();
    }

    /// 設定視窗存檔後呼叫：重新讀設定檔並立即套用（AI profile、隱私規則），同時清掉 Keychain
    /// key 快取，讓新的 API key 生效。設定檔不存在時視同預設（AI 停用）。
    ///
    /// - 注音：只換設定，不重載詞庫。
    /// - 字根表：依新的 `cin_table` 重新載入表。
    ///
    /// 錯誤處理：
    /// - 設定檔格式錯誤：回傳錯誤，什麼都不套用。
    /// - 字根表沒有指定或載入失敗：新設定（隱私規則、AI profile）照樣套用，避免黑名單等隱私設定
    ///   因表的問題而沒生效；字根表維持舊表並回傳錯誤。外殼收到錯誤時應丟掉這個字根表 session，
    ///   改為顯示缺表提示。
    pub fn reload_config(&self, config_path: String) -> Result<(), HiImeError> {
        let config = read_config(Path::new(&config_path))?;
        let table = (self.ime == "cin").then(|| load_cin_table(&config));
        hiime_core::ai::claude::clear_keychain_cache();
        let mut session = self.lock();
        session.set_config(config);
        if let Some(table) = table {
            session.set_engine(Box::new(CinEngine::new(table?)));
        }
        Ok(())
    }

    /// 取出最新的 AI 結果交給核心。結果過期或沒有可顯示的建議時回傳 `None`；否則回傳新狀態，
    /// 外殼只需更新建議浮窗（`consumed` 為 `false`，不要拿來處理按鍵）。
    pub fn on_suggestions(&self) -> Option<ImeResponse> {
        let (generation, result) = self.latest.lock().unwrap().take()?;
        let r = self.lock().on_suggestions(generation, result)?;
        Some(r.into())
    }
}

impl ImeSession {
    fn new(
        engine: Box<dyn Engine>,
        ime: &'static str,
        config: Config,
        listener: Arc<dyn SuggestionListener>,
    ) -> Arc<Self> {
        let latest: Latest = Arc::default();
        let slot = latest.clone();
        let on_result: OnResult = Arc::new(move |generation, result| {
            *slot.lock().unwrap() = Some((generation, result));
            listener.suggestions_ready();
        });
        let handle = runtime().handle().clone();
        let session = Session::new(engine, ime, config, Some((handle, on_result)));
        Arc::new(Self {
            session: Mutex::new(session),
            latest,
            ime,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Session> {
        self.session.lock().unwrap()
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

/// 讀設定檔；不存在或格式錯誤時用預設值（不使用 AI），格式錯誤印到 stderr。
fn load_config(path: &str) -> Config {
    read_config(Path::new(path)).unwrap_or_else(|e| {
        eprintln!("HiIme：{e}，AI 停用");
        Config::default()
    })
}

/// 讀設定檔；不存在時回傳預設值，無法讀取或格式錯誤時回傳錯誤。
fn read_config(path: &Path) -> Result<Config, HiImeError> {
    if !path.exists() {
        return Ok(Config::default());
    }
    Config::load(path)
        .map_err(|e| HiImeError::Settings(format!("設定檔 {} 有誤：{e}", path.display())))
}

/// 載入設定指定的字根表。
fn load_cin_table(config: &Config) -> Result<CinTable, HiImeError> {
    let path = config
        .cin_table
        .as_deref()
        .ok_or_else(|| HiImeError::Load("設定檔沒有指定字根表（cin_table）".into()))?;
    read_cin_table(path)
}

/// 載入字根表（支援 `~/` 開頭）。
fn read_cin_table(path: &str) -> Result<CinTable, HiImeError> {
    let path = expand_home(path);
    CinTable::load(Path::new(&path))
        .map_err(|e| HiImeError::Load(format!("無法載入字根表 {path}：{e}")))
}

/// 檢查字根表能否載入（設定視窗選檔後用）；成功時回傳 `%chardef` 的條目數（同碼多字各算一筆）。
#[uniffi::export]
pub fn check_cin_table(path: String) -> Result<u64, HiImeError> {
    Ok(read_cin_table(&path)?.entry_count() as u64)
}

// ---- 設定視窗用的設定讀寫 ----

/// 整份設定，欄位對應核心的 [`Config`]。表格（profile、綁定）改成依名稱排序的清單。
/// 選填的文字欄位給空白字串視同未設定。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct Settings {
    /// `.cin` 字根表路徑（可用 `~/` 開頭）。
    pub cin_table: Option<String>,
    pub privacy: PrivacySettings,
    pub profiles: Vec<ProfileSettings>,
    /// 輸入法 id（`bopomofo`、`cin`）→ profile 名稱。
    pub ime: Vec<AppBinding>,
    /// App bundle id → profile 名稱，優先於輸入法綁定。
    pub apps: Vec<AppBinding>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PrivacySettings {
    pub context_ttl_secs: u64,
    pub context_max_chars: u64,
    pub app_blocklist: Vec<String>,
    pub allow_cloud: bool,
    pub cloud_disabled_apps: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ProfileSettings {
    pub name: String,
    pub provider: Provider,
    pub endpoint: Option<String>,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub candidates: u32,
    pub length: Length,
    pub debounce_ms: u64,
    pub timeout_ms: u64,
    /// `None`：沒寫（Claude 一律雲端，Ollama 與 Apple 視為本機）。
    pub cloud: Option<bool>,
    pub api_key_env: Option<String>,
    /// Keychain 一般密碼項目的服務名稱（帳號固定 `hiime`）。
    pub api_key_keychain: Option<String>,
    pub effort: Option<String>,
    pub min_confidence: f32,
}

/// 綁定：`key` 是輸入法 id 或 App bundle id。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct AppBinding {
    pub key: String,
    pub profile: String,
}

#[derive(Debug, Clone, Copy, PartialEq, uniffi::Enum)]
pub enum Provider {
    Ollama,
    Claude,
    /// Apple 內建模型；`model`、`endpoint`、API key、`effort` 都不使用。
    Apple,
}

#[derive(Debug, Clone, Copy, PartialEq, uniffi::Enum)]
pub enum Length {
    Short,
    Balanced,
    Long,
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

/// 驗證後寫回設定檔（原檔的註解不保留）。
#[uniffi::export]
pub fn save_settings(path: String, settings: Settings) -> Result<(), HiImeError> {
    let config = Config::try_from(settings).map_err(HiImeError::Settings)?;
    config
        .save(Path::new(&path))
        .map_err(|e| HiImeError::Settings(format!("無法寫入設定檔 {path}：{e}")))
}

impl From<Config> for Settings {
    fn from(c: Config) -> Self {
        let bindings = |m: std::collections::BTreeMap<String, String>| {
            m.into_iter()
                .map(|(key, profile)| AppBinding { key, profile })
                .collect()
        };
        Self {
            cin_table: c.cin_table,
            privacy: PrivacySettings {
                context_ttl_secs: c.privacy.context_ttl_secs,
                context_max_chars: c.privacy.context_max_chars as u64,
                app_blocklist: c.privacy.app_blocklist,
                allow_cloud: c.privacy.allow_cloud,
                cloud_disabled_apps: c.privacy.cloud_disabled_apps,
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
                    length: match p.length {
                        LengthPref::Short => Length::Short,
                        LengthPref::Balanced => Length::Balanced,
                        LengthPref::Long => Length::Long,
                    },
                    debounce_ms: p.debounce_ms,
                    timeout_ms: p.timeout_ms,
                    cloud: p.cloud,
                    api_key_env: p.api_key_env,
                    api_key_keychain: p.api_key_keychain,
                    effort: p.effort,
                    min_confidence: p.min_confidence,
                })
                .collect(),
            ime: bindings(c.ime),
            apps: bindings(c.apps),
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
        let ime = bindings(s.ime, "輸入法")?;
        let apps = bindings(s.apps, "App")?;
        Ok(Config {
            cin_table: non_blank(s.cin_table),
            privacy: Privacy {
                context_ttl_secs: s.privacy.context_ttl_secs,
                context_max_chars: s.privacy.context_max_chars as usize,
                app_blocklist: s.privacy.app_blocklist,
                allow_cloud: s.privacy.allow_cloud,
                cloud_disabled_apps: s.privacy.cloud_disabled_apps,
            },
            profiles,
            ime,
            apps,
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
    if !p.temperature.is_finite() || !p.min_confidence.is_finite() {
        return Err(format!("AI profile「{name}」的數值無效"));
    }
    if p.candidates == 0 {
        return Err(format!("AI profile「{name}」的候選數至少要 1"));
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
        length: match p.length {
            Length::Short => LengthPref::Short,
            Length::Balanced => LengthPref::Balanced,
            Length::Long => LengthPref::Long,
        },
        debounce_ms: p.debounce_ms,
        timeout_ms: p.timeout_ms,
        cloud: p.cloud,
        api_key_env: non_blank(p.api_key_env),
        api_key_keychain: non_blank(p.api_key_keychain),
        effort: non_blank(p.effort),
        min_confidence: p.min_confidence,
    };
    Ok((name, profile))
}

/// 設定視窗「測試」按鈕送出的範例句子（固定文字，不含使用者打過的內容）。
const TEST_CONTEXT: &str = "今天天氣很好，我們";

/// 測試結果：模型給的續寫（未排序、未去重）與實際耗時。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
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
        context: TEST_CONTEXT.into(),
        preedit: String::new(),
        n: profile.candidates,
        length: profile.length,
    };
    let start = std::time::Instant::now();
    let result = runtime().block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(60), provider.complete(req)).await
    });
    let millis = start.elapsed().as_millis() as u64;
    let suggestions = result
        .unwrap_or(Err(AiError::Timeout))
        .map_err(|e| match e {
            AiError::Timeout => HiImeError::Settings("等了 60 秒仍沒有回應".into()),
            e => HiImeError::Settings(e.to_string()),
        })?;
    Ok(ProfileTest {
        suggestions: suggestions.into_iter().map(|s| s.text).collect(),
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
        Self {
            consumed: r.engine.consumed,
            cursor_utf16: utf16_cursor(&r.engine.preedit, r.engine.cursor),
            commit: r.engine.commit,
            preedit: r.engine.preedit,
            candidates: r.engine.candidates,
            suggestions: r.suggestions,
            selected: r.selected as u32,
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
        // 沒有設定檔：AI 停用，不會有建議。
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
        s.handle_key(ImeKey::Enter, false, false);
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
        let r = ImeSession::new_cin("/nonexistent/config.toml".into(), Arc::new(NoopListener));
        assert!(matches!(r, Err(HiImeError::Load(_))));
    }

    #[test]
    fn cin_loads_table_from_config() {
        let dir = std::env::temp_dir().join(format!("hiime-ffi-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        let table = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/toy.cin");
        std::fs::write(&config, format!("cin_table = \"{table}\"\n")).unwrap();
        let s = ImeSession::new_cin(config.display().to_string(), Arc::new(NoopListener)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        type_keys(&s, "a");
        let r = s.handle_key(ImeKey::Space, false, false);
        assert_eq!(r.commit, "日");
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

    #[test]
    fn save_settings_blank_optional_text_is_none() {
        let dir = temp_dir("blank");
        let path = dir.join("config.toml").display().to_string();
        let mut s = load_settings(EXAMPLE.into()).unwrap();
        s.cin_table = Some(" ".into());
        s.profiles[0].endpoint = Some(String::new());
        s.profiles[0].effort = Some("".into());
        save_settings(path.clone(), s).unwrap();
        let back = load_settings(path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(back.cin_table, None);
        assert_eq!(back.profiles[0].endpoint, None);
        assert_eq!(back.profiles[0].effort, None);
    }

    #[test]
    fn save_settings_rejects_invalid() {
        let dir = temp_dir("invalid");
        let path = dir.join("config.toml").display().to_string();
        let base = load_settings(EXAMPLE.into()).unwrap();
        type Mutate = fn(&mut Settings);
        let cases: Vec<(&str, Mutate)> = vec![
            ("名稱不可空白", |s| s.profiles[0].name = " ".into()),
            ("重複", |s| {
                s.profiles[1].name = s.profiles[0].name.clone()
            }),
            ("模型不可空白", |s| s.profiles[0].model = " ".into()),
            ("候選數", |s| s.profiles[0].candidates = 0),
            ("數值無效", |s| s.profiles[0].temperature = f32::NAN),
            ("不存在", |s| s.ime[0].profile = "nope".into()),
            ("不存在", |s| s.apps[0].profile = "nope".into()),
            ("不可空白", |s| s.apps[0].key = "".into()),
            ("重複綁定", |s| {
                let dup = s.ime[0].clone();
                s.ime.push(dup);
            }),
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
        let dir = temp_dir("reload-cin");
        let config = dir.join("config.toml");
        let config_path = config.display().to_string();
        std::fs::write(&config, format!("cin_table = \"{TOY}\"\n")).unwrap();
        let s = ImeSession::new_cin(config_path.clone(), Arc::new(NoopListener)).unwrap();
        type_keys(&s, "a");
        assert_eq!(s.handle_key(ImeKey::Space, false, false).commit, "日");

        let other = dir.join("other.cin");
        std::fs::write(
            &other,
            "%keyname begin\na 甲\n%keyname end\n%chardef begin\na 月\n%chardef end\n",
        )
        .unwrap();
        std::fs::write(&config, format!("cin_table = \"{}\"\n", other.display())).unwrap();
        s.reload_config(config_path.clone()).unwrap();
        type_keys(&s, "a");
        assert_eq!(s.handle_key(ImeKey::Space, false, false).commit, "月");

        // 新表載入失敗：回報錯誤，保留舊表。
        std::fs::write(&config, "cin_table = \"/nonexistent/x.cin\"\n").unwrap();
        assert!(matches!(
            s.reload_config(config_path.clone()),
            Err(HiImeError::Load(_))
        ));
        // 設定檔格式錯誤：回報錯誤，保留舊狀態。
        std::fs::write(&config, "cin_table = \n").unwrap();
        assert!(matches!(
            s.reload_config(config_path),
            Err(HiImeError::Settings(_))
        ));
        std::fs::remove_dir_all(&dir).unwrap();
        type_keys(&s, "a");
        assert_eq!(s.handle_key(ImeKey::Space, false, false).commit, "月");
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
        let s = ImeSession::new_cin(config.display().to_string(), Arc::new(NoopListener)).unwrap();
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
            assert!(instructions.contains("續寫助手"));
            assert!(prompt.ends_with(TEST_CONTEXT));
            Ok("```json\n[\"我們去公園\", \"出去玩\"]\n```".into())
        }
    }

    /// 這個測試會註冊全域的外殼模型；本檔其他測試都不用 Apple profile，不受影響。
    #[test]
    fn test_profile_uses_registered_apple_model() {
        register_host_provider(Arc::new(FakeAppleModel));
        let p = default_profile_settings(Provider::Apple);
        assert!(p.model.is_empty());
        let r = test_profile(p).unwrap();
        assert_eq!(r.suggestions, ["去公園", "出去玩"]);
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
        assert_eq!(
            (p.temperature, p.max_tokens, p.candidates, p.length),
            (0.3, 1024, 3, Length::Balanced)
        );
        assert_eq!(
            (p.debounce_ms, p.timeout_ms, p.min_confidence),
            (300, 5000, 0.3)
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
        s.handle_key(ImeKey::Enter, false, false);
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        // 詞庫沒有重載，打字照常。
        assert_eq!(type_keys(&s, "su3cl3").preedit, "你好");
    }

    #[test]
    fn expands_home() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(expand_home("~/a.cin"), format!("{home}/a.cin"));
        assert_eq!(expand_home("/x/a.cin"), "/x/a.cin");
    }
}
