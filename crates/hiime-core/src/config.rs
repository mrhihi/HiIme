//! 設定檔（TOML）：AI profile、輸入法與 App 的 profile 綁定、隱私規則。
//!
//! 範例見 repo 根目錄的 `config.example.toml`。API key 不寫在設定檔裡，profile 只寫要從
//! macOS Keychain（`api_key_keychain`）或哪個環境變數（`api_key_env`）取得。
//!
//! [`Config::save`] 寫回時，`None` 欄位不輸出；原檔的註解不保留。表格依名稱排序（`BTreeMap`），
//! 每次寫出的順序固定；字根表清單（`[[cin_tables]]`）照使用者排列的順序保留。

use std::collections::BTreeMap;
use std::path::Path;

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize, Serializer};

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// 舊格式的單一字根表路徑：仍可讀入（`deny_unknown_fields` 下不收會讓舊設定檔讀不進來），
    /// 但不再寫出。轉成 [`Config::cin_tables`] 的遷移由 FFI 層讀設定時處理（名稱要讀表取 `%cname`）。
    #[serde(default, skip_serializing)]
    pub cin_table: Option<String>,
    /// 字根表清單，順序就是選單與循環切換的順序；空的時候字根表模式不啟用。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cin_tables: Vec<CinTableEntry>,
    #[serde(default)]
    pub privacy: Privacy,
    /// profile 名稱 → 設定。
    #[serde(default)]
    pub profiles: BTreeMap<String, AiProfile>,
    /// 輸入法 id（例如 `bopomofo`、`cin`）→ profile 名稱。
    #[serde(default)]
    pub ime: BTreeMap<String, String>,
    /// App 識別（macOS bundle id 等）→ profile 名稱，優先於輸入法綁定。
    #[serde(default)]
    pub apps: BTreeMap<String, String>,
    /// 組字區錯字修正；預設值不寫出。
    #[serde(default, skip_serializing_if = "Correction::is_default")]
    pub correction: Correction,
    /// 顯示方式；預設值不寫出。
    #[serde(default, skip_serializing_if = "Display::is_default")]
    pub display: Display,
    /// 詞語檔；預設值不寫出。
    #[serde(default, skip_serializing_if = "Words::is_default")]
    pub words: Words,
}

/// 詞語檔（見 [`crate::words`]）。
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Words {
    /// 是否使用隨 app 附的內建詞語（公司簡稱、台灣用語）。預設開啟。
    pub include_builtin: bool,
    /// 使用者詞語檔：相對路徑相對於設定檔所在目錄，也接受絕對路徑或 `~/` 開頭。不存在時當空的。
    pub file: String,
}

impl Default for Words {
    fn default() -> Self {
        Self {
            include_builtin: true,
            file: "words.txt".into(),
        }
    }
}

