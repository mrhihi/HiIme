//! 輸入引擎共用介面。外殼（macOS／Windows／CLI）用同一套方式驅動各種輸入法：
//! 每個按鍵呼叫一次 [`Engine::handle_key`]，依回傳的 [`EngineResponse`] 更新畫面。
//!
//! 引擎全部同步執行，不依賴 AI。Tab 一律不吃（AI 續寫帶入由後續批次在引擎外處理）。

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

/// 所有輸入引擎共用的最小介面。要求 `Send`：外殼經 FFI 把工作階段放在 Mutex 裡共用。
pub trait Engine: Send {
    fn handle_key(&mut self, key: Key) -> EngineResponse;
    /// 清除組字狀態（例如焦點切換時），不送出任何文字。
    fn reset(&mut self);

    /// 組字中已組成的文字（不含未完成的符號），供 AI 當作上下文的最後一段。
    /// preedit 不是可續寫文字的引擎（例如字根表的字根）回傳空字串。
    fn composed_text(&self) -> String {
        String::new()
    }
}
