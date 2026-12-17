//! 輸入工作階段：把輸入引擎、上下文快取與 AI 建議串起來。外殼每個按鍵只呼叫 [`Session::handle_key`]，
//! AI 結果經 callback 回到外殼後，在主執行緒呼叫 [`Session::on_suggestions`]。
//!
//! AI 請求的上下文 = 上下文快取 + 引擎的 [`Engine::composed_text`]（注音組好的句子，不含未完成的
//! 注音符號；字根表的字根不送）。建議是接在「已送出文字 + 組好的句子」之後的續寫。
//!
//! 按鍵規則（有建議時才生效，其餘交給引擎）：
//! - Tab：帶入目前建議的下一段；Shift+Tab：帶入整個建議。
//!   組字中且候選窗沒開、也沒有未完成的符號時，先送出組好的句子（同 Enter），再帶入。
//!   候選窗開著或有未完成的符號（注音音節打到一半、字根表的字根）時，Tab 照舊交給引擎。
//! - Option+1..9：切換到第 N 個建議；Option+↑／↓：切換上一個／下一個建議（組字中也可用）。
//! - Esc：沒在組字時取消建議；組字中交給引擎。
//! - 沒有建議時 Tab 原樣交給引擎（引擎不吃就交給 App）。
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

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use tokio::runtime::Handle;

use crate::ai::scheduler::{OnResult, Scheduler};
use crate::ai::{
    AiError, AiProvider, CompletionRequest, MAX_EXAMPLES, Suggestion, build_provider, rank::rank,
};
use crate::config::{AiProfile, Config, LengthPref, ProviderKind};
use crate::context::ContextCache;
use crate::engine::{Engine, EngineResponse, Key};
use crate::learn::{
    Hit, LearnStore, MAX_PREFIX_CHARS, MAX_TEXT_CHARS, MIN_TEXT_CHARS, Signal, clip, save_later,
    tail,
};

