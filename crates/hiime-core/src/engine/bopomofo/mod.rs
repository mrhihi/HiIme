//! 注音輸入引擎（標準大千配置、McBopomofo 格式詞庫、Viterbi 組句）。
//!
//! 按鍵規則（沒在組字時，除注音鍵外的按鍵都原樣交給 App）：
//! - 注音鍵：放入目前音節；同類（聲母／介音／韻母）後打的覆蓋先打的。
//! - 聲調鍵（6 3 4 7）：目前音節有符號時，加上聲調完成音節；沒有符號時忽略。
//! - Space：目前音節有符號時，以一聲完成音節；音節是空的但已有讀音時，叫出游標處候選。
//!   ↓ 也可叫出候選。
//! - 完成的音節若不在詞庫中，整個音節丟棄。新音節插入在游標處。
//! - Enter 送出整句；Backspace 先刪目前音節的最後一個符號，音節空了再刪游標前的讀音；
//!   Esc 清除全部；← → 在讀音間移動游標。
//! - 候選模式：數字 1–9 選第幾個候選（`Key::Select` 可選任一個），Enter 選第一個，Esc／Backspace 關閉候選，其他鍵忽略。
//!   選定的詞會固定（pin），之後組句一律保留它，直到它涵蓋的讀音被刪除或被插入切開。
//! - Tab 一律不吃。

mod composer;
mod dict;

pub use dict::Dictionary;

use super::{Engine, EngineResponse, Key};
use composer::{Composer, Symbol, daqian};
use dict::Node;

pub struct BopomofoEngine {
    dict: Dictionary,
    composer: Composer,
    /// 已完成的音節讀音，例：`ㄋㄧˇ`。
    readings: Vec<String>,
    /// 游標所在的讀音邊界，0..=readings.len()。
    cursor: usize,
    /// 使用者選定的詞。
    pins: Vec<Node>,
    /// 候選模式中的候選；空表示不在候選模式。
    candidates: Vec<Node>,
}

impl BopomofoEngine {
    pub fn new(dict: Dictionary) -> Self {
        Self {
            dict,
            composer: Composer::default(),
            readings: Vec::new(),
            cursor: 0,
            pins: Vec::new(),
            candidates: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.composer.clear();
        self.readings.clear();
        self.cursor = 0;
        self.pins.clear();
        self.candidates.clear();
    }

    fn finish_syllable(&mut self, tone: Option<char>) {
        let reading = self.composer.reading(tone);
        self.composer.clear();
        if !self.dict.has_reading(&reading) {
            return;
        }
        let at = self.cursor;
        // 插入點切開的 pin 失效；插入點之後的 pin 往後移一格。
        self.pins
            .retain(|p| !(p.start < at && at < p.start + p.len));
        for p in &mut self.pins {
            if p.start >= at {
                p.start += 1;
            }
        }
        self.readings.insert(at, reading);
        self.cursor += 1;
    }

    fn remove_reading_before_cursor(&mut self) {
        let at = self.cursor - 1;
        self.pins
            .retain(|p| !(p.start <= at && at < p.start + p.len));
        for p in &mut self.pins {
            if p.start > at {
                p.start -= 1;
            }
        }
        self.readings.remove(at);
        self.cursor -= 1;
    }

    fn select(&mut self, index: usize) {
        let Some(pin) = self.candidates.get(index).cloned() else {
            return;
        };
        self.pins
            .retain(|p| !p.overlaps(pin.start, pin.start + pin.len));
        self.pins.push(pin);
        self.candidates.clear();
    }

    fn handle_candidate_key(&mut self, key: Key) {
        match key {
            Key::Char(c @ '1'..='9') => self.select(c as usize - '1' as usize),
            Key::Select(i) => self.select(i),
            Key::Enter => self.select(0),
            Key::Esc | Key::Backspace => self.candidates.clear(),
            _ => {}
        }
    }

    fn response(&self, commit: String) -> EngineResponse {
        let mut preedit = String::new();
        let mut caret = 0;
        for node in self.dict.walk(&self.readings, &self.pins) {
            let chars = node.phrase.chars().count();
            if node.start + node.len <= self.cursor {
                caret += chars;
            } else if node.start < self.cursor {
                caret += (self.cursor - node.start).min(chars);
            }
            preedit.push_str(&node.phrase);
        }
        let composing = self.composer.display();
        let byte_at = preedit
            .char_indices()
            .nth(caret)
            .map_or(preedit.len(), |(i, _)| i);
        preedit.insert_str(byte_at, &composing);
        EngineResponse {
            consumed: true,
            commit,
            preedit,
            cursor: caret + composing.chars().count(),
            candidates: self.candidates.iter().map(|n| n.phrase.clone()).collect(),
        }
    }
}

impl Engine for BopomofoEngine {
    fn handle_key(&mut self, key: Key) -> EngineResponse {
        if key == Key::Tab {
            return EngineResponse::pass();
        }
        if !self.candidates.is_empty() {
            self.handle_candidate_key(key);
            return self.response(String::new());
        }
        let idle = self.composer.is_empty() && self.readings.is_empty();
        let mut commit = String::new();
        match key {
            Key::Char(c) => match daqian(c) {
                Some(Symbol::Phone(p)) => self.composer.push(p),
                Some(Symbol::Tone(t)) if !self.composer.is_empty() => self.finish_syllable(Some(t)),
                _ if idle => return EngineResponse::pass(),
                _ => {}
            },
            _ if idle => return EngineResponse::pass(),
            Key::Space if !self.composer.is_empty() => self.finish_syllable(None),
            Key::Space | Key::Down => {
                if self.composer.is_empty() && !self.readings.is_empty() {
                    self.candidates = self.dict.candidates(&self.readings, self.cursor);
                }
            }
            Key::Enter => {
                commit = self
                    .dict
                    .walk(&self.readings, &self.pins)
                    .into_iter()
                    .map(|n| n.phrase)
                    .collect();
                self.clear();
            }
            Key::Backspace => {
                if !self.composer.is_empty() {
                    self.composer.pop();
                } else if self.cursor > 0 {
                    self.remove_reading_before_cursor();
                }
            }
            Key::Esc => self.clear(),
            Key::Left => {
                if self.composer.is_empty() && self.cursor > 0 {
                    self.cursor -= 1;
                }
            }
            Key::Right => {
                if self.composer.is_empty() && self.cursor < self.readings.len() {
                    self.cursor += 1;
                }
            }
            Key::Up | Key::Tab | Key::Select(_) => {}
        }
        self.response(commit)
    }

