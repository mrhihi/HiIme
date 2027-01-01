//! 輸入引擎共用介面。外殼（macOS／Windows／CLI）用同一套方式驅動各種輸入法：
//! 每個按鍵呼叫一次 [`Engine::handle_key`]，依回傳的 [`EngineResponse`] 更新畫面。
//!
//! 引擎全部同步執行，不依賴 AI。Tab 一律不吃（關聯字詞與錯字修正在引擎外的 session 處理）。
//!
//! 錯字修正：引擎以 [`Engine::fix_slots`] 列出組好句子中可修正的位置與候選，判斷由
//! [`crate::correct`] 與 AI 負責，選定的修正再交回 [`Engine::apply_fixes`] 套用。
//!
//! 自動選字：引擎以 [`Engine::take_picks`] 回報送出了哪些字，計次由 [`crate::learn`] 負責，常選的字再以
//! [`Engine::set_preferred`] 交回引擎當預設；候選清單的順序不變。

use std::collections::HashMap;
use std::sync::Arc;

pub mod bopomofo;
pub mod cin;

/// 外殼交給引擎的按鍵。數字／選字鍵也以 `Char('1')` 這類可列印字元傳入，由引擎依狀態解讀。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Space,
    Enter,
    Backspace,
    Esc,
    Tab,
    Left,
    Right,
    Up,
    Down,
    /// 依候選清單索引（從 0 起）直接選字。引擎把選字鍵（數字或 `%selkey`）固定對應到
    /// 候選清單開頭的索引；外殼若翻頁顯示，要自行把第 page 頁的第 i 個選字鍵換成
    /// `Select(page * 每頁數量 + i)` 送進來。
    Select(usize),
}

/// 引擎處理一個按鍵後的結果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineResponse {
    /// 按鍵是否被引擎吃掉；`false` 時外殼要把原按鍵交給 App。
    pub consumed: bool,
    /// 要送出（上屏）的文字，空字串表示沒有。
    pub commit: String,
    /// 組字中的文字（preedit），空字串表示目前沒在組字。
    pub preedit: String,
    /// preedit 中的游標位置，單位是 Unicode 字元數（不是位元組）。
    pub cursor: usize,
    /// 候選清單；非空即表示外殼要顯示候選窗，空就隱藏。
    pub candidates: Vec<String>,
}

impl EngineResponse {
    /// 引擎不處理的按鍵：原樣交給 App。
    pub fn pass() -> Self {
        Self::default()
    }
}