/// 本機候選：prefix 與已輸入結尾至少要有幾個字相同。
const LOCAL_MIN_COMMON: usize = 4;
/// 本機候選最多幾個。
const LOCAL_MAX: usize = 3;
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
    /// 目前的建議，每個建議是剩下尚未帶入的分段；空表示隱藏建議浮窗。
    pub suggestions: Vec<Vec<String>>,
    /// 目前選中的建議索引。
    pub selected: usize,
    /// 和 `suggestions` 同順序：是否為學習紀錄的本機候選（不是 AI 給的）。
    pub local: Vec<bool>,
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
    /// 引擎候選窗是否開著。
    candidates_open: bool,
    /// 建議所接的組好句子（上一次按鍵後的 `composed_text`）。
    base: String,
    suggestions: Vec<Vec<String>>,
    /// 和 `suggestions` 平行：是否為本機候選。
    suggestion_local: Vec<bool>,
    selected: usize,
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
            ai_runtime,
            ai: None,
            app: String::new(),
            secure: false,
            ai_paused: false,
            generation: 0,
            pending: None,
            preedit: String::new(),
            candidates_open: false,
            base: String::new(),
            suggestions: Vec::new(),
            suggestion_local: Vec::new(),
            selected: 0,
            ai_off: String::new(),
            last_outcome: None,
            requested_at: None,
            learn: Arc::new(Mutex::new(LearnStore::in_memory())),
            episode: None,
            local_only: false,
            local_for: String::new(),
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
        self.app = app.to_string();
        self.secure = secure;
        self.clear_suggestions();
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
        self.engine.reset();
        self.preedit.clear();
        self.candidates_open = false;
        self.base.clear();
        self.clear_suggestions();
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
    /// 正在顯示本機候選時，和 AI 結果一起排序合併，選中的候選若還在就繼續選它。
    pub fn on_suggestions(
        &mut self,
        generation: u64,
        result: Result<Vec<Suggestion>, AiError>,
    ) -> Option<SessionResponse> {
        if generation != self.generation || (!self.suggestions.is_empty() && !self.local_only) {
            return None;
        }
        self.pending = None;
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
        let history = self.context.recent(&self.app, Instant::now());
        let typed = format!("{history}{}", self.base);
        let hits = self.lookup(&typed);
        let local: Vec<String> = self.suggestions.iter().map(|c| c.concat()).collect();
        let selected = local.get(self.selected).cloned();
        let raw = local
            .iter()
            .map(|t| Suggestion::new(t.clone()))
            .chain(raw)
            .collect();
        let ranked = rank(
            raw,
            &history,
            ai.profile.length,
            ai.profile.min_confidence,
            &hits,
        );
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
        self.selected = selected
            .and_then(|t| self.suggestions.iter().position(|c| c.concat() == t))
            .unwrap_or(0);
        if self.local_only {
            self.local_only = false;
            let shown = self.shown();
            if let Some(ep) = &mut self.episode {
                ep.shown = shown;
            }
        } else {
            self.start_episode(&typed);
        }
        // 不是按鍵回應：引擎欄位只帶目前的 preedit，外殼只需更新建議浮窗。
        Some(self.respond(EngineResponse {
            preedit: self.preedit.clone(),
            ..Default::default()
        }))
    }

    pub fn handle_key(&mut self, key: Key, mods: Modifiers) -> SessionResponse {
        if !self.suggestions.is_empty()
            && let Some(r) = self.handle_suggestion_key(key, mods)
        {
            return r;
        }
        if mods.option {
            // Option 組合鍵不是輸入法按鍵，交給 App。
            return self.respond(EngineResponse::pass());
        }
        let r = self.engine.handle_key(key);
        if r.consumed {
            self.apply_engine(&r);
        } else {
            match key {
                // 引擎不處理的可列印字元由 App 直接輸入，視同送出。
                Key::Char(c) => self.on_text(&c.to_string()),
                Key::Space => self.on_text(" "),
                // 其他按鍵（Enter、Backspace、方向鍵…）可能改動 App 中的文字，建議不再可靠。
                // Backspace 改了已送出的文字，回合內容不可靠，不寫入紀錄（統計照算）；其他按鍵結束回合。
                Key::Backspace => {
                    self.end_episode();
                    self.clear_suggestions();
                }
                _ => {
                    self.finish_episode();
                    self.clear_suggestions();
                }
            }
        }
        self.respond(r)
    }

    fn apply_engine(&mut self, r: &EngineResponse) {
        self.preedit = r.preedit.clone();
        self.candidates_open = !r.candidates.is_empty();
        self.on_text(&r.commit);
    }

    /// 有建議時的按鍵；不是建議相關按鍵（或要交給引擎）時回傳 `None`。
    fn handle_suggestion_key(&mut self, key: Key, mods: Modifiers) -> Option<SessionResponse> {
        let n = self.suggestions.len();
        let composing = !self.preedit.is_empty();
        match key {
            Key::Tab => return self.accept(mods.shift),
            Key::Esc if !mods.option && !composing => {
                if let Some(ep) = &mut self.episode {
                    ep.diverged = true;
                }
                self.clear_suggestions();
            }
            Key::Char(c @ '1'..='9') if mods.option => {
                let i = c as usize - '1' as usize;
                if i >= n {
                    return None;
                }
                self.selected = i;
            }
            Key::Up if mods.option => self.selected = (self.selected + n - 1) % n,
            Key::Down if mods.option => self.selected = (self.selected + 1) % n,
            _ => return None,
        }
        Some(self.respond(EngineResponse {
            consumed: true,
            preedit: self.preedit.clone(),
            ..Default::default()
        }))
    }

    /// 帶入選中建議的下一段（`whole` 時帶入整個建議）；組字中先送出組好的句子。
    /// 組字中候選窗開著或有未完成的符號（preedit 會多出符號而和組好的句子不同）時，
    /// 回傳 `None`，按鍵交給引擎。
    fn accept(&mut self, whole: bool) -> Option<SessionResponse> {
        if !self.preedit.is_empty() && (self.candidates_open || self.preedit != self.base) {
            return None;
        }
        let mut commit = String::new();
        if !self.preedit.is_empty() {
            // 先送出組好的句子；建議接在它之後，所以會保留。
            let r = self.engine.handle_key(Key::Enter);
            self.apply_engine(&r);
            commit = r.commit;
        }
        if let Some(current) = self.suggestions.get(self.selected) {
            let text = if whole {
                current.concat()
            } else {
                current[0].clone()
            };
            if let Some(ep) = &mut self.episode {
                ep.tab = true;
            }
            self.on_text(&text);
            commit.push_str(&text);
        }
        Some(self.respond(EngineResponse {
            consumed: true,
            commit,
            preedit: self.preedit.clone(),
            ..Default::default()
        }))
    }

    /// 一個按鍵之後：送出的文字（可能為空）記入快取；依「送出文字 + 新的組好句子」推進或清掉建議；
    /// 沒有建議時視需要排程新請求。
    fn on_text(&mut self, commit: &str) {
        if !commit.is_empty() {
            self.context
                .record(&self.app, commit, self.secure, Instant::now());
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
        self.base = composed;
        self.update_episode(commit);
        self.request_if_idle();
    }

    /// 保留開頭和 `text` 相符的建議並去掉這段，其他建議丟棄；選中的建議若還在就繼續選它。
    /// 推進後不再是本機候選：之後回來的 AI 結果接的是推進前的位置，不合併。
    /// 所有建議都和 `text` 不符（沒有一個剛好打完）時，回合標成分歧；有吻合時記下採用的字數與來源
    /// （選中的建議吻合就算它，否則算第一個吻合的）。
    fn advance(&mut self, text: &str) {
        if !text.is_empty() {
            self.local_only = false;
        }
        let mut kept = Vec::new();
        let mut kept_local = Vec::new();
        let mut selected = 0;
        let mut matched: Option<bool> = None;
        let suggestions = std::mem::take(&mut self.suggestions);
        let flags = std::mem::take(&mut self.suggestion_local);
        for (i, (chunks, local)) in suggestions.into_iter().zip(flags).enumerate() {
            if !chunks.concat().starts_with(text) {
                continue;
            }
            if matched.is_none() || i == self.selected {
                matched = Some(local);
            }
            let rest = drop_prefix(chunks, text.len());
            if rest.is_empty() {
                continue;
            }
            if i == self.selected {
                selected = kept.len();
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
        self.selected = selected;
    }

    fn clear_suggestions(&mut self) {
        self.local_only = false;
        self.suggestions.clear();
        self.suggestion_local.clear();
        self.selected = 0;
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
        let context = self.context.recent(&self.app, Instant::now());
        let typed = format!("{context}{}", self.base);
        let hits = self.lookup(&typed);
        self.schedule_ai(context, &hits);
        self.show_local(&typed, &hits);
    }

    fn schedule_ai(&mut self, context: String, hits: &[Hit]) {
        let Some(ai) = &mut self.ai else {
            return;
        };
        if context.is_empty() && self.base.is_empty() {
            ai.scheduler.cancel();
            self.pending = None;
            self.generation += 1;
            return;
        }
        let req = CompletionRequest {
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
                hits.iter()
                    .filter(|h| h.is_positive() && (!cloud || h.cloud_ok))
                    .take(MAX_EXAMPLES)
                    .map(|h| (h.prefix.clone(), h.text.clone()))
                    .collect()
            },
        };
        if self.pending.as_ref().is_some_and(|p| same_prompt(p, &req)) {
            return;
        }
        self.generation += 1;
        ai.scheduler.schedule(self.generation, req.clone());
        self.pending = Some(req);
        self.requested_at = Some(tokio::time::Instant::now());
    }

    /// 顯示學習紀錄中的本機候選（見模組說明的條件），並開始一個回合。暫停 AI 時不顯示。
    fn show_local(&mut self, typed: &str, hits: &[Hit]) {
        if self.ai_paused || typed == self.local_for {
            return;
        }
        self.local_for = typed.to_string();
        let local: Vec<Suggestion> = hits
            .iter()
            .filter(|h| {
                h.common >= LOCAL_MIN_COMMON && h.is_positive() && (h.accepted >= 1 || h.typed >= 2)
            })
            .take(LOCAL_MAX)
            .map(|h| Suggestion::new(h.text.clone()))
            .collect();
        let length = self
            .ai
            .as_ref()
            .map_or(LengthPref::default(), |a| a.profile.length);
        self.suggestions = rank(local, typed, length, 0.0, hits);
        if self.suggestions.is_empty() {
            return;
        }
        self.suggestion_local = vec![true; self.suggestions.len()];
        self.selected = 0;
        self.local_only = true;
        self.start_episode(typed);
    }

    /// 學習開啟且不是排除的 App／欄位。
    fn learning_on(&self) -> bool {
        self.config.privacy.learning && !self.context.is_excluded(&self.app, self.secure)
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
            selected: self.selected,
            local: self.suggestion_local.clone(),
        }
    }
}