    fn reset(&mut self) {
        self.clear();
    }

    /// 目前組好的句子，不含還沒完成的注音符號。
    fn composed_text(&self) -> String {
        self.dict
            .walk(&self.readings, &self.pins)
            .iter()
            .map(|n| n.phrase.as_str())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = "\
ㄋㄧˇ 你 -3.0
ㄋㄧˇ 妳 -4.0
ㄏㄠˇ 好 -3.0
ㄋㄧˇ-ㄏㄠˇ 你好 -5.0
ㄋㄧˇ-ㄏㄠˇ 妳好 -6.0
ㄇㄚ 媽 -3.0
";

    fn engine() -> BopomofoEngine {
        BopomofoEngine::new(Dictionary::parse(FIXTURE))
    }

    fn type_keys(e: &mut BopomofoEngine, keys: &str) -> EngineResponse {
        let mut last = EngineResponse::pass();
        for c in keys.chars() {
            last = e.handle_key(if c == ' ' { Key::Space } else { Key::Char(c) });
        }
        last
    }

    #[test]
    fn composed_text_excludes_pending_symbols() {
        let mut e = engine();
        type_keys(&mut e, "su3c");
        assert_eq!(e.composed_text(), "你");
        type_keys(&mut e, "l3");
        assert_eq!(e.composed_text(), "你好");
    }

    #[test]
    fn composes_sentence_and_commits_on_enter() {
        let mut e = engine();
        let r = type_keys(&mut e, "su3cl3");
        assert_eq!(r.preedit, "你好");
        assert_eq!(r.cursor, 2);
        let r = e.handle_key(Key::Enter);
        assert_eq!(r.commit, "你好");
        assert_eq!(r.preedit, "");
        assert!(r.consumed);
    }

    #[test]
    fn preedit_shows_pending_symbols_at_cursor() {
        let mut e = engine();
        let r = type_keys(&mut e, "su3c");
        assert_eq!(r.preedit, "你ㄏ");
        assert_eq!(r.cursor, 2);
        // 非大千鍵：組字中忽略但吃掉。
        let r = e.handle_key(Key::Char('A'));
        assert!(r.consumed);
        assert_eq!(r.preedit, "你ㄏ");
        // 換掉聲母後以 Space 完成一聲。
        let r = type_keys(&mut e, "a8 ");
        assert_eq!(r.preedit, "你媽");
    }

    #[test]
    fn unknown_syllable_is_dropped() {
        let mut e = engine();
        let r = type_keys(&mut e, "su3xk4");
        assert_eq!(r.preedit, "你");
    }

    #[test]
    fn selection_is_pinned_for_later_composition() {
        let mut e = engine();
        type_keys(&mut e, "su3");
        e.handle_key(Key::Left);
        let r = e.handle_key(Key::Space);
        // 游標在最前面：候選為從頭開始的詞。
        assert_eq!(r.candidates, ["你", "妳"]);
        let r = e.handle_key(Key::Char('2'));
        assert!(r.candidates.is_empty());
        assert_eq!(r.preedit, "妳");
        e.handle_key(Key::Right);
        // 你好 (-5) 本來勝過 妳+好 (-7)，但「妳」已固定。
        let r = type_keys(&mut e, "cl3");
        assert_eq!(r.preedit, "妳好");
        assert_eq!(e.handle_key(Key::Enter).commit, "妳好");
    }

    #[test]
    fn selecting_longer_candidate_replaces_overlapping_pins() {
        let mut e = engine();
        type_keys(&mut e, "su3cl3");
        let r = e.handle_key(Key::Space);
        assert_eq!(r.candidates, ["你好", "妳好", "好"]);
        let r = e.handle_key(Key::Char('2'));
        assert_eq!(r.preedit, "妳好");
    }

    #[test]
    fn select_by_index_reaches_any_candidate() {
        let mut e = engine();
        type_keys(&mut e, "su3cl3");
        e.handle_key(Key::Space);
        let r = e.handle_key(Key::Select(2));
        assert_eq!(r.preedit, "你好", "選了第 3 個候選「好」，前面仍組成「你」");
        assert!(r.candidates.is_empty());
        e.handle_key(Key::Space);
        let r = e.handle_key(Key::Select(99));
        assert!(!r.candidates.is_empty(), "超出範圍的索引忽略");
    }

    #[test]
    fn backspace_removes_symbol_then_reading_and_unpins() {
        let mut e = engine();
        type_keys(&mut e, "su3cl3");
        e.handle_key(Key::Space);
        e.handle_key(Key::Char('2')); // 固定 妳好
        let r = e.handle_key(Key::Backspace);
        assert_eq!(r.preedit, "你");
        let r = type_keys(&mut e, "cl");
        assert_eq!(r.preedit, "你ㄏㄠ");
        let r = e.handle_key(Key::Backspace);
        assert_eq!(r.preedit, "你ㄏ");
        e.handle_key(Key::Backspace);
        e.handle_key(Key::Backspace);
        let r = e.handle_key(Key::Backspace);
        assert_eq!(r.preedit, "");
        assert!(!r.consumed, "空了之後 Backspace 交給 App");
    }

    #[test]
    fn esc_clears_and_candidate_esc_only_closes_list() {
        let mut e = engine();
        type_keys(&mut e, "su3");
        assert!(!e.handle_key(Key::Space).candidates.is_empty());
        let r = e.handle_key(Key::Esc);
        assert!(r.candidates.is_empty());
        assert_eq!(r.preedit, "你");
        let r = e.handle_key(Key::Esc);
        assert_eq!(r.preedit, "");
        assert!(r.consumed);
    }

    #[test]
    fn unconsumed_keys_are_reported() {
        let mut e = engine();
        for key in [
            Key::Enter,
            Key::Space,
            Key::Backspace,
            Key::Esc,
            Key::Tab,
            Key::Left,
            Key::Up,
            Key::Char('A'),
            Key::Char('3'),
        ] {
            assert!(!e.handle_key(key).consumed, "{key:?} 沒在組字時應交給 App");
        }
        type_keys(&mut e, "su3");
        assert!(!e.handle_key(Key::Tab).consumed, "Tab 一律不吃");
        assert!(e.handle_key(Key::Up).consumed);
    }
}