impl Words {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// 顯示方式。
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Display {
    /// 這些 App（bundle id）在游標不在最後時，於組字文字的游標處放「|」：
    /// 終端機不畫組字文字的樣式，也不畫組字中的游標。
    pub inline_apps: Vec<String>,
    /// 組字中按 Backspace、組字區還有內容時，是否照常列出關聯字詞；關閉時按 Backspace 就收起。
    /// 組字區空了一律不列。
    pub suggest_after_backspace: bool,
}

impl Default for Display {
    fn default() -> Self {
        Self {
            inline_apps: [
                "com.apple.Terminal",
                "com.mitchellh.ghostty",
                "com.googlecode.iterm2",
                "net.kovidgoyal.kitty",
                "org.alacritty",
                "com.github.wez.wezterm",
                "dev.warp.Warp-Stable",
                "net.mrhihi.highostty",
            ]
            .map(String::from)
            .to_vec(),
            suggest_after_backspace: true,
        }
    }
}

impl Display {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// 一張字根表。
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CinTableEntry {
    /// 穩定的 id（ASCII），AI 綁定用 `[ime]` 的 `cin:<id>`。
    pub id: String,
    /// 顯示名稱。
    pub name: String,
    /// `.cin` 檔案：相對路徑相對於設定檔所在目錄下的 `tables/`，也接受絕對路徑或 `~/` 開頭。
    pub file: String,
    /// 整段組字：選好的字先留在組字區，按 Enter 才送出。預設關閉（`false` 不寫出）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub buffered: bool,
}

/// 組字區錯字修正（同音字、近音字、同碼字、差一個字根的字），見 [`crate::correct`]。
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Correction {
    /// 是否啟用。預設關閉。
    pub enabled: bool,
    /// 是否也用 AI 判斷；需要輸入法有綁定（可用的）AI profile，沒有時只用本機規則。
    pub use_ai: bool,
    /// 學到的常修正詞組套用夠多次又沒被拒絕過時，不用按 Tab 直接改。預設開啟（`enabled` 開啟時才有作用）。
    pub auto_learned: bool,
    /// 自己定義的自動改字，一行一組「錯的→對的」（兩邊等長，見 [`crate::correct::AutoRule`]）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub auto_rules: Vec<String>,
}

impl Default for Correction {
    fn default() -> Self {
        Self {
            enabled: false,
            use_ai: true,
            auto_learned: true,
            auto_rules: Vec::new(),
        }
    }
}

impl Correction {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Privacy {
    /// 上下文快取保留秒數。
    pub context_ttl_secs: u64,
    /// 每個 App 的快取最多保留幾個字元，超過就丟掉最舊的紀錄。
    pub context_max_chars: usize,
    /// 這些 App 不記錄上下文也不觸發 AI。
    pub app_blocklist: Vec<String>,
    /// 是否允許雲端 profile。預設關閉，要明確開啟。
    pub allow_cloud: bool,
    /// 即使允許雲端，這些 App 仍不可用雲端 profile。
    pub cloud_disabled_apps: Vec<String>,
    /// 是否從點選的關聯詞與自行輸入的內容學習。關閉時不刪資料，只停止記錄與使用。
    pub learning: bool,
    /// 雲端 profile 的 prompt 是否也附上學習紀錄當範例。預設關閉，要明確開啟。
    pub learning_to_cloud: bool,
    /// 學習紀錄最多保留幾筆，超過就丟掉最少用、最久沒用的。
    pub learning_max_entries: usize,
    /// 學習紀錄多久沒用就丟掉（天）。
    pub learning_retention_days: u64,
}

impl Default for Privacy {
    fn default() -> Self {
        Self {
            context_ttl_secs: 30 * 60,
            context_max_chars: 2000,
            app_blocklist: Vec::new(),
            allow_cloud: false,
            cloud_disabled_apps: Vec::new(),
            learning: true,
            learning_to_cloud: false,
            learning_max_entries: 2000,
            learning_retention_days: 90,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderKind {
    Ollama,
    Claude,
    /// Apple 內建模型（裝置上），由 macOS 外殼提供，見 [`crate::ai::apple`]。
    Apple,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AiProfile {
    pub provider: ProviderKind,
    /// 服務位址；省略時用各 provider 的預設值。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// 模型名稱；Apple 內建模型不使用，可以省略（空字串不寫出）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Ollama 與 Apple 使用；Claude API（2026-10-21 版）不接受 temperature。
    #[serde(default = "default_temperature", serialize_with = "short_f32")]
    pub temperature: f32,
    /// 模型輸出上限（token）。
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    /// AI 最多補充幾個關聯詞（接在本機的關聯詞後面）。
    #[serde(default = "default_candidates")]
    pub candidates: usize,
    /// 停止打字多久後才送出請求。
    #[serde(default = "default_debounce_ms")]
    pub debounce_ms: u64,
    /// 請求逾時，超過就丟棄結果。
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// 設為 `true` 可把 profile 標成雲端（例如 Ollama 指向遠端主機）。Claude 一律是雲端，
    /// 設 `false` 也不會變成本機，避免繞過 `allow_cloud`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud: Option<bool>,
    /// 取 API key 的環境變數名稱（Claude 用）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// 取 API key 的 macOS Keychain 一般密碼項目的服務名稱（帳號固定為 `hiime`）；
    /// 設定時優先於 `api_key_env`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_keychain: Option<String>,
    /// Claude 的 `output_config.effort`（例如 `low` 以降低延遲）；省略則不送。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// 送給模型的上下文最多幾個字（前文加目前這段）。
    #[serde(default = "default_context_chars")]
    pub context_chars: usize,
    /// 舊版整句續寫的設定：仍可讀入（`deny_unknown_fields` 下不收會讓舊設定檔讀不進來），但值忽略、
    /// 不再寫出。
    #[serde(default, skip_serializing)]
    pub length: IgnoredAny,
    #[serde(default, skip_serializing)]
    pub min_confidence: IgnoredAny,
}

fn default_temperature() -> f32 {
    0.3
}
fn default_max_tokens() -> u32 {
    1024
}
fn default_candidates() -> usize {
    3
}
fn default_debounce_ms() -> u64 {
    300
}
fn default_timeout_ms() -> u64 {
    5000
}
/// [`AiProfile::context_chars`] 的預設值；沒有 AI profile 時（只有本機關聯詞）也用它。
pub const DEFAULT_CONTEXT_CHARS: usize = 300;
fn default_context_chars() -> usize {
    DEFAULT_CONTEXT_CHARS
}

/// f32 直接寫出會先轉成 f64，`0.3` 變成 `0.30000001192092896`。改用 f32 的最短十進位表示，
/// 讓使用者手改設定檔時看到的是原本的數字。
fn short_f32<S: Serializer>(v: &f32, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_f64(v.to_string().parse().unwrap_or(f64::from(*v)))
}

impl AiProfile {
    pub fn is_cloud(&self) -> bool {
        self.provider == ProviderKind::Claude || self.cloud == Some(true)
    }
}

/// 為什麼這次不使用 AI。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Disabled {
    /// App 在黑名單。
    Blocklisted,
    /// 輸入法和 App 都沒有綁定 profile。
    NoProfile,
    /// 綁定的 profile 名稱不存在。
    UnknownProfile(String),
    /// 雲端 profile，但隱私設定沒開雲端或這個 App 關閉雲端。
    CloudNotAllowed(String),
}

impl std::fmt::Display for Disabled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Disabled::Blocklisted => write!(f, "App 在黑名單"),
            Disabled::NoProfile => write!(f, "輸入法與 App 都沒有綁定 AI profile"),
            Disabled::UnknownProfile(p) => write!(f, "找不到 AI profile「{p}」"),
            Disabled::CloudNotAllowed(p) => write!(
                f,
                "profile「{p}」是雲端，但隱私設定未允許雲端（privacy.allow_cloud）或此 App 已關閉雲端"
            ),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|e| e.to_string())
    }