/// 組好句子中一個可修正的位置。
#[derive(Debug, Clone, PartialEq)]
pub struct FixSlot {
    /// 在組好句子（[`Engine::composed_text`]）中的字元位置。
    pub start: usize,
    /// 目前的字（詞）。
    pub text: String,
    /// 可以換成的候選，排序較前的較可能。
    pub alts: Vec<Alt>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Alt {
    pub text: String,
    pub kind: AltKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AltKind {
    /// 同音字（詞）：讀音完全相同（含聲調）。
    Homophone,
    /// 近音字（詞）：聲調不同、捲舌音互換（ㄓㄔㄕ↔ㄗㄘㄙ）或 ㄣ／ㄥ 不分。
    NearHomophone,
    /// 同碼字，字根表用。
    SameCode,
    /// 差一個字根的字：打的碼換一鍵、多一鍵、少一鍵或相鄰兩鍵對調後打出的字，字根表用。
    NearCode,
    /// 使用者常改成的字（[`crate::correct::FixHabits`]），不在其他候選中時才列；字根表用。
    Learned,
}

/// 一個修正：把組好句子中 `start` 起的 `from` 換成 `to`。
#[derive(Debug, Clone, PartialEq)]
pub struct Fix {
    pub start: usize,
    pub from: String,
    pub to: String,
    pub source: FixSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixSource {
    Local,
    Ai,
}

/// 送出的一個字（詞），給自動選字計次（見 [`crate::learn`]）。
#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    /// 字根表的碼，或注音的讀音（`-` 連接）。
    pub key: String,
    /// 送出的文字。
    pub text: String,
    /// 沒有學習時的預設。
    pub default: String,
    /// 使用者明確選的（選字鍵或候選窗），不是接受預設或錯字修正換的。
    pub explicit: bool,
}

/// 常選的字：碼（讀音）→ 取代原預設的文字。
pub type Preferred = HashMap<String, String>;

/// 所有輸入引擎共用的最小介面。要求 `Send`：外殼經 FFI 把工作階段放在 Mutex 裡共用。
pub trait Engine: Send {
    fn handle_key(&mut self, key: Key) -> EngineResponse;
    /// 清除組字狀態（例如焦點切換時），不送出任何文字。
    fn reset(&mut self);

    /// 組字中已組成的文字（不含未完成的符號），供 AI 當作上下文的最後一段。
    /// preedit 不是組好文字的引擎（例如字根表的字根）回傳空字串。
    fn composed_text(&self) -> String {
        String::new()
    }

    /// 焦點離開時收尾：回傳要送出的組好句子（絕不含未完成的符號或字根），並清除組字狀態。
    fn flush(&mut self) -> String {
        let text = self.composed_text();
        self.reset();
        text
    }

    /// 組好句子中可修正的位置（只列有候選的）；不支援修正的引擎回傳空的。
    fn fix_slots(&self) -> Vec<FixSlot> {
        Vec::new()
    }

    /// 同 [`Engine::fix_slots`]，另把 `targets(字)` 給的字（使用者常改成的、自動改字規則要換成的）
    /// 加進單字位置的候選。能直接打出那個字的引擎才加（例如字根表用該字的碼）；注音要讀音，不加。
    fn fix_slots_with(&self, _targets: &dyn Fn(char) -> Vec<char>) -> Vec<FixSlot> {
        self.fix_slots()
    }

    /// 復原先前用 [`Engine::apply_fixes`] 套用的修正（`from` 是現在的字詞、`to` 是套用前的），
    /// 只復原套用後沒再改過的位置；復原後該位置固定，不再列入修正。不支援的引擎什麼都不做。
    fn revert_fixes(&mut self, _fixes: &[Fix]) -> EngineResponse {
        EngineResponse::pass()
    }

    /// 上一個按鍵把組好句子中已選定的字詞改選成別的：（改選前, 改選後）的整個組好句子，取出後清空。
    /// 呼叫端只看只差一個字的（注音改選詞時可能連帶改到別的字）。
    fn take_reselection(&mut self) -> Option<(String, String)> {
        None
    }

    /// 上次取出之後送出的字（詞），取出後清空。沒送出的（Esc 清掉、選了又改掉）不列入。
    fn take_picks(&mut self) -> Vec<Pick> {
        Vec::new()
    }

    /// 換成新的常選字。只在組字區是空的時候呼叫，組字途中句子才不會自己變。
    fn set_preferred(&mut self, _preferred: Arc<Preferred>) {}

    /// 目前候選清單中按 Space 會選的索引；沒有學到的預設時是 0。
    fn default_candidate(&self) -> usize {
        0
    }

    /// 候選窗的選字鍵，依序對應候選清單開頭；外殼用來標示候選與換算翻頁後的索引。
    fn select_keys(&self) -> String {
        "123456789".to_string()
    }

    /// preedit 中要特別標示的字（字元位置與長度）：例如正在改選的字。
    fn focus(&self) -> Option<(usize, usize)> {
        None
    }

    /// preedit 中查不到字的部分（字元位置與長度）：已達最長碼長、或沒打滿就按 Space 的字根；注音則是已完成、
    /// 沒有唯一糾正結果的音節（含聲調符號）。外殼用紅色提示打錯了。
    fn dead_code(&self) -> Option<(usize, usize)> {
        None
    }

    /// 套用修正（`start` 指的是套用前的組好句子；`from` 對不上或 `to` 不在候選中的修正略過），
    /// 回傳套用後的組字狀態，不送出文字。
    fn apply_fixes(&mut self, _fixes: &[Fix]) -> EngineResponse {
        EngineResponse::pass()
    }
}
