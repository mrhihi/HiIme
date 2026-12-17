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

use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::runtime::Handle;

use crate::ai::scheduler::{OnResult, Scheduler};
use crate::ai::{AiError, AiProvider, CompletionRequest, Suggestion, build_provider, rank::rank};
use crate::config::{AiProfile, Config, ProviderKind};
use crate::context::ContextCache;
use crate::engine::{Engine, EngineResponse, Key};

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
    selected: usize,
    /// 沒有使用 AI 時的原因，給 [`Session::ai_status`] 顯示。
    ai_off: String,
    /// 目前 profile 最近一次收到的結果摘要；換 profile 時清掉。
    last_outcome: Option<String>,
    /// 最近一次排程請求的時間，用來估計耗時（tokio 的時鐘，測試暫停時間時也準）。
    requested_at: Option<tokio::time::Instant>,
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
            selected: 0,
            ai_off: String::new(),
            last_outcome: None,
            requested_at: None,
        };
        s.set_app("", false);
        s
    }

    /// 切換目前的 App 或欄位狀態（`secure` 為安全輸入／密碼欄位）。重新決定 AI profile，並清掉建議。
    pub fn set_app(&mut self, app: &str, secure: bool) {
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
        self.engine.reset();
        self.preedit.clear();
        self.candidates_open = false;
        self.base.clear();
        self.clear_suggestions();
    }

    /// 清除所有上下文快取與目前的建議。
    pub fn clear_context(&mut self) {
        self.context.clear_all();
        self.clear_suggestions();
    }

    /// 最新一次 AI 請求的 generation；[`Session::on_suggestions`] 只接受這一代的結果。
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// 收到 AI 結果。不是最新一代、出錯或排序後沒有候選時回傳 `None`；否則回傳新的建議狀態。
    pub fn on_suggestions(
        &mut self,
        generation: u64,
        result: Result<Vec<Suggestion>, AiError>,
    ) -> Option<SessionResponse> {
        if generation != self.generation || !self.suggestions.is_empty() {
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
        let ranked = rank(raw, &history, ai.profile.length, ai.profile.min_confidence);
        self.last_outcome = Some(if ranked.is_empty() {
            format!("上次：{secs:.1} 秒，模型有回應但沒有可用的建議")
        } else {
            format!("上次：{secs:.1} 秒，{} 個建議", ranked.len())
        });
        if ranked.is_empty() {
            return None;
        }
        self.suggestions = ranked;
        self.selected = 0;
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
                _ => self.clear_suggestions(),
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
            Key::Esc if !mods.option && !composing => self.clear_suggestions(),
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
                None => self.clear_suggestions(),
            }
        }
        self.base = composed;
        self.request_if_idle();
    }

    /// 保留開頭和 `text` 相符的建議並去掉這段，其他建議丟棄；選中的建議若還在就繼續選它。
    fn advance(&mut self, text: &str) {
        let mut kept = Vec::new();
        let mut selected = 0;
        for (i, chunks) in std::mem::take(&mut self.suggestions)
            .into_iter()
            .enumerate()
        {
            if !chunks.concat().starts_with(text) {
                continue;
            }
            let rest = drop_prefix(chunks, text.len());
            if rest.is_empty() {
                continue;
            }
            if i == self.selected {
                selected = kept.len();
            }
            kept.push(rest);
        }
        self.suggestions = kept;
        self.selected = selected;
    }

    fn clear_suggestions(&mut self) {
        self.suggestions.clear();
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
    fn request_if_idle(&mut self) {
        if !self.suggestions.is_empty() || self.context.is_excluded(&self.app, self.secure) {
            return;
        }
        let context = self.context.recent(&self.app, Instant::now());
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
        };
        if self.pending.as_ref().is_some_and(|p| same_prompt(p, &req)) {
            return;
        }
        self.generation += 1;
        ai.scheduler.schedule(self.generation, req.clone());
        self.pending = Some(req);
        self.requested_at = Some(tokio::time::Instant::now());
    }

    fn respond(&self, engine: EngineResponse) -> SessionResponse {
        SessionResponse {
            engine,
            suggestions: self.suggestions.clone(),
            selected: self.selected,
        }
    }
}

/// 兩個請求送出的內容是否相同：prompt 用的是「上下文 + 組好的句子」串接後的文字，
/// 所以按 Enter 把組好的句子移進快取時，不算新請求。
fn same_prompt(a: &CompletionRequest, b: &CompletionRequest) -> bool {
    a.n == b.n
        && a.length == b.length
        && format!("{}{}", a.context, a.preedit) == format!("{}{}", b.context, b.preedit)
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
}