    /// 寫回設定檔：先寫到同目錄的暫存檔再改名，寫到一半中斷也不會留下壞檔；必要時建立目錄。
    /// 寫出前先用 [`Config::parse`] 讀一次，確保寫出的檔案讀得回來。
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        Self::parse(&text).map_err(|e| format!("寫出的設定無法讀回：{e}"))?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }

    /// 依（輸入法, App）決定要用的 profile：黑名單 → App 覆寫 → 輸入法綁定 → 雲端檢查。
    /// 字根表的輸入法 id 是 `cin:<id>`，沒有個別綁定時改用 `cin` 的綁定。
    /// App 覆寫的雲端 profile 不可用時直接停用，不退回輸入法綁定（避免使用者以為在用雲端）。
    pub fn resolve(&self, ime: &str, app: &str) -> Result<(&str, &AiProfile), Disabled> {
        if self.privacy.app_blocklist.iter().any(|a| a == app) {
            return Err(Disabled::Blocklisted);
        }
        let name = self
            .apps
            .get(app)
            .or_else(|| self.ime.get(ime))
            .or_else(|| ime.strip_prefix("cin:").and_then(|_| self.ime.get("cin")))
            .ok_or(Disabled::NoProfile)?;
        let profile = self
            .profiles
            .get(name)
            .ok_or_else(|| Disabled::UnknownProfile(name.clone()))?;
        if profile.is_cloud()
            && (!self.privacy.allow_cloud
                || self.privacy.cloud_disabled_apps.iter().any(|a| a == app))
        {
            return Err(Disabled::CloudNotAllowed(name.clone()));
        }
        Ok((name, profile))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
[privacy]
context_ttl_secs = 600
app_blocklist = ["com.agilebits.onepassword7"]
allow_cloud = true
cloud_disabled_apps = ["com.example.secret"]

[profiles.local]
provider = "ollama"
model = "qwen2.5:3b"

[profiles.cloud]
provider = "claude"
model = "claude-opus-5-5"
api_key_env = "ANTHROPIC_API_KEY"
candidates = 5

[ime]
bopomofo = "local"
cin = "missing"

[apps]
"com.tinyspeck.slackmacgap" = "cloud"
"com.example.secret" = "cloud"
"#;

    #[test]
    fn parses_with_defaults() {
        let c = Config::parse(SAMPLE).unwrap();
        assert_eq!(c.privacy.context_ttl_secs, 600);
        assert_eq!(c.privacy.context_max_chars, 2000);
        let local = &c.profiles["local"];
        assert_eq!(local.provider, ProviderKind::Ollama);
        assert_eq!(local.candidates, 3);
        assert_eq!(local.debounce_ms, 300);
        assert!(!local.is_cloud());
        let cloud = &c.profiles["cloud"];
        assert!(cloud.is_cloud());
        assert_eq!(cloud.candidates, 5);
    }

    #[test]
    fn empty_config_has_safe_defaults() {
        let c = Config::parse("").unwrap();
        assert!(!c.privacy.allow_cloud);
        assert_eq!(c.privacy.context_ttl_secs, 1800);
        assert!(c.privacy.learning);
        assert!(!c.privacy.learning_to_cloud);
        assert_eq!(c.privacy.learning_max_entries, 2000);
        assert_eq!(c.privacy.learning_retention_days, 90);
        assert_eq!(c.resolve("bopomofo", "x").err(), Some(Disabled::NoProfile));
    }

    #[test]
    fn parses_cin_table_and_keychain() {
        let c = Config::parse(
            "cin_table = \"/tmp/x.cin\"\n[profiles.c]\nprovider = \"claude\"\nmodel = \"m\"\napi_key_keychain = \"HiIme Claude\"\n",
        )
        .unwrap();
        assert_eq!(c.cin_table.as_deref(), Some("/tmp/x.cin"));
        assert_eq!(
            c.profiles["c"].api_key_keychain.as_deref(),
            Some("HiIme Claude")
        );
        assert!(Config::parse("").unwrap().cin_table.is_none());
    }

    #[test]
    fn legacy_cin_table_is_read_but_not_written() {
        let c = Config::parse("cin_table = \"~/x.cin\"\n").unwrap();
        assert_eq!(c.cin_table.as_deref(), Some("~/x.cin"));
        let (back, text) = save_and_load(&c, "legacy");
        assert!(!text.contains("cin_table"), "{text}");
        assert_eq!(back.cin_table, None);
    }

    /// 舊版整句續寫的 `length`、`min_confidence`：什麼值都讀得進來，忽略而且不再寫出。
    #[test]
    fn legacy_length_and_min_confidence_are_read_but_not_written() {
        let profile = "[profiles.p]\nprovider = \"apple\"\ncandidates = 4\n";
        let old = format!("{profile}length = \"long\"\nmin_confidence = 0.55\n");
        let c = Config::parse(&old).unwrap();
        assert_eq!(c, Config::parse(profile).unwrap());
        assert_eq!(c.profiles["p"].candidates, 4);
        let (back, text) = save_and_load(&c, "legacy-length");
        assert_eq!(back, c);
        assert!(
            !text.contains("length") && !text.contains("min_confidence"),
            "{text}"
        );
    }

    #[test]
    fn cin_table_binding_falls_back_to_cin() {
        let c = Config::parse(
            r#"
[profiles.a]
provider = "ollama"
model = "m"
[profiles.b]
provider = "ollama"
model = "m"
[ime]
cin = "a"
"cin:x" = "b"
"#,
        )
        .unwrap();
        assert_eq!(c.resolve("cin:x", "app").unwrap().0, "b");
        assert_eq!(c.resolve("cin:y", "app").unwrap().0, "a");
        // 只有字根表才退回 cin。
        assert_eq!(c.resolve("other:y", "app").err(), Some(Disabled::NoProfile));
    }

    #[test]
    fn example_config_parses() {
        Config::parse(include_str!("../../../config.example.toml")).unwrap();
    }

    /// 存到測試專用的暫存目錄再讀回。
    fn save_and_load(c: &Config, test: &str) -> (Config, String) {
        let dir = std::env::temp_dir().join(format!("hiime-config-{test}-{}", std::process::id()));
        let path = dir.join("sub/config.toml");
        c.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let back = Config::load(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        (back, text)
    }

    #[test]
    fn example_config_round_trips() {
        let c = Config::parse(include_str!("../../../config.example.toml")).unwrap();
        let (back, text) = save_and_load(&c, "example");
        assert_eq!(back, c);
        // f32 寫出最短表示，不是 0.30000001192092896。
        assert!(text.contains("temperature = 0.3\n"), "{text}");
    }

    #[test]
    fn all_fields_round_trip() {
        let c = Config::parse(
            r#"
[[cin_tables]]
id = "z"
name = "最後的表"
file = "z.cin"
[[cin_tables]]
id = "a"
name = "行列 30"
file = "~/a b.cin"
buffered = true
[correction]
enabled = true
use_ai = false
[words]
include_builtin = false
file = "~/詞語.txt"
[privacy]
context_ttl_secs = 60
context_max_chars = 10
app_blocklist = ["a.b"]
allow_cloud = true
cloud_disabled_apps = ["c.d"]
learning = false
learning_to_cloud = true
learning_max_entries = 5
learning_retention_days = 7
[profiles."名稱 有空白"]
provider = "ollama"
endpoint = "http://h:1"
model = "m"
temperature = 0.7
max_tokens = 5
candidates = 2
debounce_ms = 1
timeout_ms = 2
cloud = false
api_key_env = "E"
api_key_keychain = "K"
effort = "high"
context_chars = 120
[ime]
bopomofo = "名稱 有空白"
"cin:a" = "名稱 有空白"
[apps]
"com.x.y" = "名稱 有空白"
"#,
        )
        .unwrap();
        // 字根表照寫的順序保留，不排序。
        let ids: Vec<_> = c.cin_tables.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["z", "a"]);
        assert_eq!(save_and_load(&c, "all").0, c);
    }

    #[test]
    fn none_fields_are_not_written() {
        let c = Config::parse("[profiles.p]\nprovider = \"ollama\"\nmodel = \"m\"\n").unwrap();
        let (back, text) = save_and_load(&c, "none");
        assert_eq!(back, c);
        for key in [
            "include_builtin",
            "cin_tables",
            "endpoint",
            "cloud",
            "api_key_env",
            "api_key_keychain",
            "effort",
        ] {
            let written = text.lines().any(|l| l.starts_with(&format!("{key} =")));
            assert!(!written, "{key} 不該寫出：{text}");
        }
    }

    #[test]
    fn buffered_and_correction_defaults_are_not_written() {
        let c =
            Config::parse("[[cin_tables]]\nid = \"t\"\nname = \"T\"\nfile = \"t.cin\"\n").unwrap();
        assert!(!c.cin_tables[0].buffered);
        assert_eq!(
            c.correction,
            Correction {
                enabled: false,
                use_ai: true,
                auto_learned: true,
                auto_rules: Vec::new(),
            }
        );
        let (back, text) = save_and_load(&c, "defaults");
        assert_eq!(back, c);
        assert!(!text.contains("buffered"), "{text}");
        assert!(!text.contains("correction"), "{text}");
        assert_eq!(c.words, Words::default());
        assert!(!text.contains("[words]"), "{text}");
    }

    /// 沒寫 `auto_learned` 時是開啟；寫明關閉的設定檔維持關閉，存檔再讀回也一樣。
    #[test]
    fn auto_learned_is_on_unless_turned_off() {
        let c = Config::parse("[correction]\nenabled = true\n").unwrap();
        assert!(c.correction.auto_learned);
        let c = Config::parse("[correction]\nauto_learned = false\n").unwrap();
        assert!(!c.correction.auto_learned);
        assert_eq!(save_and_load(&c, "auto-learned-off").0, c);
    }

    #[test]
    fn apple_profile_is_local_and_model_is_optional() {
        let c = Config::parse("[profiles.a]\nprovider = \"apple\"\n").unwrap();
        let a = &c.profiles["a"];
        assert_eq!(a.provider, ProviderKind::Apple);
        assert!(a.model.is_empty());
        assert!(!a.is_cloud());
        let (back, text) = save_and_load(&c, "apple");
        assert_eq!(back, c);
        assert!(!text.lines().any(|l| l.starts_with("model =")), "{text}");
    }

    #[test]
    fn rejects_unknown_fields() {
        assert!(Config::parse("[privacy]\nallow_clod = true").is_err());
    }

    #[test]
    fn resolves_ime_and_app_override() {
        let c = Config::parse(SAMPLE).unwrap();
        assert_eq!(
            c.resolve("bopomofo", "com.apple.TextEdit").unwrap().0,
            "local"
        );
        assert_eq!(
            c.resolve("bopomofo", "com.tinyspeck.slackmacgap")
                .unwrap()
                .0,
            "cloud"
        );
        assert_eq!(
            c.resolve("cin", "x").err(),
            Some(Disabled::UnknownProfile("missing".into()))
        );
        assert_eq!(c.resolve("other", "x").err(), Some(Disabled::NoProfile));
        assert_eq!(
            c.resolve("bopomofo", "com.agilebits.onepassword7").err(),
            Some(Disabled::Blocklisted)
        );
    }

    #[test]
    fn cloud_profile_requires_opt_in() {
        let mut c = Config::parse(SAMPLE).unwrap();
        assert_eq!(
            c.resolve("bopomofo", "com.example.secret").err(),
            Some(Disabled::CloudNotAllowed("cloud".into()))
        );
        c.privacy.allow_cloud = false;
        assert_eq!(
            c.resolve("bopomofo", "com.tinyspeck.slackmacgap").err(),
            Some(Disabled::CloudNotAllowed("cloud".into()))
        );
        // 本機 profile 不受雲端開關影響。
        assert!(c.resolve("bopomofo", "com.apple.TextEdit").is_ok());
    }

    #[test]
    fn cloud_flag_only_upgrades() {
        let toml = r#"
[profiles.claude]
provider = "claude"
model = "claude-opus-5-5"
cloud = false

[profiles.remote]
provider = "ollama"
endpoint = "http://gpu.example.com:11434"
model = "qwen2.5:3b"
cloud = true

[ime]
bopomofo = "claude"
cin = "remote"
"#;
        let c = Config::parse(toml).unwrap();
        assert!(c.profiles["claude"].is_cloud());
        assert!(c.profiles["remote"].is_cloud());
        assert_eq!(
            c.resolve("bopomofo", "x").err(),
            Some(Disabled::CloudNotAllowed("claude".into()))
        );
        assert_eq!(
            c.resolve("cin", "x").err(),
            Some(Disabled::CloudNotAllowed("remote".into()))
        );
    }

    #[test]
    fn display_defaults_to_terminals_and_is_written_only_when_changed() {
        let c = Config::parse("").unwrap();
        assert!(
            c.display
                .inline_apps
                .iter()
                .any(|a| a == "com.apple.Terminal")
        );
        assert!(c.display.suggest_after_backspace);
        assert!(!toml::to_string(&c).unwrap().contains("display"));
        let c = Config::parse("[display]\ninline_apps = [\"x.y\"]\n").unwrap();
        assert_eq!(c.display.inline_apps, ["x.y"]);
        assert!(c.display.suggest_after_backspace, "沒寫的欄位用預設值");
        assert!(toml::to_string(&c).unwrap().contains("inline_apps"));
    }
}