/// 兩個請求送出的內容是否相同：prompt 用的是「上下文 + 組好的句子」串接後的文字，
/// 所以按 Enter 把組好的句子移進快取時，不算新請求。
fn same_prompt(a: &CompletionRequest, b: &CompletionRequest) -> bool {
    a.n == b.n
        && a.length == b.length
        && a.examples == b.examples
        && format!("{}{}", a.context, a.preedit) == format!("{}{}", b.context, b.preedit)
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
    fn tab_accepts_next_chunk_then_shift_tab_rest() {
        let mut s = with_suggestions(&["我們一起去公園散步吧"]);
        let r = s.handle_key(Key::Tab, NONE);
        assert!(r.engine.consumed);
        assert_eq!(r.engine.commit, "我們一起");
        assert_eq!(r.suggestions, vec![vec!["去公園散", "步吧"]]);
        let r = s.handle_key(Key::Tab, SHIFT);
        assert_eq!(r.engine.commit, "去公園散步吧");
        assert!(r.suggestions.is_empty());
        assert_eq!(s.context.recent("", Instant::now()), "我們一起去公園散步吧");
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
    fn option_arrows_switch_selection() {
        let mut s = with_suggestions(&["甲", "乙", "丙"]);
        assert_eq!(s.handle_key(Key::Up, OPT).selected, 2);
        assert_eq!(s.handle_key(Key::Down, OPT).selected, 0);
        assert_eq!(s.handle_key(Key::Down, OPT).selected, 1);
        let r = s.handle_key(Key::Tab, NONE);
        assert_eq!(r.engine.commit, "乙");
    }

    #[test]
    fn option_number_switches_selection() {
        let mut s = with_suggestions(&["甲", "乙", "丙"]);
        let r = s.handle_key(Key::Char('3'), OPT);
        assert!(r.engine.consumed);
        assert!(r.engine.commit.is_empty());
        assert_eq!(r.selected, 2);
        assert_eq!(r.suggestions.len(), 3);
        // 超出範圍的 Option+N 不吃。
        assert!(!s.handle_key(Key::Char('9'), OPT).engine.consumed);
        assert_eq!(s.handle_key(Key::Tab, NONE).engine.commit, "丙");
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
        s.selected = 1;
        // 玩具表：a → 日，Space 送出第一個候選。
        s.handle_key(Key::Char('a'), NONE);
        let r = s.handle_key(Key::Space, NONE);
        assert_eq!(r.engine.commit, "日");
        assert_eq!(view(&s), ["火木", "木"]);
        assert_eq!(s.selected, 1);
        s.handle_key(Key::Char('d'), NONE);
        let r = s.handle_key(Key::Space, NONE);
        assert_eq!(r.engine.commit, "火");
        assert_eq!(view(&s), ["木"]);
        assert_eq!(s.selected, 0);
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
        let on_result: OnResult = Arc::new(move |g, r| sink.lock().unwrap().push((g, r)));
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
        let r = s.handle_key(Key::Tab, NONE);
        assert_eq!(r.engine.commit, "火木");
        assert_eq!(s.context.recent("", Instant::now()), "日火木");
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
    fn tab_while_composing_commits_composed_then_next_chunk() {
        let mut s = bopomofo_with_suggestion("我們一起去");
        let r = s.handle_key(Key::Tab, NONE);
        assert!(r.engine.consumed);
        assert_eq!(r.engine.commit, "你好我們一起");
        assert_eq!(r.engine.preedit, "");
        assert_eq!(r.suggestions, vec![vec!["去"]]);
        assert_eq!(s.context.recent("", Instant::now()), "你好我們一起");

        let mut s = bopomofo_with_suggestion("我們一起去");
        let r = s.handle_key(Key::Tab, SHIFT);
        assert_eq!(r.engine.commit, "你好我們一起去");
        assert!(r.suggestions.is_empty());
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
        let typed = format!("{}{}", s.context.recent(&s.app, Instant::now()), s.base);
        s.start_episode(&typed);
    }

    fn remember(s: &Session, prefix: &str, text: &str, signal: Signal) {
        s.learn
            .lock()
            .unwrap()
            .record(prefix, text, signal, true, unix_now());
    }

    #[test]
    fn tab_accept_is_recorded_as_accepted() {
        let mut s = session();
        type_keys(&mut s, "a a "); // 日日
        show(&mut s, &["火木", "木木"]);
        assert_eq!(s.handle_key(Key::Tab, NONE).engine.commit, "火木");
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
    fn other_suggestion_with_same_first_char_is_rejected_on_tab() {
        let mut s = session();
        type_keys(&mut s, "a a ");
        show(&mut s, &["火木日", "火日"]);
        s.handle_key(Key::Down, OPT);
        assert_eq!(s.handle_key(Key::Tab, NONE).engine.commit, "火日");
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
            s.handle_key(Key::Tab, NONE);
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
        s.handle_key(Key::Tab, NONE);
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
        s.handle_key(Key::Down, OPT);
        let selected = view(&s)[s.selected].clone();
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
        assert_eq!(view(&s)[s.selected], selected);
        assert!(!s.local_only);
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
        remember(&s, "日日", "木火", Signal::Accepted);
        type_keys(&mut s, "a a ");
        tokio::time::sleep(Duration::from_millis(1000)).await;
        let example = vec![("日日".to_string(), "木火".to_string())];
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

    /// 在不可用雲端的 App 中學到的紀錄：本機 profile 的範例與本機候選照常使用，雲端範例不帶。
    #[tokio::test(start_paused = true)]
    async fn learned_in_cloud_disabled_app_is_not_sent_to_cloud() {
        let (mut s, _, calls) = mock_session(&[]);
        s.config.privacy.cloud_disabled_apps = vec!["secret".into()];
        s.set_app("secret", false);
        type_keys(&mut s, "a a a a ");
        show(&mut s, &["木火"]);
        s.handle_key(Key::Tab, NONE);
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
        s.selected = 1;
        let r = type_keys(&mut s, "d "); // 火
        assert_eq!(view(&s), ["木", "日"]);
        assert_eq!(r.local, [true, false]);
        assert_eq!(r.selected, 1);
    }

    #[test]
    fn stats_count_tab_on_local_candidate() {
        let mut s = session();
        remember(&s, "日日日日", "木火", Signal::Accepted);
        type_keys(&mut s, "a a a a ");
        assert_eq!(view(&s), ["木火"]);
        s.handle_key(Key::Tab, SHIFT);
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
            s.handle_key(Key::Tab, SHIFT);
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
}
